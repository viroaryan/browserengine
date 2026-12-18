//! Parser for the CSS `<transform-list>` strings that the Geometry Interfaces
//! accept (`new DOMMatrix("rotate(45deg) translate(10px, 5px)")`,
//! `DOMMatrix.setMatrixValue`, `WebKitCSSMatrix`).
//!
//! The spec ("parse a string into an abstract matrix") parses the string with
//! the CSS `transform` grammar and throws `SyntaxError` when it does not match,
//! when a length is not an absolute length, or when a CSS-wide keyword is
//! used.  This module is a small CSS tokenizer plus a recursive-descent parser
//! that follows that grammar closely:
//!
//! * comments (`/* … */`) and whitespace between tokens,
//! * case-insensitive function names and units,
//! * comma separated arguments, no comma between functions,
//! * `calc()` (and `min()`, `max()`, `clamp()`) over numbers, lengths and
//!   angles, with `+ - * /` and nested parentheses,
//! * absolute length units only (`px cm mm q in pt pc`); relative units,
//!   percentages for lengths and unknown functions are syntax errors,
//! * unitless zero where CSS allows it (lengths, and angles in the legacy
//!   transform functions).
//!
//! The result is the post-multiplied 4x4 matrix together with the spec's
//! "2dflag": false as soon as one 3D transform function appears, whatever its
//! arguments are (`translateZ(0)` is still 3D).

use std::f64::consts::PI;

use crate::streams_bitmap::DomMatrixReadOnly;

/// Why a transform list was rejected.  The Geometry bindings map every
/// variant to a `SyntaxError` `DOMException`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransformSyntaxError(pub String);

impl std::fmt::Display for TransformSyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SyntaxError: {}", self.0)
    }
}

impl std::error::Error for TransformSyntaxError {}

type PResult<T> = Result<T, TransformSyntaxError>;

fn err<T>(msg: impl Into<String>) -> PResult<T> {
    Err(TransformSyntaxError(msg.into()))
}

/// A parsed transform list: column-major matrix and the spec's 2D flag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParsedTransform {
    pub m: [f64; 16],
    pub is_2d: bool,
}

impl ParsedTransform {
    /// The 2D identity (`none`, and the empty string).
    pub fn identity() -> Self {
        ParsedTransform { m: IDENTITY, is_2d: true }
    }

    /// The matrix as a Geometry `DOMMatrixReadOnly`.
    pub fn to_matrix(&self) -> DomMatrixReadOnly {
        DomMatrixReadOnly::from_parts(self.m, self.is_2d)
    }
}

const IDENTITY: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

// ---------------------------------------------------------------------------
// Tokenizer

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    /// An identifier (`none`, `inherit`).
    Ident(String),
    /// A function token: the lowercased name, the `(` is consumed.
    Func(String),
    /// A number, percentage or dimension; `unit` is lowercased, `%` for
    /// percentages and empty for plain numbers.
    Num { value: f64, unit: String },
    Comma,
    Open,
    Close,
    /// Any other single code point (`+`, `*`, `/`, `;`, NUL …).
    Delim(char),
    Ws,
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-'
}

struct Lexer<'a> {
    chars: Vec<char>,
    pos: usize,
    _src: &'a str,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Lexer { chars: src.chars().collect(), pos: 0, _src: src }
    }

    fn peek(&self, off: usize) -> Option<char> {
        self.chars.get(self.pos + off).copied()
    }

    /// Whether the next code points start a number (CSS Syntax §4.3.10).
    fn starts_number(&self) -> bool {
        match self.peek(0) {
            Some('+') | Some('-') => match self.peek(1) {
                Some(d) if d.is_ascii_digit() => true,
                Some('.') => self.peek(2).is_some_and(|d| d.is_ascii_digit()),
                _ => false,
            },
            Some('.') => self.peek(1).is_some_and(|d| d.is_ascii_digit()),
            Some(d) => d.is_ascii_digit(),
            None => false,
        }
    }

    /// Whether the next code points start an identifier.
    fn starts_ident(&self, off: usize) -> bool {
        match self.peek(off) {
            Some('-') => match self.peek(off + 1) {
                Some(c) if is_name_start(c) || c == '-' => true,
                _ => false,
            },
            Some(c) => is_name_start(c),
            None => false,
        }
    }

    fn consume_name(&mut self) -> String {
        let mut s = String::new();
        while let Some(c) = self.peek(0) {
            if is_name_char(c) {
                s.push(c);
                self.pos += 1;
            } else {
                break;
            }
        }
        s
    }

    fn consume_number(&mut self) -> PResult<f64> {
        let start = self.pos;
        if matches!(self.peek(0), Some('+') | Some('-')) {
            self.pos += 1;
        }
        while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.peek(0) == Some('.') && self.peek(1).is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
            while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(0), Some('e') | Some('E')) {
            let digit_at = if matches!(self.peek(1), Some('+') | Some('-')) { 2 } else { 1 };
            if self.peek(digit_at).is_some_and(|c| c.is_ascii_digit()) {
                self.pos += digit_at;
                while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        text.parse::<f64>().or_else(|_| err(format!("invalid number '{text}'")))
    }

    fn tokens(mut self) -> PResult<Vec<Tok>> {
        let mut out = Vec::new();
        while let Some(c) = self.peek(0) {
            if c == '/' && self.peek(1) == Some('*') {
                self.pos += 2;
                loop {
                    match self.peek(0) {
                        None => break,
                        Some('*') if self.peek(1) == Some('/') => {
                            self.pos += 2;
                            break;
                        }
                        Some(_) => self.pos += 1,
                    }
                }
                continue;
            }
            if c.is_ascii_whitespace() {
                while self.peek(0).is_some_and(|c| c.is_ascii_whitespace()) {
                    self.pos += 1;
                }
                if out.last() != Some(&Tok::Ws) {
                    out.push(Tok::Ws);
                }
                continue;
            }
            if self.starts_number() {
                let value = self.consume_number()?;
                let unit = if self.peek(0) == Some('%') {
                    self.pos += 1;
                    "%".to_string()
                } else if self.starts_ident(0) {
                    self.consume_name().to_ascii_lowercase()
                } else {
                    String::new()
                };
                out.push(Tok::Num { value, unit });
                continue;
            }
            if self.starts_ident(0) {
                let name = self.consume_name();
                if self.peek(0) == Some('(') {
                    self.pos += 1;
                    out.push(Tok::Func(name.to_ascii_lowercase()));
                } else {
                    out.push(Tok::Ident(name));
                }
                continue;
            }
            self.pos += 1;
            out.push(match c {
                ',' => Tok::Comma,
                '(' => Tok::Open,
                ')' => Tok::Close,
                other => Tok::Delim(other),
            });
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Typed values and calc()

/// The type of a resolved value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Number,
    /// An absolute length, in CSS pixels.
    Length,
    /// An angle, in degrees.
    Angle,
    Percent,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Typed {
    value: f64,
    kind: Kind,
}

fn dimension(value: f64, unit: &str) -> PResult<Typed> {
    let (factor, kind) = match unit {
        "" => (1.0, Kind::Number),
        "%" => (1.0, Kind::Percent),
        "px" => (1.0, Kind::Length),
        "cm" => (96.0 / 2.54, Kind::Length),
        "mm" => (96.0 / 25.4, Kind::Length),
        "q" => (96.0 / 101.6, Kind::Length),
        "in" => (96.0, Kind::Length),
        "pt" => (96.0 / 72.0, Kind::Length),
        "pc" => (16.0, Kind::Length),
        "deg" => (1.0, Kind::Angle),
        "grad" => (0.9, Kind::Angle),
        "rad" => (180.0 / PI, Kind::Angle),
        "turn" => (360.0, Kind::Angle),
        other => return err(format!("unit '{other}' is not an absolute unit")),
    };
    Ok(Typed { value: value * factor, kind })
}

/// A cursor over the tokens of one argument list.
struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn skip_ws(&mut self) -> bool {
        let mut any = false;
        while self.peek() == Some(&Tok::Ws) {
            self.pos += 1;
            any = true;
        }
        any
    }

    fn expect_close(&mut self) -> PResult<()> {
        self.skip_ws();
        match self.next() {
            Some(Tok::Close) => Ok(()),
            other => err(format!("expected ')' but found {other:?}")),
        }
    }

    /// One component value of a transform function argument: a plain
    /// number/dimension token, or a math function.
    fn component(&mut self) -> PResult<Typed> {
        self.skip_ws();
        match self.next() {
            Some(Tok::Num { value, unit }) => dimension(value, &unit),
            Some(Tok::Func(name)) => self.math_function(&name),
            other => err(format!("expected a value but found {other:?}")),
        }
    }

    fn math_function(&mut self, name: &str) -> PResult<Typed> {
        match name {
            "calc" => {
                let v = self.sum()?;
                self.expect_close()?;
                Ok(v)
            }
            "min" | "max" => {
                let mut acc = self.sum()?;
                loop {
                    self.skip_ws();
                    match self.next() {
                        Some(Tok::Comma) => {
                            let v = self.sum()?;
                            if v.kind != acc.kind {
                                return err(format!("{name}() mixes incompatible types"));
                            }
                            acc.value = if name == "min" {
                                js_min(acc.value, v.value)
                            } else {
                                js_max(acc.value, v.value)
                            };
                        }
                        Some(Tok::Close) => return Ok(acc),
                        other => return err(format!("unexpected {other:?} in {name}()")),
                    }
                }
            }
            "clamp" => {
                let lo = self.sum()?;
                self.expect_comma()?;
                let val = self.sum()?;
                self.expect_comma()?;
                let hi = self.sum()?;
                self.expect_close()?;
                if lo.kind != val.kind || hi.kind != val.kind {
                    return err("clamp() mixes incompatible types");
                }
                Ok(Typed { value: js_max(lo.value, js_min(val.value, hi.value)), kind: val.kind })
            }
            other => err(format!("function '{other}()' is not allowed here")),
        }
    }

    fn expect_comma(&mut self) -> PResult<()> {
        self.skip_ws();
        match self.next() {
            Some(Tok::Comma) => Ok(()),
            other => err(format!("expected ',' but found {other:?}")),
        }
    }

    /// `<calc-sum>`: products joined by `+`/`-`, which need whitespace on
    /// both sides.
    fn sum(&mut self) -> PResult<Typed> {
        let mut acc = self.product()?;
        loop {
            let save = self.pos;
            let ws_before = self.skip_ws();
            let op = match self.peek() {
                Some(Tok::Delim(c @ ('+' | '-'))) => *c,
                _ => {
                    self.pos = save;
                    return Ok(acc);
                }
            };
            self.pos += 1;
            let ws_after = self.skip_ws();
            if !ws_before || !ws_after {
                return err("'+' and '-' in calc() need whitespace around them");
            }
            let rhs = self.product()?;
            if rhs.kind != acc.kind {
                return err("calc() adds incompatible types");
            }
            acc.value = if op == '+' { acc.value + rhs.value } else { acc.value - rhs.value };
        }
    }

    /// `<calc-product>`: values joined by `*` and `/`.
    fn product(&mut self) -> PResult<Typed> {
        let mut acc = self.calc_value()?;
        loop {
            let save = self.pos;
            self.skip_ws();
            let op = match self.peek() {
                Some(Tok::Delim(c @ ('*' | '/'))) => *c,
                _ => {
                    self.pos = save;
                    return Ok(acc);
                }
            };
            self.pos += 1;
            let rhs = self.calc_value()?;
            if op == '*' {
                acc = match (acc.kind, rhs.kind) {
                    (Kind::Number, k) => Typed { value: acc.value * rhs.value, kind: k },
                    (k, Kind::Number) => Typed { value: acc.value * rhs.value, kind: k },
                    _ => return err("calc() multiplies two dimensions"),
                };
            } else {
                if rhs.kind != Kind::Number {
                    return err("calc() divides by a dimension");
                }
                acc.value /= rhs.value;
            }
        }
    }

    fn calc_value(&mut self) -> PResult<Typed> {
        self.skip_ws();
        match self.peek() {
            Some(Tok::Open) => {
                self.pos += 1;
                let v = self.sum()?;
                self.expect_close()?;
                Ok(v)
            }
            _ => self.component(),
        }
    }
}

fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}

// ---------------------------------------------------------------------------
// Transform functions

/// One transform function's matrix and whether it is a 3D function.
struct Step {
    m: [f64; 16],
    three_d: bool,
}

fn translation(tx: f64, ty: f64, tz: f64) -> [f64; 16] {
    let mut m = IDENTITY;
    m[12] = tx;
    m[13] = ty;
    m[14] = tz;
    m
}

fn scaling(sx: f64, sy: f64, sz: f64) -> [f64; 16] {
    let mut m = IDENTITY;
    m[0] = sx;
    m[5] = sy;
    m[10] = sz;
    m
}

/// The CSS `rotate()` matrix: `matrix(cos a, sin a, -sin a, cos a, 0, 0)`.
fn rotation_2d(deg: f64) -> [f64; 16] {
    let rad = deg * PI / 180.0;
    let (s, c) = rad.sin_cos();
    let mut m = IDENTITY;
    m[0] = c;
    m[1] = s;
    m[4] = -s;
    m[5] = c;
    m
}

/// The `rotate3d(x, y, z, a)` matrix of CSS Transforms 2 §"Mathematical
/// Description of Transform Functions", written exactly as the spec (and the
/// Geometry tests) do: half-angle `sc`/`sq` terms, axis normalized only when
/// its length is not zero.
pub fn rotation_3d(x: f64, y: f64, z: f64, deg: f64) -> [f64; 16] {
    let (mut nx, mut ny, mut nz) = (x, y, z);
    let len = (x * x + y * y + z * z).sqrt();
    if len != 0.0 {
        nx = x / len;
        ny = y / len;
        nz = z / len;
    }
    let half = (deg / 2.0) * PI / 180.0;
    let sc = half.sin() * half.cos();
    let sq = half.sin() * half.sin();
    [
        1.0 - 2.0 * (ny * ny + nz * nz) * sq,
        2.0 * (nx * ny * sq + nz * sc),
        2.0 * (nx * nz * sq - ny * sc),
        0.0,
        2.0 * (nx * ny * sq - nz * sc),
        1.0 - 2.0 * (nx * nx + nz * nz) * sq,
        2.0 * (ny * nz * sq + nx * sc),
        0.0,
        2.0 * (nx * nz * sq + ny * sc),
        2.0 * (ny * nz * sq - nx * sc),
        1.0 - 2.0 * (nx * nx + ny * ny) * sq,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
    ]
}

fn skewing(ax_deg: f64, ay_deg: f64) -> [f64; 16] {
    let mut m = IDENTITY;
    m[4] = (ax_deg * PI / 180.0).tan();
    m[1] = (ay_deg * PI / 180.0).tan();
    m
}

/// Column-major `a × b`.
pub fn multiply(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    let mut out = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            out[col * 4 + row] = a[row] * b[col * 4]
                + a[4 + row] * b[col * 4 + 1]
                + a[8 + row] * b[col * 4 + 2]
                + a[12 + row] * b[col * 4 + 3];
        }
    }
    out
}

fn want(args: &[Typed], name: &str, min: usize, max: usize) -> PResult<()> {
    if args.len() < min || args.len() > max {
        return err(format!("{name}() takes {min}..={max} arguments, got {}", args.len()));
    }
    Ok(())
}

fn number(v: Typed, fname: &str) -> PResult<f64> {
    match v.kind {
        Kind::Number => Ok(v.value),
        _ => err(format!("{fname}() expects a number")),
    }
}

fn number_or_percent(v: Typed, fname: &str) -> PResult<f64> {
    match v.kind {
        Kind::Number => Ok(v.value),
        Kind::Percent => Ok(v.value / 100.0),
        _ => err(format!("{fname}() expects a number or percentage")),
    }
}

/// A length: an absolute length, or a unitless zero.
fn length(v: Typed, fname: &str) -> PResult<f64> {
    match v.kind {
        Kind::Length => Ok(v.value),
        Kind::Number if v.value == 0.0 => Ok(0.0),
        Kind::Percent => err(format!("{fname}() percentages need a reference box")),
        _ => err(format!("{fname}() expects a length")),
    }
}

/// An angle, or a unitless zero (allowed in transform functions).
fn angle(v: Typed, fname: &str) -> PResult<f64> {
    match v.kind {
        Kind::Angle => Ok(v.value),
        Kind::Number if v.value == 0.0 => Ok(0.0),
        _ => err(format!("{fname}() expects an angle")),
    }
}

fn step(name: &str, args: &[Typed], none_arg: bool) -> PResult<Step> {
    let two = |m| Ok(Step { m, three_d: false });
    let three = |m| Ok(Step { m, three_d: true });
    if none_arg {
        return if name == "perspective" { three(IDENTITY) } else { err(format!("'none' is not valid in {name}()")) };
    }
    match name {
        "matrix" => {
            want(args, name, 6, 6)?;
            let v: Vec<f64> = args.iter().map(|a| number(*a, name)).collect::<PResult<_>>()?;
            let mut m = IDENTITY;
            m[0] = v[0];
            m[1] = v[1];
            m[4] = v[2];
            m[5] = v[3];
            m[12] = v[4];
            m[13] = v[5];
            two(m)
        }
        "matrix3d" => {
            want(args, name, 16, 16)?;
            let mut m = [0.0; 16];
            for (slot, a) in m.iter_mut().zip(args) {
                *slot = number(*a, name)?;
            }
            three(m)
        }
        "translate" => {
            want(args, name, 1, 2)?;
            let tx = length(args[0], name)?;
            let ty = match args.get(1) {
                Some(a) => length(*a, name)?,
                None => 0.0,
            };
            two(translation(tx, ty, 0.0))
        }
        "translatex" => {
            want(args, name, 1, 1)?;
            two(translation(length(args[0], name)?, 0.0, 0.0))
        }
        "translatey" => {
            want(args, name, 1, 1)?;
            two(translation(0.0, length(args[0], name)?, 0.0))
        }
        "translatez" => {
            want(args, name, 1, 1)?;
            three(translation(0.0, 0.0, length(args[0], name)?))
        }
        "translate3d" => {
            want(args, name, 3, 3)?;
            three(translation(length(args[0], name)?, length(args[1], name)?, length(args[2], name)?))
        }
        "scale" => {
            want(args, name, 1, 2)?;
            let sx = number_or_percent(args[0], name)?;
            let sy = match args.get(1) {
                Some(a) => number_or_percent(*a, name)?,
                None => sx,
            };
            two(scaling(sx, sy, 1.0))
        }
        "scalex" => {
            want(args, name, 1, 1)?;
            two(scaling(number_or_percent(args[0], name)?, 1.0, 1.0))
        }
        "scaley" => {
            want(args, name, 1, 1)?;
            two(scaling(1.0, number_or_percent(args[0], name)?, 1.0))
        }
        "scalez" => {
            want(args, name, 1, 1)?;
            three(scaling(1.0, 1.0, number_or_percent(args[0], name)?))
        }
        "scale3d" => {
            want(args, name, 3, 3)?;
            three(scaling(
                number_or_percent(args[0], name)?,
                number_or_percent(args[1], name)?,
                number_or_percent(args[2], name)?,
            ))
        }
        "rotate" => {
            want(args, name, 1, 1)?;
            two(rotation_2d(angle(args[0], name)?))
        }
        "rotatez" => {
            want(args, name, 1, 1)?;
            three(rotation_3d(0.0, 0.0, 1.0, angle(args[0], name)?))
        }
        "rotatex" => {
            want(args, name, 1, 1)?;
            three(rotation_3d(1.0, 0.0, 0.0, angle(args[0], name)?))
        }
        "rotatey" => {
            want(args, name, 1, 1)?;
            three(rotation_3d(0.0, 1.0, 0.0, angle(args[0], name)?))
        }
        "rotate3d" => {
            want(args, name, 4, 4)?;
            three(rotation_3d(
                number(args[0], name)?,
                number(args[1], name)?,
                number(args[2], name)?,
                angle(args[3], name)?,
            ))
        }
        "skew" => {
            want(args, name, 1, 2)?;
            let ax = angle(args[0], name)?;
            let ay = match args.get(1) {
                Some(a) => angle(*a, name)?,
                None => 0.0,
            };
            two(skewing(ax, ay))
        }
        "skewx" => {
            want(args, name, 1, 1)?;
            two(skewing(angle(args[0], name)?, 0.0))
        }
        "skewy" => {
            want(args, name, 1, 1)?;
            two(skewing(0.0, angle(args[0], name)?))
        }
        "perspective" => {
            want(args, name, 1, 1)?;
            let d = length(args[0], name)?;
            if d < 0.0 {
                return err("perspective() takes a non-negative length");
            }
            // Depths below 1px are treated as 1px (CSS Transforms 2).
            let d = d.max(1.0);
            let mut m = IDENTITY;
            m[11] = -1.0 / d;
            three(m)
        }
        other => err(format!("unknown transform function '{other}()'")),
    }
}

/// Parses a transform list into its matrix and 2D flag.
///
/// The empty string is the identity (the spec replaces it with
/// `matrix(1, 0, 0, 1, 0, 0)`); a string of only whitespace or comments is a
/// syntax error.
pub fn parse_transform_list(input: &str) -> Result<ParsedTransform, TransformSyntaxError> {
    if input.is_empty() {
        return Ok(ParsedTransform::identity());
    }
    let toks = Lexer::new(input).tokens()?;
    let mut p = Parser { toks, pos: 0 };
    p.skip_ws();
    if p.peek().is_none() {
        return err("empty transform list");
    }
    if let Some(Tok::Ident(id)) = p.peek() {
        if !id.eq_ignore_ascii_case("none") {
            return err(format!("'{id}' is not a transform list"));
        }
        p.pos += 1;
        p.skip_ws();
        return match p.peek() {
            None => Ok(ParsedTransform::identity()),
            Some(t) => err(format!("unexpected {t:?} after 'none'")),
        };
    }
    let mut acc = IDENTITY;
    let mut is_2d = true;
    while p.peek().is_some() {
        let name = match p.next() {
            Some(Tok::Func(name)) => name,
            other => return err(format!("expected a transform function but found {other:?}")),
        };
        // `perspective(none)` is the one keyword argument.
        let save = p.pos;
        p.skip_ws();
        let none_arg = matches!(p.peek(), Some(Tok::Ident(id)) if id.eq_ignore_ascii_case("none"));
        let mut args = Vec::new();
        if none_arg {
            p.pos += 1;
            p.expect_close()?;
        } else {
            p.pos = save;
            loop {
                args.push(p.component()?);
                p.skip_ws();
                match p.next() {
                    Some(Tok::Comma) => continue,
                    Some(Tok::Close) => break,
                    other => return err(format!("unexpected {other:?} in {name}()")),
                }
            }
        }
        let s = step(&name, &args, none_arg)?;
        if s.three_d {
            is_2d = false;
        }
        acc = multiply(&acc, &s.m);
        p.skip_ws();
    }
    Ok(ParsedTransform { m: acc, is_2d })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> ParsedTransform {
        parse_transform_list(s).unwrap_or_else(|e| panic!("{s:?}: {e}"))
    }

    #[test]
    fn none_and_empty_are_the_2d_identity() {
        for s in ["none", " none", "none ", "NONE", "none/**/", "/**/none", ""] {
            assert_eq!(parse(s), ParsedTransform::identity(), "{s:?}");
        }
    }

    #[test]
    fn scale_then_translate_composes_left_to_right() {
        for s in [
            "scale(2) translateX(5px) translateY(5px)",
            "scale(2, 2) translateX(5px) translateY(5px)",
            "scale(2)translateX(5px)translateY(5px)",
            "scale(2) translateX(calc(2 * 2.5px)) translateY(5px)",
        ] {
            let p = parse(s);
            assert!(p.is_2d, "{s}");
            assert_eq!([p.m[0], p.m[5], p.m[12], p.m[13]], [2.0, 2.0, 10.0, 10.0], "{s}");
        }
        let p = parse("scale(2) translateX(5px) translateY(5px) rotate(5deg) rotate(-5deg)");
        assert!((p.m[12] - 10.0).abs() < 1e-9 && (p.m[1]).abs() < 1e-9);
    }

    #[test]
    fn invalid_lists_are_syntax_errors() {
        for s in [
            "translateX    (5px)",
            "scale(2 2) translateX(5) translateY(5)",
            "scale(2, 2), translateX(5)  ,translateY(5)",
            "scale(sign(1em))",
            "translateX(5em)",
            "translateX(5rem)",
            "translateX(5vw)",
            "translateX(5%)",
            "translateX(calc(10px * sign(1em - 10px)))",
            "rotate(5)",
            "rotate(5, 5, 5)",
            "rotate(5deg, 5px, 5px)",
            " ",
            "/**/",
            "\0",
            ";",
            "none;",
            "null",
            "undefined",
            "inherit",
            "initial",
            "unset",
            "scale(2, 2), translateX(5px) translateY(5px)",
            "translate(1px",
            "calc(1px)",
        ] {
            assert!(parse_transform_list(s).is_err(), "{s:?} should be rejected");
        }
    }

    #[test]
    fn three_d_functions_clear_the_2d_flag_even_when_they_do_nothing() {
        for s in ["translateZ(0)", "scaleZ(1)", "rotateX(0deg)", "rotate3d(0, 0, 1, 0deg)", "matrix3d(1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1)", "perspective(none)"] {
            assert!(!parse(s).is_2d, "{s}");
        }
        assert!(parse("translate(0) scale(1) skew(0)").is_2d);
    }

    #[test]
    fn units_and_calc_resolve() {
        assert_eq!(parse("translateX(1in)").m[12], 96.0);
        assert_eq!(parse("translateX(1pc)").m[12], 16.0);
        assert_eq!(parse("translateX(calc(1in - 6pc))").m[12], 0.0);
        assert_eq!(parse("translateX(calc((1px + 2px) * 2))").m[12], 6.0);
        assert_eq!(parse("translateX(min(3px, 10px))").m[12], 3.0);
        assert_eq!(parse("translateX(clamp(1px, 50px, 20px))").m[12], 20.0);
        assert_eq!(parse("scale(50%)").m[0], 0.5);
        assert!((parse("rotate(0.25turn)").m[1] - 1.0).abs() < 1e-15);
        assert!((parse("rotate(100grad)").m[1] - 1.0).abs() < 1e-15);
        assert!(parse_transform_list("translateX(calc(1px+2px))").is_err());
        assert!(parse_transform_list("translateX(calc(1px * 2px))").is_err());
        assert!(parse_transform_list("translateX(calc(1px + 2))").is_err());
    }

    #[test]
    fn matrix_arguments_are_column_major() {
        let p = parse("matrix(1, 2, 3, 4, 5, 6)");
        assert_eq!(&p.m[..], &[1.0, 2.0, 0.0, 0.0, 3.0, 4.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 5.0, 6.0, 0.0, 1.0]);
        let q = parse("matrix3d(1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16)");
        assert_eq!(q.m[14], 15.0);
        assert!(!q.is_2d);
        assert_eq!(parse("MATRIX(1e1, 0, 0, +.5, -1E-1, 0)").m[0], 10.0);
    }

    #[test]
    fn perspective_puts_minus_one_over_d_in_m34() {
        assert_eq!(parse("perspective(100px)").m[11], -0.01);
        assert_eq!(parse("perspective(0)").m[11], -1.0);
        assert!(parse_transform_list("perspective(-1px)").is_err());
    }

    #[test]
    fn rotate3d_matches_the_css_formula() {
        let m = rotation_3d(0.0, 0.0, 3.0, 90.0);
        assert!((m[1] - 1.0).abs() < 1e-15 && (m[4] + 1.0).abs() < 1e-15);
        assert_eq!(rotation_3d(0.0, 0.0, 0.0, 45.0), IDENTITY);
    }
}
