//! CSS math functions: `calc()`, `min()`, `max()`, `clamp()` (CSS Values 4 §10).
//!
//! Expressions are parsed into a [`CalcNode`] tree and kept symbolic: font-relative and
//! viewport units are resolved by the style system, percentages only by layout once
//! the containing block is known.

use crate::token::{DimensionUnit, Token};

/// Linear combination of unit terms: `px + em·font + rem·root + pct% + vw + vh`
/// (or a plain `number` for unitless math).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CalcTerms {
    pub px: f32,
    pub em: f32,
    pub rem: f32,
    pub pct: f32,
    pub vw: f32,
    pub vh: f32,
    /// `vmin` / `vmax` (percent of the smaller / larger viewport side).
    pub vmin: f32,
    pub vmax: f32,
    /// Container query units, in [`CQ_UNITS`] order: `cqw cqh cqi cqb cqmin cqmax`.
    pub cq: [f32; 6],
    pub number: f32,
}

/// Spelling of the container query units held in [`CalcTerms::cq`].
pub const CQ_UNITS: [&str; 6] = ["cqw", "cqh", "cqi", "cqb", "cqmin", "cqmax"];

impl CalcTerms {
    fn scaled(self, k: f32) -> Self {
        // An absent unit stays absent: `0 * infinity` must not turn into NaN.
        let m = |v: f32| if v == 0.0 { 0.0 } else { v * k };
        Self {
            px: m(self.px),
            em: m(self.em),
            rem: m(self.rem),
            pct: m(self.pct),
            vw: m(self.vw),
            vh: m(self.vh),
            vmin: m(self.vmin),
            vmax: m(self.vmax),
            cq: self.cq.map(m),
            number: m(self.number),
        }
    }

    fn plus(self, o: Self) -> Self {
        Self {
            px: self.px + o.px,
            em: self.em + o.em,
            rem: self.rem + o.rem,
            pct: self.pct + o.pct,
            vw: self.vw + o.vw,
            vh: self.vh + o.vh,
            vmin: self.vmin + o.vmin,
            vmax: self.vmax + o.vmax,
            cq: std::array::from_fn(|i| self.cq[i] + o.cq[i]),
            number: self.number + o.number,
        }
    }

    fn is_number(&self) -> bool {
        self.px == 0.0
            && self.em == 0.0
            && self.rem == 0.0
            && self.pct == 0.0
            && self.vw == 0.0
            && self.vh == 0.0
            && self.vmin == 0.0
            && self.vmax == 0.0
            && self.cq.iter().all(|v| *v == 0.0)
    }

    /// True when a container query unit appears in these terms.
    pub fn has_container_units(&self) -> bool {
        self.cq.iter().any(|v| *v != 0.0)
    }

    /// Terms for a single dimension (`10px`, `5cqi`, …); `None` for `fr`.
    pub fn from_dimension(v: f32, unit: DimensionUnit) -> Option<Self> {
        let mut t = Self::default();
        match unit {
            DimensionUnit::Px => t.px = v,
            DimensionUnit::Pt => t.px = v * 4.0 / 3.0,
            DimensionUnit::Em => t.em = v,
            DimensionUnit::Rem => t.rem = v,
            DimensionUnit::Percent => t.pct = v,
            DimensionUnit::Vw => t.vw = v,
            DimensionUnit::Vh => t.vh = v,
            DimensionUnit::Vmin => t.vmin = v,
            DimensionUnit::Vmax => t.vmax = v,
            DimensionUnit::Cqw => t.cq[0] = v,
            DimensionUnit::Cqh => t.cq[1] = v,
            DimensionUnit::Cqi => t.cq[2] = v,
            DimensionUnit::Cqb => t.cq[3] = v,
            DimensionUnit::Cqmin => t.cq[4] = v,
            DimensionUnit::Cqmax => t.cq[5] = v,
            // Inside a math function `lh` is taken as the usual 1.2em.
            DimensionUnit::Lh => t.em = v * 1.2,
            // Font lengths inside a math function take their em estimate.
            DimensionUnit::Ch | DimensionUnit::Ex => t.em = v * 0.5,
            DimensionUnit::Cap => t.em = v * 0.7,
            DimensionUnit::Ic => t.em = v,
            DimensionUnit::Fr => return None,
        }
        Some(t)
    }
}

/// `cqw cqh cqi cqb cqmin cqmax` against a container `[width, height, inline, block]`.
fn eval_container_terms(cq: &[f32; 6], c: &[f32; 4]) -> f32 {
    if cq.iter().all(|v| *v == 0.0) {
        return 0.0;
    }
    let basis = [c[0], c[1], c[2], c[3], c[2].min(c[3]), c[2].max(c[3])];
    cq.iter().zip(basis).map(|(v, b)| v / 100.0 * b).sum()
}

/// A parsed math expression.
#[derive(Debug, Clone, PartialEq)]
pub enum CalcNode {
    Leaf(CalcTerms),
    Sum(Vec<CalcNode>),
    /// Product with a plain number (the only multiplication CSS types allow).
    Scale(Box<CalcNode>, f32),
    Min(Vec<CalcNode>),
    Max(Vec<CalcNode>),
    Clamp(Box<CalcNode>, Box<CalcNode>, Box<CalcNode>),
}

/// Unit context for evaluating a [`CalcNode`] to pixels.
#[derive(Debug, Clone, Copy)]
pub struct CalcContext {
    pub font_size: f32,
    pub root_font_size: f32,
    pub viewport_w: f32,
    pub viewport_h: f32,
    /// What `100%` means for this property, when known.
    pub percent_basis: f32,
    /// Content-box size of the query containers the `cq*` units refer to:
    /// `[width, height, inline size, block size]`. With no container, the viewport.
    pub container: [f32; 4],
}

impl CalcContext {
    /// A context whose container units fall back to the viewport (no query container).
    pub fn new(font_size: f32, root_font_size: f32, viewport_w: f32, viewport_h: f32, percent_basis: f32) -> Self {
        Self {
            font_size,
            root_font_size,
            viewport_w,
            viewport_h,
            percent_basis,
            container: [viewport_w, viewport_h, viewport_w, viewport_h],
        }
    }
}

impl CalcNode {
    /// Evaluates the expression fully to a number of pixels (or a plain number).
    pub fn eval(&self, cx: &CalcContext) -> f32 {
        match self {
            CalcNode::Leaf(t) => {
                t.px + t.em * cx.font_size
                    + t.rem * cx.root_font_size
                    + t.pct / 100.0 * cx.percent_basis
                    + t.vw / 100.0 * cx.viewport_w
                    + t.vh / 100.0 * cx.viewport_h
                    + t.vmin / 100.0 * cx.viewport_w.min(cx.viewport_h)
                    + t.vmax / 100.0 * cx.viewport_w.max(cx.viewport_h)
                    + eval_container_terms(&t.cq, &cx.container)
                    + t.number
            }
            CalcNode::Sum(parts) => parts.iter().map(|p| p.eval(cx)).sum(),
            CalcNode::Scale(n, k) => n.eval(cx) * k,
            CalcNode::Min(args) => args.iter().map(|a| a.eval(cx)).fold(f32::INFINITY, f32::min),
            CalcNode::Max(args) => args.iter().map(|a| a.eval(cx)).fold(f32::NEG_INFINITY, f32::max),
            CalcNode::Clamp(lo, val, hi) => {
                let lo = lo.eval(cx);
                val.eval(cx).min(hi.eval(cx)).max(lo)
            }
        }
    }

    /// True when the value depends on a percentage basis.
    pub fn has_percent(&self) -> bool {
        match self {
            CalcNode::Leaf(t) => t.pct != 0.0,
            CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => v.iter().any(Self::has_percent),
            CalcNode::Scale(n, _) => n.has_percent(),
            CalcNode::Clamp(a, b, c) => a.has_percent() || b.has_percent() || c.has_percent(),
        }
    }

    /// True when nothing depends on font size, viewport or a percentage basis.
    pub fn is_absolute(&self) -> bool {
        match self {
            CalcNode::Leaf(t) => {
                t.em == 0.0
                    && t.rem == 0.0
                    && t.pct == 0.0
                    && t.vw == 0.0
                    && t.vh == 0.0
                    && t.vmin == 0.0
                    && t.vmax == 0.0
                    && !t.has_container_units()
            }
            CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => v.iter().all(Self::is_absolute),
            CalcNode::Scale(n, _) => n.is_absolute(),
            CalcNode::Clamp(a, b, c) => a.is_absolute() && b.is_absolute() && c.is_absolute(),
        }
    }

    /// True when a container query unit (`cqw` … `cqmax`) appears anywhere.
    pub fn has_container_units(&self) -> bool {
        match self {
            CalcNode::Leaf(t) => t.has_container_units(),
            CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => v.iter().any(Self::has_container_units),
            CalcNode::Scale(n, _) => n.has_container_units(),
            CalcNode::Clamp(a, b, c) => a.has_container_units() || b.has_container_units() || c.has_container_units(),
        }
    }

    /// True when every leaf is a plain number (unitless math, e.g. `calc(1 / 3)`).
    pub fn is_number(&self) -> bool {
        match self {
            CalcNode::Leaf(t) => t.is_number(),
            CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => v.iter().all(Self::is_number),
            CalcNode::Scale(n, _) => n.is_number(),
            CalcNode::Clamp(a, b, c) => a.is_number() && b.is_number() && c.is_number(),
        }
    }

    /// Folds sums and scalings of leaves into single leaves.
    fn simplify(self) -> CalcNode {
        match self {
            CalcNode::Sum(parts) => {
                let mut acc = CalcTerms::default();
                let mut rest = Vec::new();
                for p in parts.into_iter().map(CalcNode::simplify) {
                    match p {
                        CalcNode::Leaf(t) => acc = acc.plus(t),
                        CalcNode::Sum(inner) => rest.extend(inner),
                        other => rest.push(other),
                    }
                }
                if rest.is_empty() {
                    CalcNode::Leaf(acc)
                } else {
                    if acc != CalcTerms::default() {
                        rest.insert(0, CalcNode::Leaf(acc));
                    }
                    if rest.len() == 1
                        && let Some(only) = rest.pop()
                    {
                        only
                    } else {
                        CalcNode::Sum(rest)
                    }
                }
            }
            CalcNode::Scale(n, k) => match n.simplify() {
                CalcNode::Leaf(t) => CalcNode::Leaf(t.scaled(k)),
                other => CalcNode::Scale(Box::new(other), k),
            },
            CalcNode::Min(v) => CalcNode::Min(v.into_iter().map(CalcNode::simplify).collect()),
            CalcNode::Max(v) => CalcNode::Max(v.into_iter().map(CalcNode::simplify).collect()),
            CalcNode::Clamp(a, b, c) => CalcNode::Clamp(
                Box::new(a.simplify()),
                Box::new(b.simplify()),
                Box::new(c.simplify()),
            ),
            leaf => leaf,
        }
    }

    /// Writes the expression back as CSS text (used when `var()` substitution re-parses).
    pub fn to_css(&self) -> String {
        match self {
            CalcNode::Leaf(t) => {
                let mut parts = Vec::new();
                for (v, unit) in [
                    (t.px, "px"),
                    (t.em, "em"),
                    (t.rem, "rem"),
                    (t.pct, "%"),
                    (t.vw, "vw"),
                    (t.vh, "vh"),
                    (t.vmin, "vmin"),
                    (t.vmax, "vmax"),
                    (t.number, ""),
                ] {
                    if v != 0.0 {
                        parts.push(format!("{v}{unit}"));
                    }
                }
                for (v, unit) in t.cq.iter().zip(CQ_UNITS) {
                    if *v != 0.0 {
                        parts.push(format!("{v}{unit}"));
                    }
                }
                if parts.is_empty() {
                    "0px".into()
                } else {
                    format!("calc({})", parts.join(" + ").replace("+ -", "- "))
                }
            }
            CalcNode::Sum(v) => format!(
                "calc({})",
                v.iter().map(CalcNode::to_css).collect::<Vec<_>>().join(" + ")
            ),
            CalcNode::Scale(n, k) => format!("calc({} * {k})", n.to_css()),
            CalcNode::Min(v) => format!("min({})", v.iter().map(CalcNode::to_css).collect::<Vec<_>>().join(", ")),
            CalcNode::Max(v) => format!("max({})", v.iter().map(CalcNode::to_css).collect::<Vec<_>>().join(", ")),
            CalcNode::Clamp(a, b, c) => format!("clamp({}, {}, {})", a.to_css(), b.to_css(), c.to_css()),
        }
    }
}

/// Parses the arguments of a math function (`name` is `calc`, `min`, `max` or `clamp`;
/// `tokens` are the tokens between its parentheses).
pub fn parse_math_function(name: &str, tokens: &[Token]) -> Option<CalcNode> {
    let mut p = Parser { tokens, pos: 0 };
    let node = p.function_body(name)?;
    if p.pos != tokens.len() {
        return None;
    }
    Some(node.simplify())
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn function_body(&mut self, name: &str) -> Option<CalcNode> {
        match name {
            "calc" => self.sum(),
            "min" | "max" => {
                let mut args = vec![self.sum()?];
                while matches!(self.peek(), Some(Token::Comma)) {
                    self.pos += 1;
                    args.push(self.sum()?);
                }
                Some(if name == "min" { CalcNode::Min(args) } else { CalcNode::Max(args) })
            }
            "clamp" => {
                let lo = self.sum()?;
                self.expect_comma()?;
                let val = self.sum()?;
                self.expect_comma()?;
                let hi = self.sum()?;
                Some(CalcNode::Clamp(Box::new(lo), Box::new(val), Box::new(hi)))
            }
            _ => None,
        }
    }

    fn expect_comma(&mut self) -> Option<()> {
        matches!(self.peek(), Some(Token::Comma)).then(|| self.pos += 1)
    }

    /// sum := product (('+' | '-') product)*
    fn sum(&mut self) -> Option<CalcNode> {
        let mut parts = vec![self.product()?];
        loop {
            match self.peek() {
                Some(Token::Plus) => {
                    self.pos += 1;
                    parts.push(self.product()?);
                }
                Some(Token::Ident(s)) if s == "-" => {
                    self.pos += 1;
                    parts.push(CalcNode::Scale(Box::new(self.product()?), -1.0));
                }
                // `100% -20px`: the tokenizer folds the sign into the number. Browsers
                // reject this; accepting it as a subtraction is the forgiving reading.
                Some(Token::Dimension(v, _) | Token::Number(v)) if *v < 0.0 => {
                    parts.push(self.product()?);
                }
                _ => break,
            }
        }
        Some(if parts.len() == 1 { parts.pop()? } else { CalcNode::Sum(parts) })
    }

    /// product := value (('*' | '/') value)*
    fn product(&mut self) -> Option<CalcNode> {
        let mut node = self.value()?;
        loop {
            match self.peek() {
                Some(Token::Star) => {
                    self.pos += 1;
                    let rhs = self.value()?.simplify();
                    node = multiply(node.simplify(), rhs)?;
                }
                Some(Token::Slash) => {
                    self.pos += 1;
                    let rhs = self.value()?.simplify();
                    // Division is only defined by a plain number.
                    let CalcNode::Leaf(t) = rhs else { return None };
                    if !t.is_number() || t.number == 0.0 {
                        return None;
                    }
                    node = CalcNode::Scale(Box::new(node), 1.0 / t.number);
                }
                _ => break,
            }
        }
        Some(node)
    }

    fn value(&mut self) -> Option<CalcNode> {
        let tok = self.peek()?.clone();
        self.pos += 1;
        match tok {
            Token::Number(n) => Some(CalcNode::Leaf(CalcTerms { number: n, ..Default::default() })),
            Token::Dimension(v, unit) => CalcTerms::from_dimension(v, unit).map(CalcNode::Leaf),
            Token::OpenParen => {
                let inner = self.sum()?;
                self.close()?;
                Some(inner)
            }
            Token::Function(name) => {
                let name = name.to_ascii_lowercase();
                let inner = self.function_body(&name)?;
                self.close()?;
                Some(inner)
            }
            Token::Ident(s) if s.eq_ignore_ascii_case("pi") => {
                Some(CalcNode::Leaf(CalcTerms { number: std::f32::consts::PI, ..Default::default() }))
            }
            // CSS Values 4 numeric constants; layout clamps the infinities later.
            Token::Ident(s) if s.eq_ignore_ascii_case("infinity") => {
                Some(CalcNode::Leaf(CalcTerms { number: f32::INFINITY, ..Default::default() }))
            }
            Token::Ident(s) if s.eq_ignore_ascii_case("-infinity") => {
                Some(CalcNode::Leaf(CalcTerms { number: f32::NEG_INFINITY, ..Default::default() }))
            }
            Token::Ident(s) if s.eq_ignore_ascii_case("nan") => {
                Some(CalcNode::Leaf(CalcTerms { number: 0.0, ..Default::default() }))
            }
            Token::Ident(s) if s.eq_ignore_ascii_case("e") => {
                Some(CalcNode::Leaf(CalcTerms { number: std::f32::consts::E, ..Default::default() }))
            }
            _ => None,
        }
    }

    fn close(&mut self) -> Option<()> {
        matches!(self.peek(), Some(Token::CloseParen)).then(|| self.pos += 1)
    }
}

/// `a * b` where at least one side must be a plain number.
fn multiply(a: CalcNode, b: CalcNode) -> Option<CalcNode> {
    let as_number = |n: &CalcNode| match n {
        CalcNode::Leaf(t) if t.is_number() => Some(t.number),
        _ => None,
    };
    if let Some(k) = as_number(&b) {
        Some(CalcNode::Scale(Box::new(a), k))
    } else {
        as_number(&a).map(|k| CalcNode::Scale(Box::new(b), k))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenizer::CssTokenizer as Tokenizer;

    fn parse(src: &str) -> CalcNode {
        let open = src.find('(').unwrap();
        let name = &src[..open];
        let mut toks = Tokenizer::new(&src[open + 1..src.len() - 1]).tokenize_all();
        toks.pop(); // Eof
        parse_math_function(name, &toks).unwrap_or_else(|| panic!("parse {src}"))
    }

    fn cx(pct_basis: f32) -> CalcContext {
        CalcContext::new(20.0, 16.0, 400.0, 800.0, pct_basis)
    }

    #[test]
    fn subtraction_keeps_percentages_symbolic() {
        let n = parse("calc(100% - 20px)");
        assert!(n.has_percent());
        assert_eq!(n.eval(&cx(300.0)), 280.0);
        assert_eq!(n.eval(&cx(500.0)), 480.0);
    }

    #[test]
    fn precedence_and_parentheses() {
        assert_eq!(parse("calc(10px + 2 * 5px)").eval(&cx(0.0)), 20.0);
        assert_eq!(parse("calc((10px + 2px) * 2)").eval(&cx(0.0)), 24.0);
        assert_eq!(parse("calc(100px / 4)").eval(&cx(0.0)), 25.0);
    }

    #[test]
    fn font_and_viewport_units() {
        assert_eq!(parse("calc(1em + 1rem + 10vw)").eval(&cx(0.0)), 20.0 + 16.0 + 40.0);
    }

    #[test]
    fn min_max_clamp_nest() {
        assert_eq!(parse("min(100%, 1200px)").eval(&cx(400.0)), 400.0);
        assert_eq!(parse("min(100%, 1200px)").eval(&cx(2000.0)), 1200.0);
        assert_eq!(parse("max(10px, min(5%, 30px))").eval(&cx(400.0)), 20.0);
        assert_eq!(parse("clamp(1rem, 2.5vw, 2rem)").eval(&cx(0.0)), 16.0);
        assert_eq!(parse("calc(min(100%, 600px) - 2 * 16px)").eval(&cx(400.0)), 368.0);
    }

    #[test]
    fn invalid_products_are_rejected() {
        let mut toks = Tokenizer::new("10px * 10px").tokenize_all();
        toks.pop();
        assert!(parse_math_function("calc", &toks).is_none());
    }
}
