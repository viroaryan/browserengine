//! Property value grammars for the CSS Object Model: a small interpreter for the CSS
//! Values and Units value definition syntax (CSS Values 4 §2), used to decide whether a
//! declaration is valid (`style.width = "red"` is ignored), and the canonical value
//! serialization CSSOM gives back (`.5em` reads `0.5em`, `url(a)` reads `url("a")`,
//! `#f00` reads `rgb(255, 0, 0)`).
//!
//! A grammar is written as in the specs, for example
//! `[ <length-percentage> | auto ]{1,2} || <color>`, and compiled once per property.

use std::collections::HashMap;
use std::sync::OnceLock;

use super::syntax::{Cv, NumKind, Tok, format_number, serialize_ident, serialize_string, serialize_url};

// ---------------------------------------------------------------------------------------
// Grammar AST
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// A keyword, compared ASCII case-insensitively.
    Keyword(String),
    /// A data type such as `<length>`.
    Type(DataType),
    /// A literal delimiter such as `/` or `,`.
    Literal(char),
    /// `a b c` (all, in order).
    Seq(Vec<Node>),
    /// `a | b` (exactly one).
    OneOf(Vec<Node>),
    /// `a || b` (one or more, any order).
    AnyOrder(Vec<Node>),
    /// `a && b` (all, any order).
    AllOrder(Vec<Node>),
    /// A multiplied node: `{min,max}`; `comma` for `#`.
    Repeat { node: Box<Node>, min: usize, max: usize, comma: bool },
    /// `?`.
    Optional(Box<Node>),
    /// A function with an inner grammar: `rect( <shape-args> )`.
    Function(String, Box<Node>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataType {
    Length,
    NonNegLength,
    Percentage,
    NonNegPercentage,
    LengthPercentage,
    NonNegLengthPercentage,
    Number,
    NonNegNumber,
    /// `<alpha-value>` / `<opacity-value>`: a non-negative number or percentage.
    AlphaValue,
    Integer,
    PositiveInteger,
    Angle,
    Time,
    NonNegTime,
    Resolution,
    Flex,
    Color,
    Url,
    Image,
    String,
    CustomIdent,
    DashedIdent,
    FamilyName,
    Position,
    TransformList,
    TimingFunction,
    Counter,
    Attr,
    ShapeFunction,
    FilterList,
    Ratio,
    LineNames,
    /// Anything (balanced tokens); used where the engine has no precise grammar.
    Any,
}

// ---------------------------------------------------------------------------------------
// Grammar parser (value definition syntax)
// ---------------------------------------------------------------------------------------

/// Compiles a value definition such as `[ <length> | auto ]{1,4}`.
pub fn compile(def: &str) -> Node {
    let toks = grammar_tokens(def);
    let mut p = GP { t: toks, i: 0 };
    let n = p.alt_or();
    debug_assert!(p.i >= p.t.len(), "unparsed grammar tail in {def}");
    n
}

#[derive(Debug, Clone, PartialEq)]
enum GT {
    Word(String),
    Type(String),
    Open,
    Close,
    Bar,
    DoubleBar,
    DoubleAmp,
    Mult(String),
    Lit(char),
    Func(String),
    FuncClose,
}

fn grammar_tokens(def: &str) -> Vec<GT> {
    let c: Vec<char> = def.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut func_depth: Vec<bool> = Vec::new();
    while i < c.len() {
        match c[i] {
            ' ' => i += 1,
            '[' => {
                out.push(GT::Open);
                func_depth.push(false);
                i += 1;
            }
            ']' => {
                out.push(GT::Close);
                func_depth.pop();
                i += 1;
            }
            ')' => {
                out.push(GT::FuncClose);
                func_depth.pop();
                i += 1;
            }
            '|' if c.get(i + 1) == Some(&'|') => {
                out.push(GT::DoubleBar);
                i += 2;
            }
            '|' => {
                out.push(GT::Bar);
                i += 1;
            }
            '&' if c.get(i + 1) == Some(&'&') => {
                out.push(GT::DoubleAmp);
                i += 2;
            }
            '<' => {
                let end = c[i..].iter().position(|&x| x == '>').map_or(c.len(), |p| i + p);
                out.push(GT::Type(c[i + 1..end].iter().collect()));
                i = end + 1;
            }
            '{' => {
                let end = c[i..].iter().position(|&x| x == '}').map_or(c.len(), |p| i + p);
                out.push(GT::Mult(c[i..=end.min(c.len() - 1)].iter().collect()));
                i = end + 1;
            }
            '?' | '*' | '+' | '#' => {
                // `#{1,2}` and `#?` stay one multiplier.
                let mut m = c[i].to_string();
                i += 1;
                if c.get(i) == Some(&'{') {
                    let end = c[i..].iter().position(|&x| x == '}').map_or(c.len(), |p| i + p);
                    m.extend(&c[i..=end.min(c.len() - 1)]);
                    i = end + 1;
                }
                out.push(GT::Mult(m));
            }
            '/' | ',' => {
                out.push(GT::Lit(c[i]));
                i += 1;
            }
            _ => {
                let start = i;
                while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '-' || c[i] == '_') {
                    i += 1;
                }
                if i == start {
                    out.push(GT::Lit(c[i]));
                    i += 1;
                    continue;
                }
                let w: String = c[start..i].iter().collect();
                if c.get(i) == Some(&'(') {
                    out.push(GT::Func(w));
                    func_depth.push(true);
                    i += 1;
                } else {
                    out.push(GT::Word(w));
                }
            }
        }
    }
    out
}

struct GP {
    t: Vec<GT>,
    i: usize,
}

impl GP {
    fn peek(&self) -> Option<&GT> {
        self.t.get(self.i)
    }

    fn alt_or(&mut self) -> Node {
        let mut parts = vec![self.alt_any()];
        while self.peek() == Some(&GT::Bar) {
            self.i += 1;
            parts.push(self.alt_any());
        }
        if parts.len() == 1 { parts.pop().unwrap_or(Node::Seq(vec![])) } else { Node::OneOf(parts) }
    }

    fn alt_any(&mut self) -> Node {
        let mut parts = vec![self.alt_all()];
        while self.peek() == Some(&GT::DoubleBar) {
            self.i += 1;
            parts.push(self.alt_all());
        }
        if parts.len() == 1 { parts.pop().unwrap_or(Node::Seq(vec![])) } else { Node::AnyOrder(parts) }
    }

    fn alt_all(&mut self) -> Node {
        let mut parts = vec![self.seq()];
        while self.peek() == Some(&GT::DoubleAmp) {
            self.i += 1;
            parts.push(self.seq());
        }
        if parts.len() == 1 { parts.pop().unwrap_or(Node::Seq(vec![])) } else { Node::AllOrder(parts) }
    }

    fn seq(&mut self) -> Node {
        let mut parts = Vec::new();
        while let Some(t) = self.peek() {
            if matches!(t, GT::Bar | GT::DoubleBar | GT::DoubleAmp | GT::Close | GT::FuncClose) {
                break;
            }
            let atom = self.atom();
            parts.push(self.mult(atom));
        }
        if parts.len() == 1 { parts.pop().unwrap_or(Node::Seq(vec![])) } else { Node::Seq(parts) }
    }

    fn atom(&mut self) -> Node {
        let t = self.t[self.i].clone();
        self.i += 1;
        match t {
            GT::Word(w) => Node::Keyword(w),
            GT::Type(ty) => Node::Type(data_type(&ty)),
            GT::Lit(c) => Node::Literal(c),
            GT::Open => {
                let n = self.alt_or();
                if self.peek() == Some(&GT::Close) {
                    self.i += 1;
                }
                n
            }
            GT::Func(name) => {
                let n = self.alt_or();
                if self.peek() == Some(&GT::FuncClose) {
                    self.i += 1;
                }
                Node::Function(name, Box::new(n))
            }
            _ => Node::Seq(vec![]),
        }
    }

    fn mult(&mut self, node: Node) -> Node {
        let Some(GT::Mult(m)) = self.peek().cloned() else { return node };
        self.i += 1;
        let (comma, rest) = match m.strip_prefix('#') {
            Some(r) => (true, r.to_string()),
            None => (false, m.clone()),
        };
        let (min, max) = match rest.as_str() {
            "" if comma => (1, usize::MAX),
            "?" => {
                if comma {
                    return Node::Optional(Box::new(Node::Repeat { node: Box::new(node), min: 1, max: usize::MAX, comma }));
                }
                return Node::Optional(Box::new(node));
            }
            "*" => (0, usize::MAX),
            "+" => (1, usize::MAX),
            r if r.starts_with('{') => {
                let inner = r.trim_start_matches('{').trim_end_matches('}');
                let mut it = inner.split(',');
                let a = it.next().and_then(|x| x.trim().parse().ok()).unwrap_or(1);
                let b = match it.next() {
                    None => a,
                    Some(x) if x.trim().is_empty() => usize::MAX,
                    Some(x) => x.trim().parse().unwrap_or(a),
                };
                (a, b)
            }
            _ => (1, 1),
        };
        let n = Node::Repeat { node: Box::new(node), min, max, comma };
        self.mult(n)
    }
}

fn data_type(name: &str) -> DataType {
    let n = name.trim();
    match n {
        "length" => DataType::Length,
        "length [0,∞]" | "length-nonneg" => DataType::NonNegLength,
        "percentage" => DataType::Percentage,
        "percentage-nonneg" => DataType::NonNegPercentage,
        "length-percentage" => DataType::LengthPercentage,
        "length-percentage-nonneg" => DataType::NonNegLengthPercentage,
        "number" => DataType::Number,
        "number-nonneg" => DataType::NonNegNumber,
        "alpha-value" | "opacity-value" => DataType::AlphaValue,
        "integer" => DataType::Integer,
        "integer-positive" => DataType::PositiveInteger,
        "angle" => DataType::Angle,
        "time" => DataType::Time,
        "time-nonneg" => DataType::NonNegTime,
        "resolution" => DataType::Resolution,
        "flex" => DataType::Flex,
        "color" => DataType::Color,
        "url" => DataType::Url,
        "image" => DataType::Image,
        "string" => DataType::String,
        "custom-ident" => DataType::CustomIdent,
        "dashed-ident" => DataType::DashedIdent,
        "family-name" => DataType::FamilyName,
        "position" => DataType::Position,
        "transform-list" => DataType::TransformList,
        "easing-function" => DataType::TimingFunction,
        "counter" => DataType::Counter,
        "attr" => DataType::Attr,
        "basic-shape" => DataType::ShapeFunction,
        "filter-value-list" => DataType::FilterList,
        "ratio" => DataType::Ratio,
        "line-names" => DataType::LineNames,
        _ => DataType::Any,
    }
}

// ---------------------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------------------

/// Matches the non-whitespace component values `items` against `grammar`; on success
/// returns the canonical serialization of the value.
pub fn match_value(grammar: &Node, items: &[&Cv]) -> bool {
    let mut m = Matcher { items };
    m.node(grammar, 0).into_iter().any(|end| end == items.len())
}

struct Matcher<'a> {
    items: &'a [&'a Cv],
}

impl Matcher<'_> {
    /// All positions where `node` can end when started at `pos` (backtracking).
    fn node(&mut self, node: &Node, pos: usize) -> Vec<usize> {
        match node {
            Node::Keyword(k) => match self.items.get(pos) {
                Some(cv) if cv.is_ident(k) => vec![pos + 1],
                _ => vec![],
            },
            Node::Literal(c) => match self.items.get(pos) {
                Some(Cv::Token(Tok::Comma)) if *c == ',' => vec![pos + 1],
                Some(cv) if cv.is_delim(*c) => vec![pos + 1],
                _ => vec![],
            },
            Node::Type(t) => self.data(*t, pos),
            Node::Seq(parts) => {
                let mut cur = vec![pos];
                for p in parts {
                    let mut next = Vec::new();
                    for &s in &cur {
                        for e in self.node(p, s) {
                            if !next.contains(&e) {
                                next.push(e);
                            }
                        }
                    }
                    if next.is_empty() {
                        return next;
                    }
                    cur = next;
                }
                cur
            }
            Node::OneOf(parts) => {
                let mut out = Vec::new();
                for p in parts {
                    for e in self.node(p, pos) {
                        if !out.contains(&e) {
                            out.push(e);
                        }
                    }
                }
                out
            }
            Node::AnyOrder(parts) => self.unordered(parts, pos, false),
            Node::AllOrder(parts) => self.unordered(parts, pos, true),
            Node::Optional(n) => {
                let mut out = vec![pos];
                for e in self.node(n, pos) {
                    if !out.contains(&e) {
                        out.push(e);
                    }
                }
                out
            }
            Node::Repeat { node, min, max, comma } => {
                let mut out = Vec::new();
                if *min == 0 {
                    out.push(pos);
                }
                let mut frontier = vec![pos];
                let mut count = 0;
                while !frontier.is_empty() && count < *max {
                    let mut next = Vec::new();
                    for &s in &frontier {
                        let start = if *comma && count > 0 {
                            match self.items.get(s) {
                                Some(cv) if cv.is_comma() => s + 1,
                                _ => continue,
                            }
                        } else {
                            s
                        };
                        for e in self.node(node, start) {
                            if e > s && !next.contains(&e) {
                                next.push(e);
                            }
                        }
                    }
                    count += 1;
                    if count >= *min {
                        for &e in &next {
                            if !out.contains(&e) {
                                out.push(e);
                            }
                        }
                    }
                    frontier = next;
                    if count > 64 {
                        break;
                    }
                }
                out
            }
            Node::Function(name, inner) => match self.items.get(pos) {
                Some(Cv::Function { name: n, args }) if n.eq_ignore_ascii_case(name) => {
                    let inner_items: Vec<&Cv> = args.iter().filter(|c| !c.is_ws()).collect();
                    let mut m = Matcher { items: &inner_items };
                    if m.node(inner, 0).contains(&inner_items.len()) { vec![pos + 1] } else { vec![] }
                }
                _ => vec![],
            },
        }
    }

    fn unordered(&mut self, parts: &[Node], pos: usize, all: bool) -> Vec<usize> {
        // Depth-first over which parts were used; parts are few (at most ~8).
        let mut out = Vec::new();
        let mut stack: Vec<(usize, u32)> = vec![(pos, 0)];
        let full = (1u32 << parts.len()) - 1;
        let mut seen: Vec<(usize, u32)> = Vec::new();
        while let Some((p, used)) = stack.pop() {
            if seen.contains(&(p, used)) {
                continue;
            }
            seen.push((p, used));
            if used != 0 && (!all || used == full) && !out.contains(&p) {
                out.push(p);
            }
            for (k, part) in parts.iter().enumerate() {
                if used & (1 << k) != 0 {
                    continue;
                }
                // A part may match nothing (`fill?`); the used mask still grows, so
                // the search ends.
                for e in self.node(part, p) {
                    stack.push((e, used | (1 << k)));
                }
            }
        }
        out
    }

    fn data(&mut self, t: DataType, pos: usize) -> Vec<usize> {
        let Some(cv) = self.items.get(pos) else { return vec![] };
        // A position may span several items.
        if t == DataType::Position {
            return position_ends(self.items, pos);
        }
        if t == DataType::TransformList {
            let mut e = pos;
            while self.items.get(e).is_some_and(|c| c.function_name().is_some_and(is_transform_function)) {
                e += 1;
            }
            if e > pos || cv.is_ident("none") {
                return vec![if e > pos { e } else { pos + 1 }];
            }
            return vec![];
        }
        if t == DataType::FilterList {
            let mut e = pos;
            while self.items.get(e).is_some_and(|c| {
                c.function_name().is_some_and(is_filter_function) || matches!(c, Cv::Token(Tok::Url(_)))
            }) {
                e += 1;
            }
            return if e > pos { vec![e] } else { vec![] };
        }
        if t == DataType::Ratio {
            // <number [0,∞]> [ / <number [0,∞]> ]?
            if !is_number(cv, true) {
                return vec![];
            }
            let mut out = vec![pos + 1];
            if self.items.get(pos + 1).is_some_and(|c| c.is_delim('/')) && self.items.get(pos + 2).is_some_and(|c| is_number(c, true)) {
                out.push(pos + 3);
            }
            return out;
        }
        if t == DataType::LineNames {
            return match cv {
                Cv::Block { open: '[', body } if body.iter().all(|c| c.is_ws() || c.ident().is_some()) => vec![pos + 1],
                _ => vec![],
            };
        }
        if t == DataType::Any {
            return (pos + 1..=self.items.len()).collect();
        }
        if matches_single(t, cv) { vec![pos + 1] } else { vec![] }
    }
}

fn is_transform_function(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "matrix" | "matrix3d" | "translate" | "translate3d" | "translatex" | "translatey" | "translatez" | "scale"
            | "scale3d" | "scalex" | "scaley" | "scalez" | "rotate" | "rotate3d" | "rotatex" | "rotatey" | "rotatez"
            | "skew" | "skewx" | "skewy" | "perspective"
    )
}

fn is_filter_function(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "blur" | "brightness" | "contrast" | "drop-shadow" | "grayscale" | "hue-rotate" | "invert" | "opacity"
            | "saturate" | "sepia"
    )
}

fn is_math_function(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "calc" | "min" | "max" | "clamp" | "round" | "mod" | "rem" | "sin" | "cos" | "tan" | "asin" | "acos"
            | "atan" | "atan2" | "pow" | "sqrt" | "hypot" | "log" | "exp" | "abs" | "sign" | "-webkit-calc"
            | "calc-size"
    )
}

const LENGTH_UNITS: &[&str] = &[
    "px", "em", "rem", "ex", "rex", "ch", "rch", "cap", "rcap", "ic", "ric", "lh", "rlh", "vw", "vh", "vi", "vb",
    "vmin", "vmax", "svw", "svh", "svi", "svb", "svmin", "svmax", "lvw", "lvh", "lvi", "lvb", "lvmin", "lvmax",
    "dvw", "dvh", "dvi", "dvb", "dvmin", "dvmax", "cqw", "cqh", "cqi", "cqb", "cqmin", "cqmax", "cm", "mm", "q",
    "in", "pt", "pc",
];

fn unit_is(unit: &str, list: &[&str]) -> bool {
    list.iter().any(|u| unit.eq_ignore_ascii_case(u))
}

/// Whether a math function (`calc()`, `min()`, ...) can stand for a `t`: its numeric
/// type (CSS Values 4 §10.9) must be the type `t` takes, so `calc(1deg)` is no length
/// and `calc(1px + 1%)` is a length-percentage but not a length. An expression the
/// Typed OM model cannot type (one with `var()` or a function it does not know) is
/// accepted, as the grammar cannot rule it out.
fn math_fits(t: DataType, cv: &Cv) -> bool {
    use crate::typed_om_houdini::{CssBaseType, CssNumericValue};
    let accepts_math = matches!(
        t,
        DataType::Length
            | DataType::NonNegLength
            | DataType::Percentage
            | DataType::NonNegPercentage
            | DataType::LengthPercentage
            | DataType::NonNegLengthPercentage
            | DataType::Number
            | DataType::NonNegNumber
            | DataType::AlphaValue
            | DataType::Integer
            | DataType::PositiveInteger
            | DataType::Angle
            | DataType::Time
            | DataType::NonNegTime
            | DataType::Resolution
    );
    if !accepts_math {
        return false;
    }
    let text = super::syntax::serialize_cvs(std::slice::from_ref(cv));
    let Ok(value) = CssNumericValue::parse(&text) else { return true };
    let ty = value.numeric_type();
    let only = |base: CssBaseType| {
        let mut want = crate::typed_om_houdini::CssNumericType::number();
        want.set_exponent(base, 1);
        ty.length == want.length
            && ty.angle == want.angle
            && ty.time == want.time
            && ty.frequency == want.frequency
            && ty.resolution == want.resolution
            && ty.flex == want.flex
            && ty.percent == want.percent
    };
    let number = only_number(&ty);
    match t {
        DataType::Length | DataType::NonNegLength => only(CssBaseType::Length) && ty.percent_hint.is_none(),
        DataType::Percentage | DataType::NonNegPercentage => only(CssBaseType::Percent),
        DataType::LengthPercentage | DataType::NonNegLengthPercentage => {
            only(CssBaseType::Length) || only(CssBaseType::Percent)
        }
        DataType::Number | DataType::NonNegNumber | DataType::Integer | DataType::PositiveInteger => number,
        DataType::AlphaValue => number || only(CssBaseType::Percent),
        DataType::Angle => only(CssBaseType::Angle),
        DataType::Time | DataType::NonNegTime => only(CssBaseType::Time),
        DataType::Resolution => only(CssBaseType::Resolution),
        _ => false,
    }
}

fn only_number(ty: &crate::typed_om_houdini::CssNumericType) -> bool {
    ty.length == 0
        && ty.angle == 0
        && ty.time == 0
        && ty.frequency == 0
        && ty.resolution == 0
        && ty.flex == 0
        && ty.percent == 0
        && ty.percent_hint.is_none()
}

fn is_number(cv: &Cv, nonneg: bool) -> bool {
    match cv {
        Cv::Token(Tok::Number { value, .. }) => !nonneg || *value >= 0.0,
        Cv::Function { name, .. } => is_math_function(name),
        _ => false,
    }
}

/// Whether one component value is a valid `t`.
pub fn matches_single(t: DataType, cv: &Cv) -> bool {
    if let Cv::Function { name, .. } = cv
        && is_math_function(name)
    {
        return math_fits(t, cv);
    }
    match (t, cv) {
        (DataType::Length, Cv::Token(Tok::Dimension { unit, .. })) => unit_is(unit, LENGTH_UNITS),
        (DataType::NonNegLength, Cv::Token(Tok::Dimension { unit, value, .. })) => *value >= 0.0 && unit_is(unit, LENGTH_UNITS),
        // Unitless zero is a length.
        (DataType::Length | DataType::NonNegLength | DataType::LengthPercentage | DataType::NonNegLengthPercentage, Cv::Token(Tok::Number { value, .. })) => {
            *value == 0.0
        }
        (DataType::Percentage | DataType::LengthPercentage, Cv::Token(Tok::Percentage { .. })) => true,
        (DataType::NonNegPercentage | DataType::NonNegLengthPercentage, Cv::Token(Tok::Percentage { value, .. })) => *value >= 0.0,
        (DataType::LengthPercentage, Cv::Token(Tok::Dimension { unit, .. })) => unit_is(unit, LENGTH_UNITS),
        (DataType::NonNegLengthPercentage, Cv::Token(Tok::Dimension { unit, value, .. })) => *value >= 0.0 && unit_is(unit, LENGTH_UNITS),
        (DataType::Number, Cv::Token(Tok::Number { .. })) => true,
        (DataType::NonNegNumber, Cv::Token(Tok::Number { value, .. })) => *value >= 0.0,
        (DataType::AlphaValue, Cv::Token(Tok::Number { value, .. } | Tok::Percentage { value, .. })) => *value >= 0.0,
        (DataType::Integer, Cv::Token(Tok::Number { kind: NumKind::Integer, .. })) => true,
        (DataType::PositiveInteger, Cv::Token(Tok::Number { kind: NumKind::Integer, value, .. })) => *value >= 1.0,
        (DataType::Angle, Cv::Token(Tok::Dimension { unit, .. })) => unit_is(unit, &["deg", "grad", "rad", "turn"]),
        (DataType::Angle, Cv::Token(Tok::Number { value, .. })) => *value == 0.0,
        (DataType::Time, Cv::Token(Tok::Dimension { unit, .. })) => unit_is(unit, &["s", "ms"]),
        (DataType::NonNegTime, Cv::Token(Tok::Dimension { unit, value, .. })) => *value >= 0.0 && unit_is(unit, &["s", "ms"]),
        (DataType::Resolution, Cv::Token(Tok::Dimension { unit, .. })) => unit_is(unit, &["dpi", "dpcm", "dppx", "x"]),
        (DataType::Flex, Cv::Token(Tok::Dimension { unit, value, .. })) => *value >= 0.0 && unit.eq_ignore_ascii_case("fr"),
        (DataType::Color, cv) => is_color(cv),
        (DataType::Url, Cv::Token(Tok::Url(_))) => true,
        (DataType::Url, Cv::Function { name, args }) => {
            name.eq_ignore_ascii_case("url") && args.iter().filter(|c| !c.is_ws()).count() == 1
                && args.iter().any(|c| matches!(c, Cv::Token(Tok::Str(_))))
        }
        (DataType::Image, cv) => is_image(cv),
        (DataType::String, Cv::Token(Tok::Str(_))) => true,
        (DataType::CustomIdent, Cv::Token(Tok::Ident(s))) => {
            !matches!(s.to_ascii_lowercase().as_str(), "inherit" | "initial" | "unset" | "default" | "revert" | "revert-layer" | "revert-rule")
        }
        (DataType::DashedIdent, Cv::Token(Tok::Ident(s))) => s.starts_with("--"),
        (DataType::Counter, Cv::Function { name, args }) => {
            let n = name.to_ascii_lowercase();
            (n == "counter" || n == "counters") && args.iter().any(|c| c.ident().is_some())
        }
        (DataType::Attr, Cv::Function { name, .. }) => name.eq_ignore_ascii_case("attr"),
        (DataType::ShapeFunction, Cv::Function { name, .. }) => matches!(
            name.to_ascii_lowercase().as_str(),
            "inset" | "circle" | "ellipse" | "polygon" | "path" | "rect" | "xywh" | "shape"
        ),
        (DataType::TimingFunction, Cv::Token(Tok::Ident(s))) => matches!(
            s.to_ascii_lowercase().as_str(),
            "linear" | "ease" | "ease-in" | "ease-out" | "ease-in-out" | "step-start" | "step-end"
        ),
        (DataType::TimingFunction, Cv::Function { name, .. }) => {
            matches!(name.to_ascii_lowercase().as_str(), "cubic-bezier" | "steps" | "linear")
        }
        _ => false,
    }
}

const NAMED_COLORS: &[&str] = &[
    "aliceblue", "antiquewhite", "aqua", "aquamarine", "azure", "beige", "bisque", "black", "blanchedalmond",
    "blue", "blueviolet", "brown", "burlywood", "cadetblue", "chartreuse", "chocolate", "coral", "cornflowerblue",
    "cornsilk", "crimson", "cyan", "darkblue", "darkcyan", "darkgoldenrod", "darkgray", "darkgreen", "darkgrey",
    "darkkhaki", "darkmagenta", "darkolivegreen", "darkorange", "darkorchid", "darkred", "darksalmon",
    "darkseagreen", "darkslateblue", "darkslategray", "darkslategrey", "darkturquoise", "darkviolet", "deeppink",
    "deepskyblue", "dimgray", "dimgrey", "dodgerblue", "firebrick", "floralwhite", "forestgreen", "fuchsia",
    "gainsboro", "ghostwhite", "gold", "goldenrod", "gray", "green", "greenyellow", "grey", "honeydew", "hotpink",
    "indianred", "indigo", "ivory", "khaki", "lavender", "lavenderblush", "lawngreen", "lemonchiffon", "lightblue",
    "lightcoral", "lightcyan", "lightgoldenrodyellow", "lightgray", "lightgreen", "lightgrey", "lightpink",
    "lightsalmon", "lightseagreen", "lightskyblue", "lightslategray", "lightslategrey", "lightsteelblue",
    "lightyellow", "lime", "limegreen", "linen", "magenta", "maroon", "mediumaquamarine", "mediumblue",
    "mediumorchid", "mediumpurple", "mediumseagreen", "mediumslateblue", "mediumspringgreen", "mediumturquoise",
    "mediumvioletred", "midnightblue", "mintcream", "mistyrose", "moccasin", "navajowhite", "navy", "oldlace",
    "olive", "olivedrab", "orange", "orangered", "orchid", "palegoldenrod", "palegreen", "paleturquoise",
    "palevioletred", "papayawhip", "peachpuff", "peru", "pink", "plum", "powderblue", "purple", "rebeccapurple",
    "red", "rosybrown", "royalblue", "saddlebrown", "salmon", "sandybrown", "seagreen", "seashell", "sienna",
    "silver", "skyblue", "slateblue", "slategray", "slategrey", "snow", "springgreen", "steelblue", "tan", "teal",
    "thistle", "tomato", "turquoise", "violet", "wheat", "white", "whitesmoke", "yellow", "yellowgreen",
    "transparent", "currentcolor",
];

const SYSTEM_COLORS: &[&str] = &[
    "accentcolor", "accentcolortext", "activetext", "buttonborder", "buttonface", "buttontext", "canvas",
    "canvastext", "field", "fieldtext", "graytext", "highlight", "highlighttext", "linktext", "mark", "marktext",
    "selecteditem", "selecteditemtext", "visitedtext", "activeborder", "activecaption", "appworkspace",
    "background", "buttonhighlight", "buttonshadow", "captiontext", "inactiveborder", "inactivecaption",
    "inactivecaptiontext", "infobackground", "infotext", "menu", "menutext", "scrollbar", "threeddarkshadow",
    "threedface", "threedhighlight", "threedlightshadow", "threedshadow", "window", "windowframe", "windowtext",
    "-webkit-link", "-webkit-focus-ring-color",
];

pub fn is_named_color(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    NAMED_COLORS.contains(&l.as_str()) || SYSTEM_COLORS.contains(&l.as_str())
}

pub fn is_color(cv: &Cv) -> bool {
    match cv {
        Cv::Token(Tok::Ident(s)) => is_named_color(s),
        Cv::Token(Tok::Hash { value, .. }) => {
            matches!(value.len(), 3 | 4 | 6 | 8) && value.chars().all(|c| c.is_ascii_hexdigit())
        }
        Cv::Function { name, args } => {
            let n = name.to_ascii_lowercase();
            match n.as_str() {
                "rgb" | "rgba" | "hsl" | "hsla" => parse_legacy_color(&n, args).is_some() || modern_color_args(args),
                "hwb" | "lab" | "lch" | "oklab" | "oklch" | "color" | "color-mix" | "light-dark" | "contrast-color"
                | "device-cmyk" => true,
                _ => false,
            }
        }
        _ => false,
    }
}

fn modern_color_args(args: &[Cv]) -> bool {
    let items: Vec<&Cv> = args.iter().filter(|c| !c.is_ws()).collect();
    // `rgb(from x r g b)` relative colors and space-separated forms.
    if items.first().is_some_and(|c| c.is_ident("from")) {
        return true;
    }
    !items.iter().any(|c| c.is_comma())
        && (3..=5).contains(&items.len())
        && items.iter().all(|c| {
            matches!(c, Cv::Token(Tok::Number { .. } | Tok::Percentage { .. } | Tok::Dimension { .. }) | Cv::Function { .. })
                || c.is_delim('/')
                || c.is_ident("none")
        })
}

/// An `rgb()`/`hsl()` color as 8-bit RGBA, for the canonical `rgb(r, g, b)` form.
fn parse_legacy_color(name: &str, args: &[Cv]) -> Option<[f64; 4]> {
    let items: Vec<&Cv> = args.iter().filter(|c| !c.is_ws()).collect();
    let (vals, alpha): (Vec<&Cv>, Option<&Cv>) = if items.iter().any(|c| c.is_comma()) {
        let parts: Vec<&Cv> = items.iter().copied().filter(|c| !c.is_comma()).collect();
        let commas = items.iter().filter(|c| c.is_comma()).count();
        if commas + 1 != parts.len() || !(3..=4).contains(&parts.len()) {
            return None;
        }
        (parts[..3].to_vec(), parts.get(3).copied())
    } else {
        let slash = items.iter().position(|c| c.is_delim('/'));
        match slash {
            Some(s) => {
                if s != 3 || items.len() != 5 {
                    return None;
                }
                (items[..3].to_vec(), Some(items[4]))
            }
            None => {
                if items.len() != 3 {
                    return None;
                }
                (items.clone(), None)
            }
        }
    };
    let num = |cv: &Cv| -> Option<(f64, bool)> {
        match cv {
            Cv::Token(Tok::Number { value, .. }) => Some((*value, false)),
            Cv::Token(Tok::Percentage { value, .. }) => Some((*value, true)),
            _ => None,
        }
    };
    let a = match alpha {
        None => 1.0,
        Some(cv) => {
            let (v, pct) = num(cv)?;
            (if pct { v / 100.0 } else { v }).clamp(0.0, 1.0)
        }
    };
    if name.starts_with("rgb") {
        let mut out = [0.0; 4];
        for (k, cv) in vals.iter().enumerate() {
            let (v, pct) = num(cv)?;
            out[k] = (if pct { v * 2.55 } else { v }).clamp(0.0, 255.0);
        }
        out[3] = a;
        return Some(out);
    }
    // hsl
    let h = match vals[0] {
        Cv::Token(Tok::Number { value, .. }) => *value,
        Cv::Token(Tok::Dimension { value, unit, .. }) => match unit.to_ascii_lowercase().as_str() {
            "deg" => *value,
            "rad" => value.to_degrees(),
            "grad" => value * 0.9,
            "turn" => value * 360.0,
            _ => return None,
        },
        _ => return None,
    };
    let s = match vals[1] {
        Cv::Token(Tok::Percentage { value, .. }) => value.clamp(0.0, 100.0) / 100.0,
        Cv::Token(Tok::Number { value, .. }) => value.clamp(0.0, 100.0) / 100.0,
        _ => return None,
    };
    let l = match vals[2] {
        Cv::Token(Tok::Percentage { value, .. }) => value.clamp(0.0, 100.0) / 100.0,
        Cv::Token(Tok::Number { value, .. }) => value.clamp(0.0, 100.0) / 100.0,
        _ => return None,
    };
    let (r, g, b) = hsl_to_rgb(h.rem_euclid(360.0), s, l);
    Some([r * 255.0, g * 255.0, b * 255.0, a])
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    let f = |n: f64| {
        let k = (n + h / 30.0) % 12.0;
        let a = s * l.min(1.0 - l);
        l - a * (-1.0f64).max((k - 3.0).min(9.0 - k).min(1.0))
    };
    (f(0.0), f(8.0), f(4.0))
}

fn rgba_text(c: [f64; 4]) -> String {
    let ch = |v: f64| (v.round() as i64).clamp(0, 255);
    if (c[3] - 1.0).abs() < 1e-9 {
        format!("rgb({}, {}, {})", ch(c[0]), ch(c[1]), ch(c[2]))
    } else {
        // Alpha keeps up to 3 decimals as 8-bit storage would round-trip.
        let a = (c[3] * 255.0).round() / 255.0;
        let mut a_text = format!("{:.3}", a);
        if let Some(two) = format!("{:.2}", a).parse::<f64>().ok().filter(|v| ((v * 255.0).round() / 255.0 - a).abs() < 1e-9) {
            a_text = format_number(two);
        } else {
            while a_text.ends_with('0') {
                a_text.pop();
            }
            if a_text.ends_with('.') {
                a_text.pop();
            }
        }
        format!("rgba({}, {}, {}, {})", ch(c[0]), ch(c[1]), ch(c[2]), a_text)
    }
}

fn hex_color(value: &str) -> Option<[f64; 4]> {
    let v: Vec<u32> = value.chars().map(|c| c.to_digit(16)).collect::<Option<_>>()?;
    let pair = |a: u32, b: u32| f64::from(a * 16 + b);
    match v.len() {
        3 => Some([pair(v[0], v[0]), pair(v[1], v[1]), pair(v[2], v[2]), 1.0]),
        4 => Some([pair(v[0], v[0]), pair(v[1], v[1]), pair(v[2], v[2]), pair(v[3], v[3]) / 255.0]),
        6 => Some([pair(v[0], v[1]), pair(v[2], v[3]), pair(v[4], v[5]), 1.0]),
        8 => Some([pair(v[0], v[1]), pair(v[2], v[3]), pair(v[4], v[5]), pair(v[6], v[7]) / 255.0]),
        _ => None,
    }
}

fn is_image(cv: &Cv) -> bool {
    match cv {
        Cv::Token(Tok::Url(_)) => true,
        Cv::Function { name, .. } => matches!(
            name.to_ascii_lowercase().as_str(),
            "url" | "linear-gradient" | "radial-gradient" | "conic-gradient" | "repeating-linear-gradient"
                | "repeating-radial-gradient" | "repeating-conic-gradient" | "-webkit-linear-gradient"
                | "-webkit-radial-gradient" | "-webkit-repeating-linear-gradient" | "-webkit-repeating-radial-gradient"
                | "-webkit-gradient" | "image-set" | "-webkit-image-set" | "cross-fade" | "-webkit-cross-fade"
                | "element" | "-moz-element" | "paint" | "image" | "light-dark"
        ),
        _ => false,
    }
}

/// `<position>` (CSS Values 4 §9.1, plus the legacy three-value form for
/// `background-position`): every end position it can stop at.
fn position_ends(items: &[&Cv], pos: usize) -> Vec<usize> {
    let lp = |cv: &&Cv| matches_single(DataType::LengthPercentage, cv);
    let horiz = |cv: &&Cv| cv.is_ident("left") || cv.is_ident("right");
    let vert = |cv: &&Cv| cv.is_ident("top") || cv.is_ident("bottom");
    let center = |cv: &&Cv| cv.is_ident("center");
    let kw = |cv: &&Cv| horiz(cv) || vert(cv) || center(cv);
    let get = |k: usize| items.get(pos + k);
    let mut out = Vec::new();
    // One value.
    if get(0).is_some_and(|c| kw(c) || lp(c)) {
        out.push(pos + 1);
    }
    // Two values.
    if let (Some(a), Some(b)) = (get(0), get(1)) {
        let a_h = horiz(a) || center(a) || lp(a);
        let b_v = vert(b) || center(b) || lp(b);
        let swapped = (vert(a) || center(a)) && (horiz(b) || center(b));
        if (a_h && b_v) || swapped {
            out.push(pos + 2);
        }
    }
    // Four values: [left|right] lp [top|bottom] lp (either order); three values too.
    if let (Some(a), Some(b), Some(c)) = (get(0), get(1), get(2)) {
        let pairs3 = (horiz(a) && lp(b) && (vert(c) || center(c)))
            || ((horiz(a) || center(a)) && vert(b) && lp(c))
            || (vert(a) && lp(b) && (horiz(c) || center(c)))
            || ((vert(a) || center(a)) && horiz(b) && lp(c));
        if pairs3 {
            out.push(pos + 3);
        }
        if let Some(d) = get(3)
            && ((horiz(a) && lp(b) && vert(c) && lp(d)) || (vert(a) && lp(b) && horiz(c) && lp(d)))
        {
            out.push(pos + 4);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------
// Canonical serialization of specified values
// ---------------------------------------------------------------------------------------

/// How a property's value text is canonicalized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Canon {
    /// Keywords lower-cased, numbers and colors canonical.
    Standard,
    /// Identifiers keep their case (names: counters, animations, grid areas, fonts).
    PreserveIdents,
    /// `font-family`: family names unquoted when they are plain identifiers.
    FontFamily,
}

/// Canonical text of a valid value (CSSOM "serialize a CSS value" for specified values).
pub fn canonical(cvs: &[Cv], canon: Canon) -> String {
    let items: Vec<&Cv> = cvs.iter().filter(|c| !c.is_ws()).collect();
    if canon == Canon::FontFamily {
        return serialize_font_family(cvs);
    }
    let mut out = String::new();
    let mut prev: Option<&Cv> = None;
    for cv in items {
        if cv.is_comma() {
            out.push_str(", ");
            prev = Some(cv);
            continue;
        }
        if let Some(p) = prev
            && !p.is_comma()
        {
            // `/` keeps spaces around it in specified values (`1px / 2px`).
            out.push(' ');
        }
        out.push_str(&canonical_cv(cv, canon));
        prev = Some(cv);
    }
    out
}

fn canonical_cv(cv: &Cv, canon: Canon) -> String {
    match cv {
        Cv::Token(Tok::Ident(s)) => {
            if canon == Canon::PreserveIdents && !is_named_color(s) && !is_css_wide(s) {
                serialize_ident(s)
            } else {
                serialize_ident(&s.to_ascii_lowercase())
            }
        }
        Cv::Token(Tok::Hash { value, .. }) => match hex_color(value) {
            Some(c) => rgba_text(c),
            None => format!("#{value}"),
        },
        Cv::Token(Tok::Str(s)) => serialize_string(s),
        Cv::Token(Tok::Url(u)) => serialize_url(u),
        Cv::Token(Tok::Number { value, .. }) => format_number(*value),
        Cv::Token(Tok::Percentage { value, .. }) => format!("{}%", format_number(*value)),
        Cv::Token(Tok::Dimension { value, unit, .. }) => {
            format!("{}{}", format_number(*value), serialize_ident(&unit.to_ascii_lowercase()))
        }
        Cv::Token(t) => super::syntax::serialize_token(t),
        Cv::Function { name, args } => canonical_function(name, args, canon),
        Cv::Block { open, body } => {
            let close = match open {
                '[' => ']',
                '(' => ')',
                _ => '}',
            };
            let inner = canonical(body, Canon::PreserveIdents);
            format!("{open}{inner}{close}")
        }
    }
}

fn is_css_wide(s: &str) -> bool {
    matches!(s.to_ascii_lowercase().as_str(), "inherit" | "initial" | "unset" | "revert" | "revert-layer" | "revert-rule")
}

fn canonical_function(name: &str, args: &[Cv], canon: Canon) -> String {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "url" => {
            let s = args.iter().find_map(|c| match c {
                Cv::Token(Tok::Str(s)) => Some(s.clone()),
                _ => None,
            });
            return serialize_url(&s.unwrap_or_default());
        }
        "rgb" | "rgba" | "hsl" | "hsla" => {
            if let Some(c) = parse_legacy_color(&lower, args) {
                return rgba_text(c);
            }
        }
        "counter" => {
            // `counter(name, decimal)` drops the default style.
            let parts = super::syntax::split_commas(args);
            if parts.len() == 2 && super::syntax::trim_ws(parts[1]).first().is_some_and(|c| c.is_ident("decimal")) {
                return format!("counter({})", canonical(parts[0], Canon::PreserveIdents));
            }
            return format!("counter({})", canonical(args, Canon::PreserveIdents));
        }
        "counters" => return format!("counters({})", canonical(args, Canon::PreserveIdents)),
        "attr" => {
            // Kept as written (whitespace included), as browsers do.
            return format!("attr({})", super::syntax::serialize_raw(args).replace('\u{0}', ""));
        }
        "var" | "env" => return format!("{lower}({})", super::syntax::serialize_raw(args)),
        _ => {}
    }
    let inner = canonical(args, if canon == Canon::FontFamily { Canon::Standard } else { canon });
    format!("{}({})", serialize_ident(&lower), inner)
}

fn serialize_font_family(cvs: &[Cv]) -> String {
    let mut names = Vec::new();
    for part in super::syntax::split_commas(cvs) {
        let items: Vec<&Cv> = part.iter().filter(|c| !c.is_ws()).collect();
        match items.as_slice() {
            [Cv::Token(Tok::Str(s))] => {
                // A quoted name that reads as plain identifiers loses its quotes, unless
                // it would then mean a generic family or CSS-wide keyword.
                let words: Vec<&str> = s.split(' ').collect();
                let plain = !s.is_empty()
                    && words.iter().all(|w| !w.is_empty() && serialize_ident(w) == *w && !w.starts_with("--"))
                    && !is_generic_family(s)
                    && !is_css_wide(s)
                    && !s.eq_ignore_ascii_case("default");
                if plain { names.push(s.clone()) } else { names.push(serialize_string(s)) }
            }
            idents => {
                let words: Vec<String> = idents
                    .iter()
                    .filter_map(|c| c.ident().map(|w| if is_generic_family(w) && idents.len() == 1 { w.to_ascii_lowercase() } else { serialize_ident(w) }))
                    .collect();
                names.push(words.join(" "));
            }
        }
    }
    names.join(", ")
}

pub fn is_generic_family(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui" | "ui-serif" | "ui-sans-serif"
            | "ui-monospace" | "ui-rounded" | "math" | "emoji" | "fangsong" | "-apple-system"
    )
}

// ---------------------------------------------------------------------------------------
// Compiled grammar cache
// ---------------------------------------------------------------------------------------

/// Compiled grammars keyed by their definition text.
pub fn grammar(def: &'static str) -> &'static Node {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<&'static str, &'static Node>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = map.get(def) {
        return n;
    }
    let leaked: &'static Node = Box::leak(Box::new(compile(def)));
    map.insert(def, leaked);
    leaked
}

/// Whether `cvs` contains `var()`/`env()`/`attr()` anywhere (pending substitution).
pub fn has_substitution(cvs: &[Cv]) -> bool {
    cvs.iter().any(|c| match c {
        Cv::Function { name, args } => {
            matches!(name.to_ascii_lowercase().as_str(), "var" | "env" | "attr" | "if" | "inherit") || has_substitution(args)
        }
        Cv::Block { body, .. } => has_substitution(body),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::super::syntax::parse_components;
    use super::*;

    fn ok(def: &str, value: &str) -> bool {
        let g = compile(def);
        let cvs = parse_components(value);
        let items: Vec<&Cv> = cvs.iter().filter(|c| !c.is_ws()).collect();
        match_value(&g, &items)
    }

    #[test]
    fn grammar_combinators() {
        assert!(ok("<length-percentage> | auto", "10px"));
        assert!(ok("<length-percentage> | auto", "AUTO"));
        assert!(!ok("<length-percentage> | auto", "red"));
        assert!(ok("[ <length> | auto ]{1,4}", "1px auto 2px 0"));
        assert!(!ok("[ <length> | auto ]{1,4}", "1px 1px 1px 1px 1px"));
        assert!(ok("<line-width> || <line-style> || <color>".replace("<line-width>", "<length-nonneg>").replace("<line-style>", "solid").as_str(), "red 1px solid"));
        assert!(ok("<length>#", "1px, 2px,3px"));
        assert!(!ok("<length>#", "1px 2px"));
        assert!(ok("normal | <number-nonneg> | <length-percentage-nonneg>", "1.5"));
        assert!(!ok("<number-nonneg>", "-1"));
        assert!(ok("a && b", "b a"));
        assert!(!ok("a && b", "a"));
        assert!(ok("rect( <length>#{4} )", "rect(1px, 2px, 3px, 4px)"));
        assert!(ok("<position>", "left 10px top 20%"));
        assert!(ok("<position>", "center"));
        assert!(ok("<color>", "rgb(1 2 3 / 50%)"));
        assert!(!ok("<color>", "rgb(1, 2)"));
        assert!(ok("<length>", "calc(1px + 2em)"));
    }

    #[test]
    fn canonical_values() {
        let c = |v: &str| canonical(&parse_components(v), Canon::Standard);
        assert_eq!(c(".5em"), "0.5em");
        assert_eq!(c("-0"), "0");
        assert_eq!(c("url(a.png)"), "url(\"a.png\")");
        assert_eq!(c("'x'"), "\"x\"");
        assert_eq!(c("#F00"), "rgb(255, 0, 0)");
        assert_eq!(c("rgba(5,7,10,.5)"), "rgba(5, 7, 10, 0.5)");
        assert_eq!(c("hsl(120, 100%, 50%)"), "rgb(0, 255, 0)");
        assert_eq!(c("SOLID  1PX"), "solid 1px");
        assert_eq!(c("counter(par-num, decimal)"), "counter(par-num)");
        assert_eq!(c("RED"), "red");
        let f = |v: &str| canonical(&parse_components(v), Canon::FontFamily);
        assert_eq!(f("'Lucida Grande', serif"), "Lucida Grande, serif");
        assert_eq!(f("'serif'"), "\"serif\"");
        assert_eq!(f("Times   New Roman"), "Times New Roman");
    }
}
