//! CSS Font Loading Level 3 (`FontFace`, `FontFaceSet`) value handling.
//!
//! This module holds everything the script-facing font loading API needs that is about
//! CSS syntax rather than about JavaScript objects:
//!
//! * a small CSS tokenizer (CSS Syntax 3 §4) good enough for descriptor values, the
//!   `font` shorthand and `@font-face` blocks;
//! * parsing and *serialization* of every `FontFaceDescriptors` member, so that
//!   `new FontFace(f, s, {weight: "bold"}).weight` reads back `"bold"` while
//!   `featureSettings: "'liga' 1"` reads back `"\"liga\""` (CSSOM serialization);
//! * the `font` shorthand grammar used by `FontFaceSet.load()` / `check()`, with the
//!   CSS-wide keyword and `var()` rejections the spec requires;
//! * the "find the matching font faces" algorithm (CSS Font Loading 3 §2.6) built on the
//!   font matching distances in [`crate::color_emoji_fonts`];
//! * `@font-face` extraction from style sheet text for CSS-connected faces.
//!
//! Every function here is total: malformed input is rejected with `Err(ParseError)` or skipped,
//! never panics, and all loops are bounded by the input length.

use crate::color_emoji_fonts::{FontStretchRange, FontStyleValue, FontWeightRange, UnicodeRangeSet};

/// CSS-wide keywords, which no descriptor or family name may use unquoted.
const CSS_WIDE_KEYWORDS: [&str; 6] = ["initial", "inherit", "unset", "revert", "revert-layer", "default"];

/// Generic font families (CSS Fonts 4 §2.1.1), which a `FontFace` family must not be.
const GENERIC_FAMILIES: [&str; 13] = [
    "serif",
    "sans-serif",
    "cursive",
    "fantasy",
    "monospace",
    "system-ui",
    "emoji",
    "math",
    "fangsong",
    "ui-serif",
    "ui-sans-serif",
    "ui-monospace",
    "ui-rounded",
];

/// `font-stretch` keywords and their percentages (CSS Fonts 4 §2.4).
const STRETCH_KEYWORDS: [(&str, f32); 9] = [
    ("ultra-condensed", 50.0),
    ("extra-condensed", 62.5),
    ("condensed", 75.0),
    ("semi-condensed", 87.5),
    ("normal", 100.0),
    ("semi-expanded", 112.5),
    ("expanded", 125.0),
    ("extra-expanded", 150.0),
    ("ultra-expanded", 200.0),
];

/// System font keywords the `font` shorthand accepts in place of the long form.
const SYSTEM_FONT_KEYWORDS: [&str; 6] = ["caption", "icon", "menu", "message-box", "small-caption", "status-bar"];

fn is_css_wide(word: &str) -> bool {
    CSS_WIDE_KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(word))
}

fn is_generic_family(word: &str) -> bool {
    GENERIC_FAMILIES.iter().any(|k| k.eq_ignore_ascii_case(word))
}

// ---------------------------------------------------------------------------------------
// Tokenizer
// ---------------------------------------------------------------------------------------

/// One CSS token. Numbers keep their parsed value and whether they were written as an
/// integer, which `<integer>` productions need.
/// Why a descriptor, `src` list, `unicode-range` or font shorthand was rejected: the
/// text does not match the grammar. The CSS Font Loading API turns this into a
/// `SyntaxError` DOMException, so no further detail is carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseError;

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid CSS font value")
    }
}

impl std::error::Error for ParseError {}

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Ident(String),
    Function(String),
    AtKeyword(String),
    Hash(String),
    Str(String),
    BadString,
    Url(String),
    BadUrl,
    Delim(char),
    Number { value: f64, integer: bool },
    Percentage(f64),
    Dimension { value: f64, unit: String },
    Whitespace,
    Colon,
    Semicolon,
    Comma,
    OpenSquare,
    CloseSquare,
    OpenParen,
    CloseParen,
    OpenCurly,
    CloseCurly,
}

/// Tokenizes `input` (CSS Syntax 3 §4.3). Comments are dropped; the result never contains
/// an EOF token.
pub fn tokenize(input: &str) -> Vec<Token> {
    Tokenizer::new(input).run()
}

struct Tokenizer {
    chars: Vec<char>,
    pos: usize,
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-'
}

impl Tokenizer {
    fn new(input: &str) -> Self {
        // CSS Syntax 3 §3.3: CR LF / CR / FF become LF, NUL becomes U+FFFD.
        let mut chars = Vec::with_capacity(input.len());
        let mut it = input.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                '\r' => {
                    if it.peek() == Some(&'\n') {
                        it.next();
                    }
                    chars.push('\n');
                }
                '\x0C' => chars.push('\n'),
                '\0' => chars.push('\u{FFFD}'),
                _ => chars.push(c),
            }
        }
        Self { chars, pos: 0 }
    }

    fn peek(&self, off: usize) -> Option<char> {
        self.chars.get(self.pos + off).copied()
    }

    fn valid_escape_at(&self, off: usize) -> bool {
        self.peek(off) == Some('\\') && !matches!(self.peek(off + 1), Some('\n') | None)
    }

    fn starts_ident_at(&self, off: usize) -> bool {
        match self.peek(off) {
            Some('-') => match self.peek(off + 1) {
                Some(c) if is_name_start(c) || c == '-' => true,
                _ => self.valid_escape_at(off + 1),
            },
            Some('\\') => self.valid_escape_at(off),
            Some(c) => is_name_start(c),
            None => false,
        }
    }

    fn starts_number_at(&self, off: usize) -> bool {
        match self.peek(off) {
            Some('+' | '-') => match self.peek(off + 1) {
                Some(c) if c.is_ascii_digit() => true,
                Some('.') => self.peek(off + 2).is_some_and(|c| c.is_ascii_digit()),
                _ => false,
            },
            Some('.') => self.peek(off + 1).is_some_and(|c| c.is_ascii_digit()),
            Some(c) => c.is_ascii_digit(),
            None => false,
        }
    }

    fn run(mut self) -> Vec<Token> {
        let mut out = Vec::new();
        while self.pos < self.chars.len() {
            if let Some(t) = self.next_token() {
                out.push(t);
            }
        }
        out
    }

    /// Consumes one token; `None` for a comment.
    fn next_token(&mut self) -> Option<Token> {
        let c = self.chars[self.pos];
        if c == '/' && self.peek(1) == Some('*') {
            self.pos += 2;
            while self.pos < self.chars.len() {
                if self.chars[self.pos] == '*' && self.peek(1) == Some('/') {
                    self.pos += 2;
                    return None;
                }
                self.pos += 1;
            }
            return None;
        }
        if matches!(c, ' ' | '\t' | '\n') {
            while matches!(self.peek(0), Some(' ' | '\t' | '\n')) {
                self.pos += 1;
            }
            return Some(Token::Whitespace);
        }
        if c == '"' || c == '\'' {
            self.pos += 1;
            return Some(self.string(c));
        }
        if c == '#' {
            if self.peek(1).is_some_and(is_name_char) || self.valid_escape_at(1) {
                self.pos += 1;
                return Some(Token::Hash(self.name()));
            }
            self.pos += 1;
            return Some(Token::Delim('#'));
        }
        if self.starts_number_at(0) {
            return Some(self.numeric());
        }
        if c == '-' && self.peek(1) == Some('-') && self.peek(2) == Some('>') {
            self.pos += 3;
            return Some(Token::Delim('>'));
        }
        if self.starts_ident_at(0) {
            return Some(self.ident_like());
        }
        if c == '@' {
            if self.starts_ident_at(1) {
                self.pos += 1;
                return Some(Token::AtKeyword(self.name()));
            }
            self.pos += 1;
            return Some(Token::Delim('@'));
        }
        self.pos += 1;
        Some(match c {
            ':' => Token::Colon,
            ';' => Token::Semicolon,
            ',' => Token::Comma,
            '[' => Token::OpenSquare,
            ']' => Token::CloseSquare,
            '(' => Token::OpenParen,
            ')' => Token::CloseParen,
            '{' => Token::OpenCurly,
            '}' => Token::CloseCurly,
            other => Token::Delim(other),
        })
    }

    fn escape(&mut self) -> char {
        // Called with `pos` just past the backslash.
        let Some(c) = self.peek(0) else {
            return '\u{FFFD}';
        };
        if c.is_ascii_hexdigit() {
            let mut value = 0u32;
            let mut n = 0;
            while n < 6 {
                match self.peek(0) {
                    Some(h) if h.is_ascii_hexdigit() => {
                        value = value * 16 + h.to_digit(16).unwrap_or(0);
                        self.pos += 1;
                        n += 1;
                    }
                    _ => break,
                }
            }
            if matches!(self.peek(0), Some(' ' | '\t' | '\n')) {
                self.pos += 1;
            }
            if value == 0 || (0xD800..=0xDFFF).contains(&value) || value > 0x10FFFF {
                return '\u{FFFD}';
            }
            return char::from_u32(value).unwrap_or('\u{FFFD}');
        }
        self.pos += 1;
        c
    }

    fn name(&mut self) -> String {
        let mut s = String::new();
        loop {
            match self.peek(0) {
                Some(c) if is_name_char(c) => {
                    s.push(c);
                    self.pos += 1;
                }
                Some('\\') if self.valid_escape_at(0) => {
                    self.pos += 1;
                    s.push(self.escape());
                }
                _ => return s,
            }
        }
    }

    fn string(&mut self, quote: char) -> Token {
        let mut s = String::new();
        loop {
            match self.peek(0) {
                None => return Token::Str(s),
                Some(c) if c == quote => {
                    self.pos += 1;
                    return Token::Str(s);
                }
                Some('\n') => return Token::BadString,
                Some('\\') => match self.peek(1) {
                    None => {
                        self.pos += 1;
                    }
                    Some('\n') => {
                        self.pos += 2;
                    }
                    Some(_) => {
                        self.pos += 1;
                        s.push(self.escape());
                    }
                },
                Some(c) => {
                    s.push(c);
                    self.pos += 1;
                }
            }
        }
    }

    fn number(&mut self) -> (f64, bool) {
        let start = self.pos;
        let mut integer = true;
        if matches!(self.peek(0), Some('+' | '-')) {
            self.pos += 1;
        }
        while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.peek(0) == Some('.') && self.peek(1).is_some_and(|c| c.is_ascii_digit()) {
            integer = false;
            self.pos += 2;
            while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(0), Some('e' | 'E')) {
            let digit_at = if matches!(self.peek(1), Some('+' | '-')) { 2 } else { 1 };
            if self.peek(digit_at).is_some_and(|c| c.is_ascii_digit()) {
                integer = false;
                self.pos += digit_at + 1;
                while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        (text.parse::<f64>().unwrap_or(0.0), integer)
    }

    fn numeric(&mut self) -> Token {
        let (value, integer) = self.number();
        if self.starts_ident_at(0) {
            let unit = self.name();
            return Token::Dimension { value, unit };
        }
        if self.peek(0) == Some('%') {
            self.pos += 1;
            return Token::Percentage(value);
        }
        Token::Number { value, integer }
    }

    fn ident_like(&mut self) -> Token {
        let name = self.name();
        if self.peek(0) == Some('(') {
            self.pos += 1;
            if name.eq_ignore_ascii_case("url") {
                let mut look = 0;
                while matches!(self.peek(look), Some(' ' | '\t' | '\n')) {
                    look += 1;
                }
                if matches!(self.peek(look), Some('"' | '\'')) {
                    return Token::Function(name);
                }
                return self.url();
            }
            return Token::Function(name);
        }
        Token::Ident(name)
    }

    fn url(&mut self) -> Token {
        let mut s = String::new();
        while matches!(self.peek(0), Some(' ' | '\t' | '\n')) {
            self.pos += 1;
        }
        loop {
            match self.peek(0) {
                None => return Token::Url(s),
                Some(')') => {
                    self.pos += 1;
                    return Token::Url(s);
                }
                Some(' ' | '\t' | '\n') => {
                    while matches!(self.peek(0), Some(' ' | '\t' | '\n')) {
                        self.pos += 1;
                    }
                    match self.peek(0) {
                        Some(')') => {
                            self.pos += 1;
                            return Token::Url(s);
                        }
                        None => return Token::Url(s),
                        _ => {
                            self.bad_url_remnants();
                            return Token::BadUrl;
                        }
                    }
                }
                Some('"' | '\'' | '(') => {
                    self.bad_url_remnants();
                    return Token::BadUrl;
                }
                Some('\\') => {
                    if self.valid_escape_at(0) {
                        self.pos += 1;
                        s.push(self.escape());
                    } else {
                        self.bad_url_remnants();
                        return Token::BadUrl;
                    }
                }
                Some(c) => {
                    s.push(c);
                    self.pos += 1;
                }
            }
        }
    }

    fn bad_url_remnants(&mut self) {
        while let Some(c) = self.peek(0) {
            self.pos += 1;
            if c == ')' {
                return;
            }
            if c == '\\' && self.peek(0).is_some() {
                self.pos += 1;
            }
        }
    }
}

/// Tokens with leading and trailing whitespace removed.
fn trimmed(tokens: &[Token]) -> &[Token] {
    let mut a = 0;
    let mut b = tokens.len();
    while a < b && tokens[a] == Token::Whitespace {
        a += 1;
    }
    while b > a && tokens[b - 1] == Token::Whitespace {
        b -= 1;
    }
    &tokens[a..b]
}

/// Tokens of `input` with whitespace dropped entirely, or `Err` when any token is not
/// allowed in a plain descriptor value (functions such as `var()`, blocks, bad tokens).
fn plain_tokens(input: &str) -> Result<Vec<Token>, ParseError> {
    let mut out = Vec::new();
    for t in tokenize(input) {
        match t {
            Token::Whitespace => {}
            Token::Function(_)
            | Token::BadString
            | Token::BadUrl
            | Token::OpenCurly
            | Token::CloseCurly
            | Token::OpenParen
            | Token::CloseParen
            | Token::OpenSquare
            | Token::CloseSquare
            | Token::Semicolon => return Err(ParseError),
            other => out.push(other),
        }
    }
    Ok(out)
}

/// Splits on top-level commas. Each piece is trimmed of whitespace.
fn split_commas(tokens: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    for (i, t) in tokens.iter().enumerate() {
        match t {
            Token::Function(_) | Token::OpenParen | Token::OpenSquare | Token::OpenCurly => depth += 1,
            Token::CloseParen | Token::CloseSquare | Token::CloseCurly => depth = depth.saturating_sub(1),
            Token::Comma if depth == 0 => {
                out.push(trimmed(&tokens[start..i]));
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(trimmed(&tokens[start..]));
    out
}

// ---------------------------------------------------------------------------------------
// Serialization helpers (CSSOM §6.7)
// ---------------------------------------------------------------------------------------

/// Serializes a CSS number the way CSSOM does: shortest round-trip form, no exponent for
/// ordinary magnitudes, no trailing zeros, `-0` as `0`.
pub fn serialize_number(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    if v == 0.0 {
        return "0".to_string();
    }
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    // Round to six significant decimals like browsers, then trim.
    let s = format!("{:.6}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_string() } else { s.to_string() }
}

/// Serializes `s` as a CSS string with double quotes (CSSOM "serialize a string").
pub fn serialize_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\0' => out.push('\u{FFFD}'),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if ('\u{1}'..='\u{1F}').contains(&c) || c == '\u{7F}' => {
                out.push_str(&format!("\\{:x} ", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Serializes `s` as a CSS identifier (CSSOM "serialize an identifier").
pub fn serialize_identifier(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == '\0' {
            out.push('\u{FFFD}');
        } else if ('\u{1}'..='\u{1F}').contains(&c)
            || c == '\u{7F}'
            || (i == 0 && c.is_ascii_digit())
            || (i == 1 && c.is_ascii_digit() && chars[0] == '-')
        {
            out.push_str(&format!("\\{:x} ", c as u32));
        } else if i == 0 && c == '-' && chars.len() == 1 {
            out.push_str("\\-");
        } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
    out
}

/// Whether `word` is a CSS identifier that needs no escaping.
fn is_plain_ident(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let rest_ok = |it: std::str::Chars| it.clone().all(is_name_char);
    if first == '-' {
        match chars.clone().next() {
            Some(c) if is_name_start(c) || c == '-' => rest_ok(chars),
            _ => false,
        }
    } else {
        is_name_start(first) && rest_ok(chars)
    }
}

// ---------------------------------------------------------------------------------------
// Family names
// ---------------------------------------------------------------------------------------

/// Serializes a `FontFace.family` value. A name that reads back the same as a sequence of
/// plain identifiers stays bare (`Times New Roman`); anything else, including generic
/// family and CSS-wide keywords, is quoted (`"sans-serif"`, `"a  b"`, `""`).
pub fn serialize_family_name(name: &str) -> String {
    let words: Vec<&str> = name.split(' ').collect();
    let all_plain = !name.is_empty() && words.iter().all(|w| is_plain_ident(w));
    let reserved = words.len() == 1 && (is_generic_family(words[0]) || is_css_wide(words[0]));
    let any_wide = words.iter().any(|w| is_css_wide(w));
    if all_plain && !reserved && !any_wide {
        name.to_string()
    } else {
        serialize_string(name)
    }
}

/// Parses a `font-family` descriptor value from an `@font-face` rule: a single
/// `<family-name>` (a string, or identifiers joined by single spaces). Generic families
/// and CSS-wide keywords are rejected.
pub fn parse_family_descriptor(value: &str) -> Result<String, ParseError> {
    let toks = tokenize(value);
    let toks = trimmed(&toks);
    if let [Token::Str(s)] = toks {
        return Ok(s.clone());
    }
    let mut words = Vec::new();
    for t in toks {
        match t {
            Token::Ident(w) => words.push(w.as_str()),
            Token::Whitespace => {}
            _ => return Err(ParseError),
        }
    }
    if words.is_empty() || words.iter().any(|w| is_css_wide(w)) {
        return Err(ParseError);
    }
    if words.len() == 1 && is_generic_family(words[0]) {
        return Err(ParseError);
    }
    Ok(words.join(" "))
}

// ---------------------------------------------------------------------------------------
// Descriptors
// ---------------------------------------------------------------------------------------

/// The `FontFaceDescriptors` members (plus `family`, which shares the setter path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Descriptor {
    Style,
    Weight,
    Stretch,
    UnicodeRange,
    Variant,
    FeatureSettings,
    VariationSettings,
    Display,
    AscentOverride,
    DescentOverride,
    LineGapOverride,
    SizeAdjust,
}

impl Descriptor {
    /// Looks a descriptor up by its IDL attribute name (`lineGapOverride`) or its CSS
    /// descriptor name (`line-gap-override`). `width` and `font-width` alias `stretch`.
    pub fn from_name(name: &str) -> Option<Self> {
        let n = name.to_ascii_lowercase();
        Some(match n.as_str() {
            "style" | "font-style" => Self::Style,
            "weight" | "font-weight" => Self::Weight,
            "stretch" | "width" | "font-stretch" | "font-width" => Self::Stretch,
            "unicoderange" | "unicode-range" => Self::UnicodeRange,
            "variant" | "font-variant" => Self::Variant,
            "featuresettings" | "font-feature-settings" => Self::FeatureSettings,
            "variationsettings" | "font-variation-settings" => Self::VariationSettings,
            "display" | "font-display" => Self::Display,
            "ascentoverride" | "ascent-override" => Self::AscentOverride,
            "descentoverride" | "descent-override" => Self::DescentOverride,
            "linegapoverride" | "line-gap-override" => Self::LineGapOverride,
            "sizeadjust" | "size-adjust" => Self::SizeAdjust,
            _ => return None,
        })
    }

    /// The IDL attribute name.
    pub fn attribute_name(self) -> &'static str {
        match self {
            Self::Style => "style",
            Self::Weight => "weight",
            Self::Stretch => "stretch",
            Self::UnicodeRange => "unicodeRange",
            Self::Variant => "variant",
            Self::FeatureSettings => "featureSettings",
            Self::VariationSettings => "variationSettings",
            Self::Display => "display",
            Self::AscentOverride => "ascentOverride",
            Self::DescentOverride => "descentOverride",
            Self::LineGapOverride => "lineGapOverride",
            Self::SizeAdjust => "sizeAdjust",
        }
    }

    /// The value a `FontFace` reports before anything sets the descriptor.
    pub fn initial_value(self) -> &'static str {
        match self {
            Self::UnicodeRange => "U+0-10FFFF",
            Self::Display => "auto",
            Self::SizeAdjust => "100%",
            _ => "normal",
        }
    }

    /// Every descriptor, in IDL order.
    pub const ALL: [Descriptor; 12] = [
        Self::Style,
        Self::Weight,
        Self::Stretch,
        Self::UnicodeRange,
        Self::Variant,
        Self::FeatureSettings,
        Self::VariationSettings,
        Self::Display,
        Self::AscentOverride,
        Self::DescentOverride,
        Self::LineGapOverride,
        Self::SizeAdjust,
    ];
}

/// Parses `value` for `desc` and returns its serialization, or `Err` for a syntax error.
pub fn parse_descriptor(desc: Descriptor, value: &str) -> Result<String, ParseError> {
    match desc {
        Descriptor::Style => parse_style(value),
        Descriptor::Weight => parse_weight(value),
        Descriptor::Stretch => parse_stretch(value),
        Descriptor::UnicodeRange => parse_unicode_range(value).map(|r| serialize_unicode_ranges(&r)),
        Descriptor::Variant => parse_variant(value),
        Descriptor::FeatureSettings => parse_feature_settings(value),
        Descriptor::VariationSettings => parse_variation_settings(value),
        Descriptor::Display => parse_display(value),
        Descriptor::AscentOverride | Descriptor::DescentOverride | Descriptor::LineGapOverride => {
            parse_metric_override(value)
        }
        Descriptor::SizeAdjust => parse_size_adjust(value),
    }
}

fn single_keyword(toks: &[Token]) -> Option<String> {
    match toks {
        [Token::Ident(k)] => Some(k.to_ascii_lowercase()),
        _ => None,
    }
}

/// Angle in degrees from a dimension token, with the serialized form kept in its unit.
fn angle_token(t: &Token) -> Option<(f64, String)> {
    match t {
        Token::Dimension { value, unit } => {
            let u = unit.to_ascii_lowercase();
            let deg = match u.as_str() {
                "deg" => *value,
                "grad" => value * 0.9,
                "rad" => value.to_degrees(),
                "turn" => value * 360.0,
                _ => return None,
            };
            Some((deg, format!("{}{}", serialize_number(*value), u)))
        }
        Token::Number { value, .. } if *value == 0.0 => Some((0.0, "0deg".to_string())),
        _ => None,
    }
}

fn parse_style(value: &str) -> Result<String, ParseError> {
    let toks = plain_tokens(value)?;
    if let Some(k) = single_keyword(&toks) {
        return match k.as_str() {
            "auto" | "normal" | "italic" | "oblique" => Ok(k),
            _ => Err(ParseError),
        };
    }
    let Some(Token::Ident(first)) = toks.first() else {
        return Err(ParseError);
    };
    if !first.eq_ignore_ascii_case("oblique") || toks.len() > 3 {
        return Err(ParseError);
    }
    let mut parts = vec!["oblique".to_string()];
    for t in &toks[1..] {
        let (deg, text) = angle_token(t).ok_or(ParseError)?;
        if !(-90.0..=90.0).contains(&deg) {
            return Err(ParseError);
        }
        parts.push(text);
    }
    Ok(parts.join(" "))
}

fn weight_value(t: &Token) -> Option<String> {
    match t {
        Token::Ident(k) => {
            let k = k.to_ascii_lowercase();
            matches!(k.as_str(), "normal" | "bold").then_some(k)
        }
        Token::Number { value, .. } if (1.0..=1000.0).contains(value) => Some(serialize_number(*value)),
        _ => None,
    }
}

fn parse_weight(value: &str) -> Result<String, ParseError> {
    let toks = plain_tokens(value)?;
    if single_keyword(&toks).as_deref() == Some("auto") {
        return Ok("auto".to_string());
    }
    match toks.as_slice() {
        [a] => weight_value(a).ok_or(ParseError),
        [a, b] => Ok(format!("{} {}", weight_value(a).ok_or(ParseError)?, weight_value(b).ok_or(ParseError)?)),
        _ => Err(ParseError),
    }
}

fn stretch_value(t: &Token) -> Option<String> {
    match t {
        Token::Ident(k) => {
            let k = k.to_ascii_lowercase();
            STRETCH_KEYWORDS.iter().any(|(name, _)| *name == k).then_some(k)
        }
        Token::Percentage(p) if *p >= 0.0 => Some(format!("{}%", serialize_number(*p))),
        _ => None,
    }
}

fn parse_stretch(value: &str) -> Result<String, ParseError> {
    let toks = plain_tokens(value)?;
    if single_keyword(&toks).as_deref() == Some("auto") {
        return Ok("auto".to_string());
    }
    match toks.as_slice() {
        [a] => stretch_value(a).ok_or(ParseError),
        [a, b] => Ok(format!("{} {}", stretch_value(a).ok_or(ParseError)?, stretch_value(b).ok_or(ParseError)?)),
        _ => Err(ParseError),
    }
}

/// Parses a `unicode-range` list into inclusive ranges, in source order.
pub fn parse_unicode_range(value: &str) -> Result<Vec<(u32, u32)>, ParseError> {
    let mut ranges = Vec::new();
    for item in value.split(',') {
        let item = item.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C'));
        let rest = item
            .strip_prefix("U+")
            .or_else(|| item.strip_prefix("u+"))
            .ok_or(ParseError)?;
        let (lo, hi) = match rest.split_once('-') {
            Some((a, b)) => (parse_hex(a, false)?.0, parse_hex(b, false)?.0),
            None => parse_hex(rest, true)?,
        };
        if lo > hi || hi > 0x10FFFF {
            return Err(ParseError);
        }
        ranges.push((lo, hi));
    }
    if ranges.is_empty() {
        return Err(ParseError);
    }
    Ok(ranges)
}

/// Parses 1..=6 hex digits; with `wildcards`, trailing `?` widen the value to a range.
fn parse_hex(s: &str, wildcards: bool) -> Result<(u32, u32), ParseError> {
    if s.is_empty() || s.len() > 6 {
        return Err(ParseError);
    }
    let digits = s.trim_end_matches('?');
    let q = s.len() - digits.len();
    if q > 0 && !wildcards {
        return Err(ParseError);
    }
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ParseError);
    }
    if digits.is_empty() && q == 0 {
        return Err(ParseError);
    }
    let base = if digits.is_empty() { 0 } else { u32::from_str_radix(digits, 16).map_err(|_| ParseError)? };
    let shift = 4 * q as u32;
    let lo = base << shift;
    let hi = lo | ((1u32 << shift) - 1);
    Ok((lo, hi))
}

/// Serializes ranges as `U+20-7F, U+400-4FF` (uppercase hex, no padding).
pub fn serialize_unicode_ranges(ranges: &[(u32, u32)]) -> String {
    ranges
        .iter()
        .map(|&(lo, hi)| if lo == hi { format!("U+{:X}", lo) } else { format!("U+{:X}-{:X}", lo, hi) })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether any code point of `text` falls in `ranges`.
pub fn ranges_intersect_text(ranges: &[(u32, u32)], text: &str) -> bool {
    text.chars().any(|c| {
        let cp = c as u32;
        ranges.iter().any(|&(lo, hi)| lo <= cp && cp <= hi)
    })
}

fn parse_variant(value: &str) -> Result<String, ParseError> {
    let toks = plain_tokens(value)?;
    let mut words = Vec::new();
    for t in &toks {
        match t {
            Token::Ident(w) if !is_css_wide(w) => words.push(w.to_ascii_lowercase()),
            _ => return Err(ParseError),
        }
    }
    if words.is_empty() || (words.len() > 1 && words.iter().any(|w| w == "normal" || w == "none")) {
        return Err(ParseError);
    }
    Ok(words.join(" "))
}

fn tag_ok(tag: &str) -> bool {
    tag.chars().count() == 4 && tag.chars().all(|c| (' '..='~').contains(&c))
}

fn parse_feature_settings(value: &str) -> Result<String, ParseError> {
    let toks = tokenize(value);
    let toks = trimmed(&toks);
    if let Some(k) = single_keyword(toks) {
        return if k == "normal" { Ok(k) } else { Err(ParseError) };
    }
    let mut out = Vec::new();
    for item in split_commas(toks) {
        let parts: Vec<&Token> = item.iter().filter(|t| **t != Token::Whitespace).collect();
        let (tag, val) = match parts.as_slice() {
            [Token::Str(tag)] => (tag, 1i64),
            [Token::Str(tag), Token::Number { value, integer: true }] if *value >= 0.0 => (tag, *value as i64),
            [Token::Str(tag), Token::Ident(k)] if k.eq_ignore_ascii_case("on") => (tag, 1),
            [Token::Str(tag), Token::Ident(k)] if k.eq_ignore_ascii_case("off") => (tag, 0),
            _ => return Err(ParseError),
        };
        if !tag_ok(tag) {
            return Err(ParseError);
        }
        out.push(if val == 1 { serialize_string(tag) } else { format!("{} {}", serialize_string(tag), val) });
    }
    Ok(out.join(", "))
}

fn parse_variation_settings(value: &str) -> Result<String, ParseError> {
    let toks = tokenize(value);
    let toks = trimmed(&toks);
    if let Some(k) = single_keyword(toks) {
        return if k == "normal" { Ok(k) } else { Err(ParseError) };
    }
    let mut out = Vec::new();
    for item in split_commas(toks) {
        let parts: Vec<&Token> = item.iter().filter(|t| **t != Token::Whitespace).collect();
        match parts.as_slice() {
            [Token::Str(tag), Token::Number { value, .. }] if tag_ok(tag) => {
                out.push(format!("{} {}", serialize_string(tag), serialize_number(*value)));
            }
            _ => return Err(ParseError),
        }
    }
    Ok(out.join(", "))
}

fn parse_display(value: &str) -> Result<String, ParseError> {
    let toks = plain_tokens(value)?;
    match single_keyword(&toks) {
        Some(k) if matches!(k.as_str(), "auto" | "block" | "swap" | "fallback" | "optional") => Ok(k),
        _ => Err(ParseError),
    }
}

fn override_value(t: &Token) -> Option<String> {
    match t {
        Token::Ident(k) if k.eq_ignore_ascii_case("normal") => Some("normal".to_string()),
        Token::Percentage(p) if *p >= 0.0 => Some(format!("{}%", serialize_number(*p))),
        _ => None,
    }
}

fn parse_metric_override(value: &str) -> Result<String, ParseError> {
    let toks = plain_tokens(value)?;
    match toks.as_slice() {
        [a] => override_value(a).ok_or(ParseError),
        [a, b] if matches!((a, b), (Token::Percentage(_), Token::Percentage(_))) => {
            Ok(format!("{} {}", override_value(a).ok_or(ParseError)?, override_value(b).ok_or(ParseError)?))
        }
        _ => Err(ParseError),
    }
}

fn parse_size_adjust(value: &str) -> Result<String, ParseError> {
    let toks = plain_tokens(value)?;
    match toks.as_slice() {
        [Token::Percentage(p)] if *p >= 0.0 => Ok(format!("{}%", serialize_number(*p))),
        _ => Err(ParseError),
    }
}

// ---------------------------------------------------------------------------------------
// `src` descriptor
// ---------------------------------------------------------------------------------------

/// One entry of a `src` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontSrc {
    /// `url(...)` with its optional `format()` hint (lowercased).
    Url { url: String, format: Option<String> },
    /// `local(<family-name>)`.
    Local(String),
}

/// Formats this engine can decode; a `src` entry hinting at another is skipped.
const SUPPORTED_FORMATS: [&str; 7] = ["woff2", "woff", "truetype", "opentype", "collection", "ttf", "otf"];

/// Parses a `src` descriptor (or the string `source` of `new FontFace()`).
///
/// Entries that are individually invalid or name an unsupported format are dropped, as
/// CSS Fonts 4 §4.3 asks; the whole value is an error only when nothing usable remains.
pub fn parse_src(value: &str) -> Result<Vec<FontSrc>, ParseError> {
    let toks = tokenize(value);
    let mut out = Vec::new();
    for item in split_commas(trimmed(&toks)) {
        if let Some(src) = parse_src_item(item) {
            out.push(src);
        }
    }
    if out.is_empty() { Err(ParseError) } else { Ok(out) }
}

/// Contents of a function whose name token sits at `toks[0]`, up to its matching `)`,
/// and the index just after that `)`.
fn function_args(toks: &[Token]) -> Option<(&[Token], usize)> {
    let mut depth = 0usize;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Token::Function(_) | Token::OpenParen => depth += 1,
            Token::CloseParen => {
                depth -= 1;
                if depth == 0 {
                    return Some((trimmed(&toks[1..i]), i + 1));
                }
            }
            _ => {}
        }
    }
    // An unclosed function at the end of input closes implicitly (CSS Syntax 3 §5.4.9).
    (depth == 1).then(|| (trimmed(&toks[1..]), toks.len()))
}

fn parse_src_item(item: &[Token]) -> Option<FontSrc> {
    let first = item.first()?;
    let (src, mut i) = match first {
        Token::Url(u) => (FontSrc::Url { url: u.clone(), format: None }, 1),
        Token::Function(name) if name.eq_ignore_ascii_case("url") => {
            let (args, next) = function_args(item)?;
            match args {
                [Token::Str(u)] => (FontSrc::Url { url: u.clone(), format: None }, next),
                _ => return None,
            }
        }
        Token::Function(name) if name.eq_ignore_ascii_case("local") => {
            let (args, next) = function_args(item)?;
            let name = match args {
                [Token::Str(s)] => s.clone(),
                _ => {
                    let mut words = Vec::new();
                    for t in args {
                        match t {
                            Token::Ident(w) if !is_css_wide(w) => words.push(w.clone()),
                            Token::Whitespace => {}
                            _ => return None,
                        }
                    }
                    if words.is_empty() {
                        return None;
                    }
                    words.join(" ")
                }
            };
            if next != trimmed(item).len() {
                return None;
            }
            return Some(FontSrc::Local(name));
        }
        _ => return None,
    };
    let FontSrc::Url { url, .. } = src else {
        return None;
    };
    let mut format = None;
    while i < item.len() {
        match &item[i] {
            Token::Whitespace => i += 1,
            Token::Function(name) if name.eq_ignore_ascii_case("format") && format.is_none() => {
                let (args, next) = function_args(&item[i..])?;
                let f = match args {
                    [Token::Str(s)] | [Token::Ident(s)] => s.to_ascii_lowercase(),
                    _ => return None,
                };
                if !SUPPORTED_FORMATS.contains(&f.as_str()) && !f.ends_with("-variations") {
                    return None;
                }
                format = Some(f);
                i += next;
            }
            Token::Function(name) if name.eq_ignore_ascii_case("tech") => {
                let (args, next) = function_args(&item[i..])?;
                // Only plain outline fonts and the colour formats the rasterizer draws.
                for t in args {
                    match t {
                        Token::Ident(k)
                            if matches!(
                                k.to_ascii_lowercase().as_str(),
                                "variations" | "color-colrv0" | "color-colrv1" | "color-cbdt" | "color-sbix"
                            ) => {}
                        Token::Comma | Token::Whitespace => {}
                        _ => return None,
                    }
                }
                i += next;
            }
            _ => return None,
        }
    }
    Some(FontSrc::Url { url, format })
}

// ---------------------------------------------------------------------------------------
// `font` shorthand for load() / check()
// ---------------------------------------------------------------------------------------

/// The parts of a `font` shorthand that font matching needs.
#[derive(Debug, Clone, PartialEq)]
pub struct FontQuery {
    /// Family names in order; generic families are kept with `generic: true`.
    pub families: Vec<QueryFamily>,
    pub style: FontStyleValue,
    pub weight: f32,
    pub stretch: f32,
    /// The computed size when it is absolute (`px`, `pt`, keywords), else 16.
    pub size_px: f32,
}

/// One entry of a shorthand's family list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryFamily {
    pub name: String,
    pub generic: bool,
}

fn font_size_from(t: &Token) -> Option<f32> {
    match t {
        Token::Ident(k) => {
            let px = match k.to_ascii_lowercase().as_str() {
                "xx-small" => 9.0,
                "x-small" => 10.0,
                "small" => 13.0,
                "medium" => 16.0,
                "large" => 18.0,
                "x-large" => 24.0,
                "xx-large" => 32.0,
                "xxx-large" => 48.0,
                "larger" => 19.2,
                "smaller" => 13.3,
                "math" => 16.0,
                _ => return None,
            };
            Some(px)
        }
        Token::Number { value, .. } if *value == 0.0 => Some(0.0),
        Token::Percentage(p) if *p >= 0.0 => Some((16.0 * p / 100.0) as f32),
        Token::Dimension { value, unit } if *value >= 0.0 => {
            let v = *value as f32;
            let px = match unit.to_ascii_lowercase().as_str() {
                "px" => v,
                "pt" => v * 96.0 / 72.0,
                "pc" => v * 16.0,
                "in" => v * 96.0,
                "cm" => v * 96.0 / 2.54,
                "mm" => v * 96.0 / 25.4,
                "q" => v * 96.0 / 101.6,
                "em" | "rem" | "lh" | "rlh" | "cap" | "rcap" | "ic" | "ric" => v * 16.0,
                "ex" | "rex" | "ch" | "rch" => v * 8.0,
                "vw" | "vh" | "vi" | "vb" | "vmin" | "vmax" | "svw" | "svh" | "lvw" | "lvh" | "dvw" | "dvh"
                | "cqw" | "cqh" | "cqi" | "cqb" | "cqmin" | "cqmax" => v * 8.0,
                _ => return None,
            };
            Some(px)
        }
        _ => None,
    }
}

fn line_height_ok(t: &Token) -> bool {
    match t {
        Token::Ident(k) => k.eq_ignore_ascii_case("normal"),
        Token::Number { value, .. } | Token::Percentage(value) => *value >= 0.0,
        Token::Dimension { .. } => font_size_from(t).is_some(),
        _ => false,
    }
}

/// A token stream where math functions (`calc()` and friends) are folded into a single
/// placeholder so the shorthand grammar can treat them as one component value.
#[derive(Debug, Clone, PartialEq)]
enum Comp {
    Tok(Token),
    Math,
}

fn components(toks: &[Token]) -> Result<Vec<Comp>, ParseError> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        match &toks[i] {
            Token::Function(name) => {
                let n = name.to_ascii_lowercase();
                if !matches!(n.as_str(), "calc" | "min" | "max" | "clamp") {
                    return Err(ParseError);
                }
                let (args, next) = function_args(&toks[i..]).ok_or(ParseError)?;
                if args.iter().any(|t| matches!(t, Token::Function(f) if f.eq_ignore_ascii_case("var") || f.eq_ignore_ascii_case("env") || f.eq_ignore_ascii_case("attr"))) {
                    return Err(ParseError);
                }
                out.push(Comp::Math);
                i += next;
            }
            Token::BadString | Token::BadUrl | Token::Url(_) | Token::OpenCurly | Token::CloseCurly
            | Token::OpenParen | Token::CloseParen | Token::OpenSquare | Token::CloseSquare
            | Token::Semicolon | Token::AtKeyword(_) | Token::Hash(_) | Token::Colon => return Err(ParseError),
            t => {
                out.push(Comp::Tok(t.clone()));
                i += 1;
            }
        }
    }
    Ok(out)
}

/// Parses the `font` argument of `FontFaceSet.load()` / `check()` (CSS Fonts 4 §2.8).
///
/// CSS-wide keywords as the whole value or as an unquoted family word, `var()` anywhere,
/// and anything the shorthand grammar rejects are syntax errors. A system font keyword
/// parses to a query with no families (which matches no face).
pub fn parse_font_query(font: &str) -> Result<FontQuery, ParseError> {
    let toks = tokenize(font);
    let comps = components(trimmed(&toks))?;
    let mut query = FontQuery {
        families: Vec::new(),
        style: FontStyleValue::Normal,
        weight: 400.0,
        stretch: 100.0,
        size_px: 16.0,
    };
    let non_ws: Vec<&Comp> = comps.iter().filter(|c| **c != Comp::Tok(Token::Whitespace)).collect();
    if let [Comp::Tok(Token::Ident(k))] = non_ws.as_slice() {
        let k = k.to_ascii_lowercase();
        if SYSTEM_FONT_KEYWORDS.contains(&k.as_str()) {
            return Ok(query);
        }
        return Err(ParseError);
    }

    let mut i = 0;
    let skip_ws = |i: &mut usize| {
        while *i < comps.len() && comps[*i] == Comp::Tok(Token::Whitespace) {
            *i += 1;
        }
    };
    let (mut seen_style, mut seen_variant, mut seen_weight, mut seen_stretch) = (false, false, false, false);
    let mut normals = 0;
    // Pre-size keywords: up to four of style / small-caps / weight / stretch, any order.
    loop {
        skip_ws(&mut i);
        let Some(c) = comps.get(i) else {
            return Err(ParseError);
        };
        // Does a font-size start here?
        if let Comp::Tok(t) = c
            && font_size_from(t).is_some()
            && !matches!(t, Token::Number { value, .. } if *value != 0.0)
        {
            // `normal` style keywords and sizes are disjoint except `medium`/`large`… which
            // are sizes only, so the first size-looking token is the size.
            break;
        }
        if *c == Comp::Math {
            break;
        }
        match c {
            Comp::Tok(Token::Ident(k)) => {
                let k = k.to_ascii_lowercase();
                match k.as_str() {
                    "normal" => normals += 1,
                    "italic" if !seen_style => {
                        seen_style = true;
                        query.style = FontStyleValue::Italic;
                    }
                    "oblique" if !seen_style => {
                        seen_style = true;
                        query.style = FontStyleValue::Oblique(14.0);
                        let mut j = i + 1;
                        skip_ws(&mut j);
                        if let Some(Comp::Tok(t)) = comps.get(j)
                            && let Some((deg, _)) = angle_token(t)
                            && matches!(t, Token::Dimension { .. })
                        {
                            if !(-90.0..=90.0).contains(&deg) {
                                return Err(ParseError);
                            }
                            query.style = FontStyleValue::Oblique(deg as f32);
                            i = j;
                        }
                    }
                    "small-caps" if !seen_variant => seen_variant = true,
                    "bold" | "bolder" if !seen_weight => {
                        seen_weight = true;
                        query.weight = 700.0;
                    }
                    "lighter" if !seen_weight => {
                        seen_weight = true;
                        query.weight = 100.0;
                    }
                    _ => {
                        if let Some(&(_, pct)) = STRETCH_KEYWORDS.iter().find(|(n, _)| *n == k)
                            && !seen_stretch
                        {
                            seen_stretch = true;
                            query.stretch = pct;
                        } else {
                            return Err(ParseError);
                        }
                    }
                }
            }
            Comp::Tok(Token::Number { value, .. }) if !seen_weight && (1.0..=1000.0).contains(value) => {
                seen_weight = true;
                query.weight = *value as f32;
            }
            _ => return Err(ParseError),
        }
        i += 1;
        let used = normals + [seen_style, seen_variant, seen_weight, seen_stretch].iter().filter(|b| **b).count();
        if used > 4 {
            return Err(ParseError);
        }
    }

    // font-size
    match &comps[i] {
        Comp::Math => {}
        Comp::Tok(t) => query.size_px = font_size_from(t).ok_or(ParseError)?,
    }
    i += 1;
    skip_ws(&mut i);
    // optional / line-height
    if comps.get(i) == Some(&Comp::Tok(Token::Delim('/'))) {
        i += 1;
        skip_ws(&mut i);
        match comps.get(i) {
            Some(Comp::Math) => {}
            Some(Comp::Tok(t)) if line_height_ok(t) => {}
            _ => return Err(ParseError),
        }
        i += 1;
        skip_ws(&mut i);
    }

    // font-family list
    let rest: Vec<Token> = comps[i..]
        .iter()
        .map(|c| match c {
            Comp::Tok(t) => Ok(t.clone()),
            Comp::Math => Err(ParseError),
        })
        .collect::<Result<_, _>>()?;
    if rest.is_empty() {
        return Err(ParseError);
    }
    for item in split_commas(&rest) {
        query.families.push(parse_query_family(item)?);
    }
    Ok(query)
}

fn parse_query_family(item: &[Token]) -> Result<QueryFamily, ParseError> {
    match item {
        [Token::Str(s)] => Ok(QueryFamily { name: s.clone(), generic: false }),
        _ => {
            let mut words = Vec::new();
            for t in item {
                match t {
                    Token::Ident(w) => {
                        if is_css_wide(w) {
                            return Err(ParseError);
                        }
                        words.push(w.as_str());
                    }
                    Token::Whitespace => {}
                    _ => return Err(ParseError),
                }
            }
            if words.is_empty() {
                return Err(ParseError);
            }
            let generic = words.len() == 1 && is_generic_family(words[0]);
            Ok(QueryFamily { name: words.join(" "), generic })
        }
    }
}

// ---------------------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------------------

/// The descriptors of one face in a `FontFaceSet`, as their serialized strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceDescriptors {
    pub family: String,
    pub style: String,
    pub weight: String,
    pub stretch: String,
    pub unicode_range: String,
}

fn style_value(s: &str) -> FontStyleValue {
    let lower = s.to_ascii_lowercase();
    if lower == "auto" {
        return FontStyleValue::Normal;
    }
    FontStyleValue::parse(&lower).unwrap_or_default()
}

fn weight_range(s: &str) -> FontWeightRange {
    let lower = s.to_ascii_lowercase();
    let mapped: Vec<String> = lower
        .split_whitespace()
        .map(|w| match w {
            "normal" => "400".to_string(),
            "bold" => "700".to_string(),
            other => other.to_string(),
        })
        .collect();
    FontWeightRange::parse(&mapped.join(" ")).unwrap_or_default()
}

fn stretch_range(s: &str) -> FontStretchRange {
    let lower = s.to_ascii_lowercase();
    if lower == "auto" {
        return FontStretchRange::single(100.0);
    }
    let pcts: Vec<f32> = lower
        .split_whitespace()
        .filter_map(|w| {
            STRETCH_KEYWORDS
                .iter()
                .find(|(n, _)| *n == w)
                .map(|(_, p)| *p)
                .or_else(|| w.strip_suffix('%').and_then(|n| n.parse::<f32>().ok()))
        })
        .collect();
    match pcts.as_slice() {
        [a] => FontStretchRange::single(*a),
        [a, b] => FontStretchRange::range(*a, *b),
        _ => FontStretchRange::single(100.0),
    }
}

/// CSS Font Loading 3 §2.6 "find the matching font faces": the indices (into `faces`) of
/// the faces a `load()`/`check()` call is about, plus whether any family in the query
/// named a family the set holds.
///
/// For each non-generic family of the query, the faces of that family (case-insensitive)
/// are narrowed by `text` against their `unicode-range` and then by the CSS font matching
/// order: stretch, then style, then weight, keeping every face that ties at each step.
pub fn find_matching_faces(query: &FontQuery, text: &str, faces: &[FaceDescriptors]) -> (Vec<usize>, bool) {
    let mut out: Vec<usize> = Vec::new();
    let mut found_family = false;
    let desired_style = query.style;
    for fam in &query.families {
        if fam.generic {
            continue;
        }
        let candidates: Vec<usize> = faces
            .iter()
            .enumerate()
            .filter(|(_, f)| f.family.eq_ignore_ascii_case(&fam.name))
            .map(|(i, _)| i)
            .collect();
        if candidates.is_empty() {
            continue;
        }
        found_family = true;
        // unicode-range filter
        let in_range: Vec<usize> = candidates
            .into_iter()
            .filter(|&i| {
                let ranges = parse_unicode_range(&faces[i].unicode_range).unwrap_or_else(|_| vec![(0, 0x10FFFF)]);
                text.is_empty() || ranges_intersect_text(&ranges, text)
            })
            .collect();
        if in_range.is_empty() {
            continue;
        }
        let best = |set: Vec<usize>, dist: &dyn Fn(usize) -> f32| -> Vec<usize> {
            let min = set.iter().map(|&i| dist(i)).fold(f32::INFINITY, f32::min);
            set.into_iter().filter(|&i| (dist(i) - min).abs() < 1e-4).collect()
        };
        let set = best(in_range, &|i| stretch_range(&faces[i].stretch).match_distance(query.stretch));
        let set = best(set, &|i| style_value(&faces[i].style).match_distance(desired_style));
        let set = best(set, &|i| weight_range(&faces[i].weight).match_distance(query.weight));
        for i in set {
            if !out.contains(&i) {
                out.push(i);
            }
        }
    }
    out.sort_unstable();
    (out, found_family)
}

/// Checks a `unicode-range` against a [`UnicodeRangeSet`] built by the existing subset
/// planner, so both parsers agree on what a range covers. Used by tests and by callers
/// that already hold a set.
pub fn unicode_range_set(value: &str) -> Option<UnicodeRangeSet> {
    UnicodeRangeSet::parse(value).ok()
}

// ---------------------------------------------------------------------------------------
// @font-face extraction
// ---------------------------------------------------------------------------------------

/// One `@font-face` rule found in a style sheet: its declarations as
/// `(lowercased name, raw value text)` in source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFaceRuleText {
    pub declarations: Vec<(String, String)>,
}

impl FontFaceRuleText {
    /// The last value declared for `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.declarations.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// Finds the `@font-face` rules of a style sheet, at top level and inside conditional
/// group rules (`@media`, `@supports`, `@layer`, `@container`), in document order.
/// Nesting is bounded so hostile input cannot recurse without limit.
pub fn extract_font_face_rules(css: &str) -> Vec<FontFaceRuleText> {
    let chars: Vec<char> = css.chars().collect();
    let mut out = Vec::new();
    scan_rules(&chars, 0, chars.len(), 0, &mut out);
    out
}

fn skip_string(chars: &[char], mut i: usize, end: usize) -> usize {
    let q = chars[i];
    i += 1;
    while i < end {
        match chars[i] {
            '\\' => i += 2,
            '\n' => return i + 1,
            c if c == q => return i + 1,
            _ => i += 1,
        }
    }
    end
}

fn skip_comment(chars: &[char], i: usize, end: usize) -> usize {
    let mut j = i + 2;
    while j + 1 < end {
        if chars[j] == '*' && chars[j + 1] == '/' {
            return j + 2;
        }
        j += 1;
    }
    end
}

/// Index of the `}` matching the `{` at `open`, or `end`.
fn block_end(chars: &[char], open: usize, end: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open;
    while i < end {
        match chars[i] {
            '"' | '\'' => {
                i = skip_string(chars, i, end);
                continue;
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i = skip_comment(chars, i, end);
                continue;
            }
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    end
}

fn scan_rules(chars: &[char], start: usize, end: usize, depth: usize, out: &mut Vec<FontFaceRuleText>) {
    let mut i = start;
    while i < end {
        let c = chars[i];
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            i = skip_comment(chars, i, end);
            continue;
        }
        if c.is_whitespace() || c == ';' || c == '}' {
            i += 1;
            continue;
        }
        // Prelude: up to `{` or `;`.
        let prelude_start = i;
        while i < end && chars[i] != '{' && chars[i] != ';' {
            match chars[i] {
                '"' | '\'' => i = skip_string(chars, i, end),
                '/' if chars.get(i + 1) == Some(&'*') => i = skip_comment(chars, i, end),
                _ => i += 1,
            }
        }
        if i >= end {
            return;
        }
        if chars[i] == ';' {
            i += 1;
            continue;
        }
        let open = i;
        let close = block_end(chars, open, end);
        let prelude: String = chars[prelude_start..open].iter().collect();
        let prelude = prelude.trim().to_ascii_lowercase();
        if prelude == "@font-face" {
            out.push(FontFaceRuleText { declarations: parse_declarations(&chars[open + 1..close]) });
        } else if depth < 16
            && (prelude.starts_with("@media")
                || prelude.starts_with("@supports")
                || prelude.starts_with("@layer")
                || prelude.starts_with("@container")
                || prelude.starts_with("@scope")
                || prelude.starts_with("@document"))
        {
            scan_rules(chars, open + 1, close, depth + 1, out);
        }
        i = close + 1;
    }
}

/// Splits a declaration block into `(name, value)` pairs; `!important` is dropped
/// (descriptors ignore it) and malformed entries are skipped.
fn parse_declarations(block: &[char]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let end = block.len();
    let mut i = 0;
    let mut start = 0;
    let mut depth = 0usize;
    let flush = |from: usize, to: usize, out: &mut Vec<(String, String)>| {
        let text: String = block[from..to].iter().collect();
        if let Some((name, value)) = text.split_once(':') {
            let name = strip_comments(name).trim().to_ascii_lowercase();
            let mut value = strip_comments(value).trim().to_string();
            if let Some(idx) = value.to_ascii_lowercase().rfind("!important") {
                value.truncate(idx);
                value = value.trim().to_string();
            }
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                out.push((name, value));
            }
        }
    };
    while i < end {
        match block[i] {
            '"' | '\'' => {
                i = skip_string(block, i, end);
                continue;
            }
            '/' if block.get(i + 1) == Some(&'*') => {
                i = skip_comment(block, i, end);
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ';' if depth == 0 => {
                flush(start, i, &mut out);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    flush(start, end, &mut out);
    out
}

fn strip_comments(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
            i = skip_comment(&chars, i, chars.len());
            continue;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let e = skip_string(&chars, i, chars.len());
            out.extend(&chars[i..e]);
            i = e;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// A CSS-connected face ready for `FontFace`: its family and every descriptor serialized.
/// Descriptors that fail to parse keep their initial value, as an invalid declaration in
/// a style sheet is dropped rather than poisoning the rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedFace {
    pub family: String,
    pub src: String,
    pub descriptors: Vec<(Descriptor, String)>,
}

/// Builds the CSS-connected faces of a style sheet. A rule without a valid family or
/// `src` is not a font face (CSS Fonts 4 §4.1) and is skipped.
pub fn connected_faces(css: &str) -> Vec<ConnectedFace> {
    let mut out = Vec::new();
    for rule in extract_font_face_rules(css) {
        let Some(family) = rule.get("font-family").and_then(|v| parse_family_descriptor(v).ok()) else {
            continue;
        };
        let Some(src) = rule.get("src").filter(|v| parse_src(v).is_ok()) else {
            continue;
        };
        let mut descriptors = Vec::new();
        for d in Descriptor::ALL {
            let names: &[&str] = match d {
                Descriptor::Stretch => &["font-stretch", "font-width"],
                _ => &[],
            };
            let value = if names.is_empty() {
                css_name(d).and_then(|n| rule.get(n))
            } else {
                // The later of the two aliases wins.
                rule.declarations.iter().rev().find(|(n, _)| names.contains(&n.as_str())).map(|(_, v)| v.as_str())
            };
            let serialized = value
                .and_then(|v| parse_descriptor(d, v).ok())
                .unwrap_or_else(|| d.initial_value().to_string());
            descriptors.push((d, serialized));
        }
        out.push(ConnectedFace { family, src: src.to_string(), descriptors });
    }
    out
}

fn css_name(d: Descriptor) -> Option<&'static str> {
    Some(match d {
        Descriptor::Style => "font-style",
        Descriptor::Weight => "font-weight",
        Descriptor::Stretch => "font-stretch",
        Descriptor::UnicodeRange => "unicode-range",
        Descriptor::Variant => "font-variant",
        Descriptor::FeatureSettings => "font-feature-settings",
        Descriptor::VariationSettings => "font-variation-settings",
        Descriptor::Display => "font-display",
        Descriptor::AscentOverride => "ascent-override",
        Descriptor::DescentOverride => "descent-override",
        Descriptor::LineGapOverride => "line-gap-override",
        Descriptor::SizeAdjust => "size-adjust",
    })
}

/// The weight and italic flag the font registry files a face under, from serialized
/// `weight` and `style` descriptors.
pub fn registry_key(weight: &str, style: &str) -> (u16, bool) {
    let w = weight_range(weight);
    let mid = ((w.min + w.max) / 2.0).round().clamp(100.0, 900.0) as u16;
    let italic = matches!(style_value(style), FontStyleValue::Italic | FontStyleValue::Oblique(_) | FontStyleValue::ObliqueRange(..));
    (mid, italic)
}

// ---------------------------------------------------------------------------------------
// Loaded face information (`FontFace.variations`, `FontFace.palettes`)
// ---------------------------------------------------------------------------------------

/// One variation axis of a loaded variable font (`FontFaceVariationAxis`).
#[derive(Debug, Clone, PartialEq)]
pub struct VariationAxisInfo {
    /// The axis name from the `name` table, or the tag when the font names none.
    pub name: String,
    pub tag: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
}

/// One `CPAL` palette (`FontFacePalette`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteInfo {
    /// Entries serialized as CSS colors (`rgb(r, g, b)` or `rgba(r, g, b, a)`).
    pub colors: Vec<String>,
    pub usable_with_light: bool,
    pub usable_with_dark: bool,
}

/// What script can learn about a loaded face.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FontInfo {
    pub axes: Vec<VariationAxisInfo>,
    pub palettes: Vec<PaletteInfo>,
}

/// Most palettes and entries reported, so a crafted CPAL table cannot make script
/// allocate without bound.
const MAX_PALETTES: usize = 256;
const MAX_PALETTE_ENTRIES: usize = 1024;

/// Serializes a CPAL colour the way CSSOM serializes an sRGB colour.
fn css_color(c: crate::color_emoji_fonts::RgbaColor) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        let a = (f64::from(c.a) / 255.0 * 1000.0).round() / 1000.0;
        format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, serialize_number(a))
    }
}

/// The palettes of a binary `CPAL` table, empty when it does not parse.
pub fn cpal_palettes(data: &[u8]) -> Vec<PaletteInfo> {
    let Ok(cpal) = crate::color_emoji_fonts::CpalTable::parse(data) else {
        return Vec::new();
    };
    let entries = usize::from(cpal.num_palette_entries).min(MAX_PALETTE_ENTRIES);
    let mut out = Vec::new();
    for (p, &start) in cpal.color_record_indices.iter().enumerate().take(MAX_PALETTES) {
        let start = usize::from(start);
        let colors = (0..entries)
            .filter_map(|e| cpal.color_records.get(start + e).copied())
            .map(css_color)
            .collect();
        let ty = cpal.palette_types.get(p).copied().unwrap_or_default();
        out.push(PaletteInfo {
            colors,
            usable_with_light: ty.usable_with_light(),
            usable_with_dark: ty.usable_with_dark(),
        });
    }
    out
}

/// Variation axes and colour palettes of decoded sfnt bytes (`None` if they do not parse).
pub fn font_info(sfnt: &[u8]) -> Option<FontInfo> {
    let face = ttf_parser::Face::parse(sfnt, 0).ok()?;
    let mut info = FontInfo::default();
    for axis in face.variation_axes() {
        let tag_bytes = axis.tag.to_bytes();
        let tag: String = tag_bytes.iter().map(|&b| if (0x20..0x7F).contains(&b) { b as char } else { '?' }).collect();
        let name = face
            .names()
            .into_iter()
            .filter(|n| n.name_id == axis.name_id && n.is_unicode())
            .find_map(|n| n.to_string())
            .unwrap_or_else(|| tag.clone());
        info.axes.push(VariationAxisInfo {
            name,
            tag,
            min: f64::from(axis.min_value),
            max: f64::from(axis.max_value),
            default: f64::from(axis.def_value),
        });
    }
    if let Some(data) = face.raw_face().table(ttf_parser::Tag::from_bytes(b"CPAL")) {
        info.palettes = cpal_palettes(data);
    }
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer_basics() {
        let t = tokenize("'wght' 850, url(a.woff) format(\"woff\") 12.5% -3px");
        assert_eq!(t[0], Token::Str("wght".into()));
        assert_eq!(t[2], Token::Number { value: 850.0, integer: true });
        assert!(t.contains(&Token::Url("a.woff".into())));
        assert!(t.contains(&Token::Function("format".into())));
        assert!(t.contains(&Token::Percentage(12.5)));
        assert!(t.contains(&Token::Dimension { value: -3.0, unit: "px".into() }));
    }

    #[test]
    fn tokenizer_escapes_and_comments() {
        let t = tokenize("/* x */ \\66 oo \"a\\\"b\" #id");
        assert_eq!(t[1], Token::Ident("foo".into()));
        assert!(t.contains(&Token::Str("a\"b".into())));
        assert!(t.contains(&Token::Hash("id".into())));
        assert_eq!(tokenize("\"abc\ndef")[0], Token::BadString);
        assert_eq!(tokenize("url(a b)")[0], Token::BadUrl);
    }

    #[test]
    fn numbers_serialize_shortest() {
        assert_eq!(serialize_number(850.0), "850");
        assert_eq!(serialize_number(0.5), "0.5");
        assert_eq!(serialize_number(-0.0), "0");
        assert_eq!(serialize_number(12.25), "12.25");
        assert_eq!(serialize_number(1.0 / 3.0), "0.333333");
    }

    #[test]
    fn family_serialization() {
        assert_eq!(serialize_family_name("Times New Roman"), "Times New Roman");
        assert_eq!(serialize_family_name("sans-serif"), "\"sans-serif\"");
        assert_eq!(serialize_family_name("A, B"), "\"A, B\"");
        assert_eq!(serialize_family_name("a 1"), "\"a 1\"");
        assert_eq!(serialize_family_name(""), "\"\"");
        assert_eq!(serialize_family_name("a  b"), "\"a  b\"");
        assert_eq!(serialize_family_name(" a b"), "\" a b\"");
        assert_eq!(serialize_family_name("inherit"), "\"inherit\"");
        assert_eq!(serialize_family_name("content:Segoe UI"), "\"content:Segoe UI\"");
        assert_eq!(serialize_family_name("FontFamily AhemTest"), "FontFamily AhemTest");
        assert_eq!(serialize_family_name("say \"hi\""), "\"say \\\"hi\\\"\"");
    }

    #[test]
    fn family_descriptor() {
        assert_eq!(parse_family_descriptor("\"Lato\""), Ok("Lato".into()));
        assert_eq!(parse_family_descriptor("Lato  Width"), Ok("Lato Width".into()));
        assert!(parse_family_descriptor("serif").is_err());
        assert!(parse_family_descriptor("inherit").is_err());
        assert!(parse_family_descriptor("a, b").is_err());
        assert!(parse_family_descriptor("").is_err());
    }

    #[test]
    fn style_descriptor() {
        let p = |v| parse_descriptor(Descriptor::Style, v);
        assert_eq!(p("Italic"), Ok("italic".into()));
        assert_eq!(p("oblique 40deg"), Ok("oblique 40deg".into()));
        assert_eq!(p("oblique 10deg 20deg"), Ok("oblique 10deg 20deg".into()));
        assert_eq!(p("oblique 0.1turn"), Ok("oblique 0.1turn".into()));
        assert!(p("oblique 100deg").is_err());
        assert!(p("bold").is_err());
        assert!(p("inherit").is_err());
        assert!(p("var(--x)").is_err());
    }

    #[test]
    fn weight_descriptor() {
        let p = |v| parse_descriptor(Descriptor::Weight, v);
        assert_eq!(p("bold"), Ok("bold".into()));
        assert_eq!(p("700"), Ok("700".into()));
        assert_eq!(p("100 900"), Ok("100 900".into()));
        assert_eq!(p("normal bold"), Ok("normal bold".into()));
        assert!(p("bolder").is_err());
        assert!(p("0").is_err());
        assert!(p("1001").is_err());
        assert!(p("100 200 300").is_err());
    }

    #[test]
    fn stretch_descriptor() {
        let p = |v| parse_descriptor(Descriptor::Stretch, v);
        assert_eq!(p("expanded"), Ok("expanded".into()));
        assert_eq!(p("125%"), Ok("125%".into()));
        assert_eq!(p("50% 200%"), Ok("50% 200%".into()));
        assert!(p("invalid").is_err());
        assert!(p("-5%").is_err());
        assert_eq!(Descriptor::from_name("width"), Some(Descriptor::Stretch));
        assert_eq!(Descriptor::from_name("font-width"), Some(Descriptor::Stretch));
    }

    #[test]
    fn unicode_range_descriptor() {
        let p = |v| parse_descriptor(Descriptor::UnicodeRange, v);
        assert_eq!(p("U+0020-007F"), Ok("U+20-7F".into()));
        assert_eq!(p("U+0000-00FF"), Ok("U+0-FF".into()));
        assert_eq!(p("U+4??"), Ok("U+400-4FF".into()));
        assert_eq!(p("u+26, U+30-39"), Ok("U+26, U+30-39".into()));
        assert_eq!(p("U+0-10FFFF"), Ok("U+0-10FFFF".into()));
        assert!(p("U+110000").is_err());
        assert!(p("U+50-20").is_err());
        assert!(p("U+1-2?").is_err());
        assert!(p("26").is_err());
        assert!(p("").is_err());
    }

    #[test]
    fn feature_and_variation_settings() {
        let f = |v| parse_descriptor(Descriptor::FeatureSettings, v);
        assert_eq!(f("'liga' 1"), Ok("\"liga\"".into()));
        assert_eq!(f("\"smcp\" off"), Ok("\"smcp\" 0".into()));
        assert_eq!(f("'swsh' 2, 'kern' on"), Ok("\"swsh\" 2, \"kern\"".into()));
        assert_eq!(f("normal"), Ok("normal".into()));
        assert!(f("'lig' 1").is_err());
        assert!(f("'liga' -1").is_err());
        assert!(f("liga").is_err());
        let v = |x| parse_descriptor(Descriptor::VariationSettings, x);
        assert_eq!(v("'wght' 850"), Ok("\"wght\" 850".into()));
        assert_eq!(v("\"wght\" 500, 'wdth' 87.5"), Ok("\"wght\" 500, \"wdth\" 87.5".into()));
        assert!(v("'wght'").is_err());
    }

    #[test]
    fn display_overrides_and_size_adjust() {
        assert_eq!(parse_descriptor(Descriptor::Display, "Fallback"), Ok("fallback".into()));
        assert!(parse_descriptor(Descriptor::Display, "fast").is_err());
        let o = |v| parse_descriptor(Descriptor::AscentOverride, v);
        assert_eq!(o("normal"), Ok("normal".into()));
        assert_eq!(o("50%"), Ok("50%".into()));
        assert_eq!(o("50% 60%"), Ok("50% 60%".into()));
        assert!(o("-50%").is_err());
        assert!(o("10px").is_err());
        assert_eq!(parse_descriptor(Descriptor::SizeAdjust, "90%"), Ok("90%".into()));
        assert!(parse_descriptor(Descriptor::SizeAdjust, "normal").is_err());
    }

    #[test]
    fn src_lists() {
        let s = parse_src("url(\"a.woff2\") format(\"woff2\"), local(Arial Bold), url(b.svg) format(svg), url(c.ttf)").unwrap();
        assert_eq!(
            s,
            vec![
                FontSrc::Url { url: "a.woff2".into(), format: Some("woff2".into()) },
                FontSrc::Local("Arial Bold".into()),
                FontSrc::Url { url: "c.ttf".into(), format: None },
            ]
        );
        assert_eq!(parse_src("local(\"x y\")").unwrap(), vec![FontSrc::Local("x y".into())]);
        assert!(parse_src("src").is_err());
        assert!(parse_src("url(a) format(\"embedded-opentype\")").is_err());
        assert_eq!(
            parse_src("url(a.ttf) tech(color-colrv1)").unwrap(),
            vec![FontSrc::Url { url: "a.ttf".into(), format: None }]
        );
        assert!(parse_src("url(a.ttf) tech(incremental)").is_err());
    }

    #[test]
    fn font_query_grammar() {
        let q = parse_font_query("italic bold 16px/1.5 'Noto Sans', sans-serif").unwrap();
        assert_eq!(q.style, FontStyleValue::Italic);
        assert_eq!(q.weight, 700.0);
        assert_eq!(q.size_px, 16.0);
        assert_eq!(q.families[0], QueryFamily { name: "Noto Sans".into(), generic: false });
        assert!(q.families[1].generic);
        let q = parse_font_query("12px Ahem").unwrap();
        assert_eq!(q.families[0].name, "Ahem");
        let q = parse_font_query("1px \"\"").unwrap();
        assert_eq!(q.families[0].name, "");
        assert_eq!(parse_font_query("caption").unwrap().families.len(), 0);
        let q = parse_font_query("condensed 300 calc(10px + 2px) Foo Bar").unwrap();
        assert_eq!(q.stretch, 75.0);
        assert_eq!(q.weight, 300.0);
        assert_eq!(q.families[0].name, "Foo Bar");
    }

    #[test]
    fn font_query_rejections() {
        for bad in [
            "initial",
            "inherit",
            "medium initial",
            "medium revert-layer",
            "var(--x) serif",
            "var(--x, 10px) serif",
            "",
            "16px",
            "bold",
            "16px a, , b",
            "foo 16px bar",
            "16px / bar",
            "italic italic 16px x",
        ] {
            assert!(parse_font_query(bad).is_err(), "{bad} should be rejected");
        }
    }

    fn face(family: &str, style: &str, weight: &str, stretch: &str, range: &str) -> FaceDescriptors {
        FaceDescriptors {
            family: family.into(),
            style: style.into(),
            weight: weight.into(),
            stretch: stretch.into(),
            unicode_range: range.into(),
        }
    }

    #[test]
    fn matching_picks_best_face_per_family() {
        let faces = vec![
            face("A", "normal", "400", "normal", "U+0-10FFFF"),
            face("A", "normal", "700", "normal", "U+0-10FFFF"),
            face("A", "italic", "400", "normal", "U+0-10FFFF"),
            face("B", "normal", "normal", "normal", "U+400-4FF"),
        ];
        let q = parse_font_query("bold 12px a").unwrap();
        assert_eq!(find_matching_faces(&q, " ", &faces), (vec![1], true));
        let q = parse_font_query("italic 12px A").unwrap();
        assert_eq!(find_matching_faces(&q, " ", &faces).0, vec![2]);
        // unicode-range filters by text
        let q = parse_font_query("12px B").unwrap();
        assert_eq!(find_matching_faces(&q, "hello", &faces), (vec![], true));
        assert_eq!(find_matching_faces(&q, "\u{0416}", &faces), (vec![3], true));
        // generic and unknown families match nothing
        let q = parse_font_query("12px serif, Unknown").unwrap();
        assert_eq!(find_matching_faces(&q, " ", &faces), (vec![], false));
        // several families collect from each
        let q = parse_font_query("12px A, B").unwrap();
        assert_eq!(find_matching_faces(&q, "\u{0416}", &faces).0, vec![0, 3]);
    }

    #[test]
    fn font_face_extraction() {
        let css = r#"
            body { color: red }
            @font-face { font-family: "WebFont"; src: url("r.otf") format("opentype"); }
            @media screen { @font-face { font-family: Inner; src: url(i.woff2); font-weight: bold !important; } }
            /* @font-face { font-family: Commented; src: url(x) } */
            @font-face { font-family: serif; src: url(bad) }
            @font-face { font-family: NoSrc }
            @import url("x.css");
        "#;
        let faces = connected_faces(css);
        assert_eq!(faces.len(), 2);
        assert_eq!(faces[0].family, "WebFont");
        assert_eq!(faces[1].family, "Inner");
        let weight = faces[1].descriptors.iter().find(|(d, _)| *d == Descriptor::Weight).unwrap();
        assert_eq!(weight.1, "bold");
    }

    #[test]
    fn connected_face_descriptors_serialize() {
        let css = r#"@font-face {
            font-family: "Lato"; src: url("/fonts/Lato-Medium.ttf"); font-style: normal;
            ascent-override: 50%; descent-override: 30%; font-display: fallback;
            font-feature-settings: "smcp" off; font-stretch: ultra-expanded;
            font-style: oblique 40deg; font-variation-settings: "wght" 500; font-weight: bold;
            line-gap-override: 10%; unicode-range: U+4??; }
            @font-face { font-family: "Lato Width"; src: url(x.ttf); font-width: ultra-expanded; }"#;
        let faces = connected_faces(css);
        let get = |i: usize, d: Descriptor| faces[i].descriptors.iter().find(|(x, _)| *x == d).unwrap().1.clone();
        assert_eq!(get(0, Descriptor::Style), "oblique 40deg");
        assert_eq!(get(0, Descriptor::FeatureSettings), "\"smcp\" 0");
        assert_eq!(get(0, Descriptor::UnicodeRange), "U+400-4FF");
        assert_eq!(get(0, Descriptor::Display), "fallback");
        assert_eq!(get(0, Descriptor::Weight), "bold");
        assert_eq!(get(1, Descriptor::Stretch), "ultra-expanded");
        assert_eq!(get(1, Descriptor::SizeAdjust), "100%");
    }

    #[test]
    fn registry_keys() {
        assert_eq!(registry_key("bold", "normal"), (700, false));
        assert_eq!(registry_key("100 900", "italic"), (500, true));
        assert_eq!(registry_key("normal", "oblique 10deg"), (400, true));
    }

    #[test]
    fn unicode_set_agrees() {
        let set = unicode_range_set("U+0-7F").expect("parses");
        assert!(set.contains_codepoint(0x41));
        assert!(!set.contains_codepoint(0x416));
    }

    #[test]
    fn font_info_of_a_static_face() {
        let info = font_info(crate::DEFAULT_FONT_BYTES).expect("default face parses");
        assert!(info.axes.is_empty());
        assert!(font_info(&[0u8; 32]).is_none());
        assert_eq!(css_color(crate::color_emoji_fonts::RgbaColor { r: 1, g: 2, b: 3, a: 255 }), "rgb(1, 2, 3)");
        assert_eq!(css_color(crate::color_emoji_fonts::RgbaColor { r: 1, g: 2, b: 3, a: 51 }), "rgba(1, 2, 3, 0.2)");
    }

    #[test]
    fn font_info_reads_cpal_palettes() {
        // A minimal sfnt holding only a CPAL v1 table: 2 entries, 2 palettes.
        let mut cpal = Vec::new();
        cpal.extend_from_slice(&1u16.to_be_bytes()); // version
        cpal.extend_from_slice(&2u16.to_be_bytes()); // entries per palette
        cpal.extend_from_slice(&2u16.to_be_bytes()); // palettes
        cpal.extend_from_slice(&4u16.to_be_bytes()); // color records
        let header_len = 12 + 2 * 2 + 12;
        let types_off = header_len;
        let records_off = types_off + 8;
        cpal.extend_from_slice(&(records_off as u32).to_be_bytes());
        cpal.extend_from_slice(&0u16.to_be_bytes());
        cpal.extend_from_slice(&2u16.to_be_bytes());
        cpal.extend_from_slice(&(types_off as u32).to_be_bytes());
        cpal.extend_from_slice(&0u32.to_be_bytes());
        cpal.extend_from_slice(&0u32.to_be_bytes());
        cpal.extend_from_slice(&1u32.to_be_bytes()); // palette 0: light
        cpal.extend_from_slice(&2u32.to_be_bytes()); // palette 1: dark
        for (b, g, r, a) in [(0, 0, 255, 255), (255, 0, 0, 128), (0, 255, 0, 255), (0, 0, 0, 0)] {
            cpal.extend_from_slice(&[b, g, r, a]);
        }
        let palettes = cpal_palettes(&cpal);
        assert_eq!(palettes.len(), 2);
        assert_eq!(palettes[0].colors, vec!["rgb(255, 0, 0)".to_string(), "rgba(0, 0, 255, 0.502)".to_string()]);
        assert!(palettes[0].usable_with_light && !palettes[0].usable_with_dark);
        assert_eq!(palettes[1].colors, vec!["rgb(0, 255, 0)".to_string(), "rgba(0, 0, 0, 0)".to_string()]);
        assert!(palettes[1].usable_with_dark && !palettes[1].usable_with_light);
        assert!(cpal_palettes(&cpal[..6]).is_empty());
    }

    #[test]
    fn hostile_inputs_do_not_panic() {
        let long = "@media{".repeat(5000);
        let _ = extract_font_face_rules(&long);
        let _ = parse_font_query(&"(".repeat(1000));
        let _ = parse_src(&"url(".repeat(1000));
        let _ = tokenize("\\");
        let _ = tokenize("'\\");
        let _ = tokenize("url(\\");
        let _ = parse_descriptor(Descriptor::UnicodeRange, "U+??????");
        assert_eq!(parse_descriptor(Descriptor::UnicodeRange, "U+??????"), Err(ParseError));
    }
}
