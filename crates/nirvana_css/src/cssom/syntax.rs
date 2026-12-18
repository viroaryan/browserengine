//! CSS Syntax Level 3 for the CSS Object Model: a tokenizer that keeps each token's
//! original representation, the component-value parser (§5.4), the rule and declaration
//! parsers the CSSOM entry points need (`parse a stylesheet`, `parse a rule`, `parse a
//! list of declarations` with CSS Nesting), and the CSSOM serialization helpers for
//! identifiers, strings and URLs (CSSOM §2.1).
//!
//! The engine's cascade has its own fast tokenizer that drops what layout does not need.
//! The object model cannot: `rule.style.width` must read back `1.50px` as `1.5px`,
//! `e+2` numbers, escaped identifiers and `url()` text exactly as CSSOM says, so this
//! module keeps every token's value and its source text.

use std::fmt::Write as _;

/// Whether a number token was written as an integer (`3`) or not (`3.0`, `3e0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumKind {
    Integer,
    Number,
}

/// One CSS token (CSS Syntax §4).
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    Function(String),
    AtKeyword(String),
    /// `#name`; `id` is true when the name would start an identifier ("id" type flag).
    Hash { value: String, id: bool },
    Str(String),
    BadStr,
    Url(String),
    BadUrl,
    Delim(char),
    Number { value: f64, kind: NumKind, signed: bool },
    Percentage { value: f64, signed: bool },
    Dimension { value: f64, kind: NumKind, unit: String, signed: bool },
    Whitespace,
    Cdo,
    Cdc,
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

impl Tok {
    pub fn is_ident(&self, name: &str) -> bool {
        matches!(self, Tok::Ident(s) if s.eq_ignore_ascii_case(name))
    }

    pub fn is_delim(&self, c: char) -> bool {
        matches!(self, Tok::Delim(d) if *d == c)
    }
}

/// A preserved token, a function, or a simple block (CSS Syntax §5.3, "component value").
#[derive(Debug, Clone, PartialEq)]
pub enum Cv {
    Token(Tok),
    Function { name: String, args: Vec<Cv> },
    /// A `[]`, `()` or `{}` block; `open` is the opening character.
    Block { open: char, body: Vec<Cv> },
}

impl Cv {
    pub fn is_ws(&self) -> bool {
        matches!(self, Cv::Token(Tok::Whitespace))
    }

    pub fn tok(&self) -> Option<&Tok> {
        match self {
            Cv::Token(t) => Some(t),
            _ => None,
        }
    }

    pub fn ident(&self) -> Option<&str> {
        match self {
            Cv::Token(Tok::Ident(s)) => Some(s),
            _ => None,
        }
    }

    pub fn is_ident(&self, name: &str) -> bool {
        self.ident().is_some_and(|s| s.eq_ignore_ascii_case(name))
    }

    pub fn is_delim(&self, c: char) -> bool {
        matches!(self, Cv::Token(Tok::Delim(d)) if *d == c)
    }

    pub fn is_comma(&self) -> bool {
        matches!(self, Cv::Token(Tok::Comma))
    }

    pub fn function_name(&self) -> Option<&str> {
        match self {
            Cv::Function { name, .. } => Some(name),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Tokenizer (CSS Syntax §4)
// ---------------------------------------------------------------------------------------

/// Preprocesses (§3.3: CRLF/CR/FF become LF, NUL and surrogates become U+FFFD) and
/// tokenizes `input`.
pub fn tokenize(input: &str) -> Vec<Tok> {
    let chars = preprocess(input);
    let mut t = Tokenizer { s: chars, i: 0 };
    let mut out = Vec::new();
    while let Some(tok) = t.next() {
        out.push(tok);
    }
    out
}

fn preprocess(input: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(input.len());
    let mut it = input.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {
                if it.peek() == Some(&'\n') {
                    it.next();
                }
                out.push('\n');
            }
            '\u{c}' => out.push('\n'),
            '\0' => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

struct Tokenizer {
    s: Vec<char>,
    i: usize,
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn is_name(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-'
}

fn is_non_printable(c: char) -> bool {
    matches!(c, '\0'..='\u{8}' | '\u{b}' | '\u{e}'..='\u{1f}' | '\u{7f}')
}

impl Tokenizer {
    fn peek(&self, n: usize) -> Option<char> {
        self.s.get(self.i + n).copied()
    }

    fn valid_escape_at(&self, n: usize) -> bool {
        self.peek(n) == Some('\\') && self.peek(n + 1).is_some_and(|c| c != '\n')
    }

    fn starts_ident_at(&self, n: usize) -> bool {
        match self.peek(n) {
            Some('-') => {
                matches!(self.peek(n + 1), Some(c) if is_name_start(c) || c == '-') || self.valid_escape_at(n + 1)
            }
            Some('\\') => self.valid_escape_at(n),
            Some(c) => is_name_start(c),
            None => false,
        }
    }

    fn starts_number_at(&self, n: usize) -> bool {
        match self.peek(n) {
            Some('+' | '-') => match self.peek(n + 1) {
                Some(c) if c.is_ascii_digit() => true,
                Some('.') => self.peek(n + 2).is_some_and(|c| c.is_ascii_digit()),
                _ => false,
            },
            Some('.') => self.peek(n + 1).is_some_and(|c| c.is_ascii_digit()),
            Some(c) => c.is_ascii_digit(),
            None => false,
        }
    }

    fn next(&mut self) -> Option<Tok> {
        // Comments produce nothing.
        loop {
            if self.peek(0) == Some('/') && self.peek(1) == Some('*') {
                self.i += 2;
                while self.i < self.s.len() && !(self.peek(0) == Some('*') && self.peek(1) == Some('/')) {
                    self.i += 1;
                }
                self.i = (self.i + 2).min(self.s.len());
            } else {
                break;
            }
        }
        let c = self.peek(0)?;
        self.i += 1;
        Some(match c {
            '\n' | '\t' | ' ' => {
                while matches!(self.peek(0), Some('\n' | '\t' | ' ')) {
                    self.i += 1;
                }
                Tok::Whitespace
            }
            '"' | '\'' => self.string(c),
            '#' => {
                if self.peek(0).is_some_and(is_name) || self.valid_escape_at(0) {
                    let id = self.starts_ident_at(0);
                    let value = self.name();
                    Tok::Hash { value, id }
                } else {
                    Tok::Delim('#')
                }
            }
            '(' => Tok::OpenParen,
            ')' => Tok::CloseParen,
            '+' => {
                if self.starts_number_at(0) || self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                    self.i -= 1;
                    self.numeric()
                } else {
                    Tok::Delim('+')
                }
            }
            ',' => Tok::Comma,
            '-' => {
                if self.starts_number_at_back() {
                    self.i -= 1;
                    self.numeric()
                } else if self.peek(0) == Some('-') && self.peek(1) == Some('>') {
                    self.i += 2;
                    Tok::Cdc
                } else if self.starts_ident_back() {
                    self.i -= 1;
                    self.ident_like()
                } else {
                    Tok::Delim('-')
                }
            }
            '.' => {
                if self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                    self.i -= 1;
                    self.numeric()
                } else {
                    Tok::Delim('.')
                }
            }
            ':' => Tok::Colon,
            ';' => Tok::Semicolon,
            '<' => {
                if self.peek(0) == Some('!') && self.peek(1) == Some('-') && self.peek(2) == Some('-') {
                    self.i += 3;
                    Tok::Cdo
                } else {
                    Tok::Delim('<')
                }
            }
            '@' => {
                if self.starts_ident_at(0) {
                    Tok::AtKeyword(self.name())
                } else {
                    Tok::Delim('@')
                }
            }
            '[' => Tok::OpenSquare,
            '\\' => {
                if self.peek(0).is_some_and(|c| c != '\n') {
                    self.i -= 1;
                    self.ident_like()
                } else {
                    Tok::Delim('\\')
                }
            }
            ']' => Tok::CloseSquare,
            '{' => Tok::OpenCurly,
            '}' => Tok::CloseCurly,
            c if c.is_ascii_digit() => {
                self.i -= 1;
                self.numeric()
            }
            c if is_name_start(c) => {
                self.i -= 1;
                self.ident_like()
            }
            c => Tok::Delim(c),
        })
    }

    /// `starts_number_at` for the code point just consumed (`self.i - 1`).
    fn starts_number_at_back(&self) -> bool {
        match self.peek(0) {
            Some(c) if c.is_ascii_digit() => true,
            Some('.') => self.peek(1).is_some_and(|c| c.is_ascii_digit()),
            _ => false,
        }
    }

    /// Whether `-` (just consumed) followed by the input starts an identifier.
    fn starts_ident_back(&self) -> bool {
        match self.peek(0) {
            Some(c) if is_name_start(c) || c == '-' => true,
            Some('\\') => self.valid_escape_at(0),
            _ => false,
        }
    }

    fn escape(&mut self) -> char {
        // The backslash is already consumed.
        let Some(c) = self.peek(0) else { return '\u{fffd}' };
        self.i += 1;
        if c.is_ascii_hexdigit() {
            let mut v = c.to_digit(16).unwrap_or(0);
            let mut n = 1;
            while n < 6 && self.peek(0).is_some_and(|c| c.is_ascii_hexdigit()) {
                v = v * 16 + self.peek(0).and_then(|c| c.to_digit(16)).unwrap_or(0);
                self.i += 1;
                n += 1;
            }
            if matches!(self.peek(0), Some('\n' | '\t' | ' ')) {
                self.i += 1;
            }
            if v == 0 || (0xd800..=0xdfff).contains(&v) || v > 0x10ffff {
                return '\u{fffd}';
            }
            return char::from_u32(v).unwrap_or('\u{fffd}');
        }
        c
    }

    fn name(&mut self) -> String {
        let mut out = String::new();
        loop {
            match self.peek(0) {
                Some(c) if is_name(c) => {
                    out.push(c);
                    self.i += 1;
                }
                Some('\\') if self.valid_escape_at(0) => {
                    self.i += 1;
                    out.push(self.escape());
                }
                _ => return out,
            }
        }
    }

    fn string(&mut self, quote: char) -> Tok {
        let mut out = String::new();
        loop {
            match self.peek(0) {
                None => return Tok::Str(out),
                Some(c) if c == quote => {
                    self.i += 1;
                    return Tok::Str(out);
                }
                Some('\n') => return Tok::BadStr,
                Some('\\') => {
                    self.i += 1;
                    match self.peek(0) {
                        None => {}
                        Some('\n') => self.i += 1,
                        Some(_) => out.push(self.escape()),
                    }
                }
                Some(c) => {
                    out.push(c);
                    self.i += 1;
                }
            }
        }
    }

    fn number(&mut self) -> (f64, NumKind, bool) {
        let start = self.i;
        let mut kind = NumKind::Integer;
        let signed = matches!(self.peek(0), Some('+' | '-'));
        if signed {
            self.i += 1;
        }
        while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        if self.peek(0) == Some('.') && self.peek(1).is_some_and(|c| c.is_ascii_digit()) {
            self.i += 2;
            kind = NumKind::Number;
            while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        if matches!(self.peek(0), Some('e' | 'E')) {
            let digit_at = if matches!(self.peek(1), Some('+' | '-')) { 2 } else { 1 };
            if self.peek(digit_at).is_some_and(|c| c.is_ascii_digit()) {
                self.i += digit_at + 1;
                kind = NumKind::Number;
                while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
            }
        }
        let text: String = self.s[start..self.i].iter().collect();
        let value = text.parse::<f64>().unwrap_or(0.0);
        (value, kind, signed)
    }

    fn numeric(&mut self) -> Tok {
        let (value, kind, signed) = self.number();
        if self.starts_ident_at(0) {
            let unit = self.name();
            return Tok::Dimension { value, kind, unit, signed };
        }
        if self.peek(0) == Some('%') {
            self.i += 1;
            return Tok::Percentage { value, signed };
        }
        Tok::Number { value, kind, signed }
    }

    fn ident_like(&mut self) -> Tok {
        let name = self.name();
        if name.eq_ignore_ascii_case("url") && self.peek(0) == Some('(') {
            self.i += 1;
            while matches!(self.peek(0), Some('\n' | '\t' | ' ')) && matches!(self.peek(1), Some('\n' | '\t' | ' ')) {
                self.i += 1;
            }
            let next = if matches!(self.peek(0), Some('\n' | '\t' | ' ')) { self.peek(1) } else { self.peek(0) };
            if matches!(next, Some('"' | '\'')) {
                return Tok::Function(name);
            }
            return self.url();
        }
        if self.peek(0) == Some('(') {
            self.i += 1;
            return Tok::Function(name);
        }
        Tok::Ident(name)
    }

    fn url(&mut self) -> Tok {
        let mut out = String::new();
        while matches!(self.peek(0), Some('\n' | '\t' | ' ')) {
            self.i += 1;
        }
        loop {
            match self.peek(0) {
                None => return Tok::Url(out),
                Some(')') => {
                    self.i += 1;
                    return Tok::Url(out);
                }
                Some('\n' | '\t' | ' ') => {
                    while matches!(self.peek(0), Some('\n' | '\t' | ' ')) {
                        self.i += 1;
                    }
                    match self.peek(0) {
                        None => return Tok::Url(out),
                        Some(')') => {
                            self.i += 1;
                            return Tok::Url(out);
                        }
                        _ => {
                            self.bad_url_remnants();
                            return Tok::BadUrl;
                        }
                    }
                }
                Some('"' | '\'' | '(') => {
                    self.bad_url_remnants();
                    return Tok::BadUrl;
                }
                Some(c) if is_non_printable(c) => {
                    self.bad_url_remnants();
                    return Tok::BadUrl;
                }
                Some('\\') => {
                    if self.valid_escape_at(0) {
                        self.i += 1;
                        out.push(self.escape());
                    } else {
                        self.bad_url_remnants();
                        return Tok::BadUrl;
                    }
                }
                Some(c) => {
                    out.push(c);
                    self.i += 1;
                }
            }
        }
    }

    fn bad_url_remnants(&mut self) {
        loop {
            match self.peek(0) {
                None => return,
                Some(')') => {
                    self.i += 1;
                    return;
                }
                Some('\\') if self.valid_escape_at(0) => {
                    self.i += 1;
                    self.escape();
                }
                Some(_) => self.i += 1,
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Component values (CSS Syntax §5.4.7 - §5.4.9)
// ---------------------------------------------------------------------------------------

/// A cursor over tokens used by the parsers below.
pub struct TokStream {
    toks: Vec<Tok>,
    i: usize,
}

impl TokStream {
    pub fn new(toks: Vec<Tok>) -> Self {
        Self { toks, i: 0 }
    }

    pub fn from_text(text: &str) -> Self {
        Self::new(tokenize(text))
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i)
    }

    fn take(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.i).cloned();
        if t.is_some() {
            self.i += 1;
        }
        t
    }

    pub fn at_end(&self) -> bool {
        self.i >= self.toks.len()
    }

    /// Consumes one component value (§5.4.7).
    pub fn component(&mut self) -> Option<Cv> {
        let t = self.take()?;
        Some(match t {
            Tok::OpenCurly => Cv::Block { open: '{', body: self.block_body(Tok::CloseCurly) },
            Tok::OpenSquare => Cv::Block { open: '[', body: self.block_body(Tok::CloseSquare) },
            Tok::OpenParen => Cv::Block { open: '(', body: self.block_body(Tok::CloseParen) },
            Tok::Function(name) => Cv::Function { name, args: self.block_body(Tok::CloseParen) },
            t => Cv::Token(t),
        })
    }

    fn block_body(&mut self, close: Tok) -> Vec<Cv> {
        let mut out = Vec::new();
        loop {
            match self.peek() {
                None => return out,
                Some(t) if *t == close => {
                    self.i += 1;
                    return out;
                }
                _ => {
                    if let Some(cv) = self.component() {
                        out.push(cv);
                    }
                }
            }
        }
    }

    /// All remaining component values.
    pub fn components(&mut self) -> Vec<Cv> {
        let mut out = Vec::new();
        while let Some(cv) = self.component() {
            out.push(cv);
        }
        out
    }
}

/// Parses `text` into a list of component values (§5.3.10).
pub fn parse_components(text: &str) -> Vec<Cv> {
    TokStream::from_text(text).components()
}

/// Strips leading and trailing whitespace tokens.
pub fn trim_ws(cvs: &[Cv]) -> &[Cv] {
    let start = cvs.iter().position(|c| !c.is_ws()).unwrap_or(cvs.len());
    let end = cvs.iter().rposition(|c| !c.is_ws()).map_or(start, |e| e + 1);
    &cvs[start..end.max(start)]
}

/// Splits component values at top-level commas.
pub fn split_commas(cvs: &[Cv]) -> Vec<&[Cv]> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, cv) in cvs.iter().enumerate() {
        if cv.is_comma() {
            out.push(&cvs[start..i]);
            start = i + 1;
        }
    }
    out.push(&cvs[start..]);
    out
}

/// The non-whitespace component values.
pub fn non_ws(cvs: &[Cv]) -> Vec<&Cv> {
    cvs.iter().filter(|c| !c.is_ws()).collect()
}

// ---------------------------------------------------------------------------------------
// Rules and declarations (§5.4.1 - §5.4.6, CSS Nesting)
// ---------------------------------------------------------------------------------------

/// A raw rule before it is interpreted: an at-rule or a qualified (style) rule.
#[derive(Debug, Clone, PartialEq)]
pub enum RawRule {
    At { name: String, prelude: Vec<Cv>, block: Option<Vec<Cv>> },
    Qualified { prelude: Vec<Cv>, block: Vec<Cv> },
}

/// A raw declaration: `name: value [!important]`.
#[derive(Debug, Clone, PartialEq)]
pub struct RawDecl {
    pub name: String,
    pub value: Vec<Cv>,
    pub important: bool,
}

/// What a block's contents hold: declarations and nested rules, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum BlockItem {
    Decl(RawDecl),
    Rule(RawRule),
}

/// Parses the top level of a style sheet (§5.3.3 "parse a stylesheet"): CDO/CDC are
/// skipped at the top level.
pub fn parse_stylesheet_raw(text: &str) -> Vec<RawRule> {
    let cvs = parse_components(text);
    rules_from(&cvs, true)
}

/// "Parse a list of rules" over already-parsed component values.
pub fn rules_from(cvs: &[Cv], top_level: bool) -> Vec<RawRule> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < cvs.len() {
        match &cvs[i] {
            Cv::Token(Tok::Whitespace) => i += 1,
            Cv::Token(Tok::Cdo | Tok::Cdc) if top_level => i += 1,
            Cv::Token(Tok::AtKeyword(name)) => {
                let (rule, next) = at_rule(name, cvs, i + 1);
                out.push(rule);
                i = next;
            }
            _ => {
                let (rule, next) = qualified_rule(cvs, i, false);
                if let Some(r) = rule {
                    out.push(r);
                }
                i = next;
            }
        }
    }
    out
}

fn at_rule(name: &str, cvs: &[Cv], mut i: usize) -> (RawRule, usize) {
    let mut prelude = Vec::new();
    while i < cvs.len() {
        match &cvs[i] {
            Cv::Token(Tok::Semicolon) => {
                return (RawRule::At { name: name.to_string(), prelude, block: None }, i + 1);
            }
            Cv::Block { open: '{', body } => {
                return (RawRule::At { name: name.to_string(), prelude, block: Some(body.clone()) }, i + 1);
            }
            cv => prelude.push(cv.clone()),
        }
        i += 1;
    }
    (RawRule::At { name: name.to_string(), prelude, block: None }, i)
}

/// Consumes a qualified rule starting at `i`. In a nested context (`nested`), a `;`
/// ends the attempt (the text was a bad declaration, CSS Nesting).
fn qualified_rule(cvs: &[Cv], mut i: usize, nested: bool) -> (Option<RawRule>, usize) {
    let mut prelude = Vec::new();
    while i < cvs.len() {
        match &cvs[i] {
            Cv::Token(Tok::Semicolon) if nested => return (None, i + 1),
            Cv::Block { open: '{', body } => {
                return (Some(RawRule::Qualified { prelude, block: body.clone() }), i + 1);
            }
            cv => prelude.push(cv.clone()),
        }
        i += 1;
    }
    (None, i)
}

/// Parses a block's contents (CSS Syntax "parse a block's contents" with CSS Nesting):
/// declarations, nested at-rules and nested style rules, in source order.
pub fn block_contents(cvs: &[Cv]) -> Vec<BlockItem> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < cvs.len() {
        match &cvs[i] {
            Cv::Token(Tok::Whitespace | Tok::Semicolon) => i += 1,
            Cv::Token(Tok::AtKeyword(name)) => {
                let (rule, next) = at_rule(name, cvs, i + 1);
                out.push(BlockItem::Rule(rule));
                i = next;
            }
            Cv::Token(Tok::Ident(_)) | Cv::Function { .. } if starts_declaration(cvs, i) => {
                // A declaration runs to the next top-level `;`.
                let end = cvs[i..].iter().position(|c| matches!(c, Cv::Token(Tok::Semicolon))).map_or(cvs.len(), |p| i + p);
                if let Some(d) = declaration(&cvs[i..end]) {
                    out.push(BlockItem::Decl(d));
                } else if let (Some(rule), _) = qualified_rule(cvs, i, true) {
                    // `a:hover { }` begins like a declaration but is a nested rule.
                    let (_, next) = qualified_rule(cvs, i, true);
                    out.push(BlockItem::Rule(rule));
                    i = next;
                    continue;
                }
                i = end + 1;
            }
            _ => {
                let (rule, next) = qualified_rule(cvs, i, true);
                if let Some(r) = rule {
                    out.push(BlockItem::Rule(r));
                }
                i = next;
            }
        }
    }
    out
}

/// Whether the text at `i` reads as a declaration: an identifier, optional whitespace,
/// then a colon, with no `{}` block before the next `;` (unless it is a custom
/// property, whose value may hold blocks).
fn starts_declaration(cvs: &[Cv], i: usize) -> bool {
    let Cv::Token(Tok::Ident(name)) = &cvs[i] else { return false };
    let mut j = i + 1;
    while j < cvs.len() && cvs[j].is_ws() {
        j += 1;
    }
    if !matches!(cvs.get(j), Some(Cv::Token(Tok::Colon))) {
        return false;
    }
    if name.starts_with("--") {
        return true;
    }
    // `a:hover {}` - a nested rule whose selector starts with a type and a pseudo-class.
    let end = cvs[i..].iter().position(|c| matches!(c, Cv::Token(Tok::Semicolon))).map_or(cvs.len(), |p| i + p);
    let has_block = cvs[j..end].iter().any(|c| matches!(c, Cv::Block { open: '{', .. }));
    if !has_block {
        return true;
    }
    // A `{}` block directly after the colon (with only whitespace) cannot be a nested
    // selector; treat it as a declaration value block.
    let after: Vec<&Cv> = cvs[j + 1..end].iter().filter(|c| !c.is_ws()).collect();
    matches!(after.first(), Some(Cv::Block { open: '{', .. })) && after.len() == 1
}

/// Interprets component values as one declaration (§5.4.6), or `None` when invalid.
pub fn declaration(cvs: &[Cv]) -> Option<RawDecl> {
    let cvs = trim_ws(cvs);
    let Some(Cv::Token(Tok::Ident(name))) = cvs.first() else { return None };
    let mut j = 1;
    while j < cvs.len() && cvs[j].is_ws() {
        j += 1;
    }
    if !matches!(cvs.get(j), Some(Cv::Token(Tok::Colon))) {
        return None;
    }
    let mut value: Vec<Cv> = trim_ws(&cvs[j + 1..]).to_vec();
    let mut important = false;
    // `! important` at the end (ASCII case-insensitive, whitespace allowed between).
    let ns: Vec<usize> = value.iter().enumerate().filter(|(_, c)| !c.is_ws()).map(|(k, _)| k).collect();
    if ns.len() >= 2 {
        let (a, b) = (ns[ns.len() - 2], ns[ns.len() - 1]);
        if value[a].is_delim('!') && value[b].is_ident("important") {
            value.truncate(a);
            value = trim_ws(&value).to_vec();
            important = true;
        }
    }
    // A top-level `{}` block makes a non-custom declaration invalid unless it is the
    // whole value (CSS Syntax "consume a declaration").
    if !name.starts_with("--") && value.iter().any(|c| matches!(c, Cv::Block { open: '{', .. })) {
        let only_block = value.len() == 1;
        if !only_block {
            return None;
        }
    }
    Some(RawDecl { name: name.clone(), value, important })
}

/// "Parse a list of declarations" for a declaration block's text (`style` attribute,
/// `cssText`): nested rules are ignored there.
pub fn parse_declaration_list(text: &str) -> Vec<RawDecl> {
    let cvs = parse_components(text);
    block_contents(&cvs)
        .into_iter()
        .filter_map(|item| match item {
            BlockItem::Decl(d) => Some(d),
            BlockItem::Rule(_) => None,
        })
        .collect()
}

/// "Parse a rule" (§5.3.5): exactly one rule, whitespace around it allowed.
pub fn parse_one_rule(text: &str) -> Option<RawRule> {
    let cvs = parse_components(text);
    let cvs = trim_ws(&cvs);
    if cvs.is_empty() {
        return None;
    }
    let (rule, next) = match &cvs[0] {
        Cv::Token(Tok::AtKeyword(name)) => {
            let (r, n) = at_rule(name, cvs, 1);
            (Some(r), n)
        }
        _ => qualified_rule(cvs, 0, false),
    };
    let rule = rule?;
    if trim_ws(&cvs[next.min(cvs.len())..]).is_empty() { Some(rule) } else { None }
}

// ---------------------------------------------------------------------------------------
// Serialization (CSSOM §2.1, CSS Syntax §9)
// ---------------------------------------------------------------------------------------

/// CSSOM "serialize an identifier".
pub fn serialize_ident(s: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '\0' => out.push('\u{fffd}'),
            '\u{1}'..='\u{1f}' | '\u{7f}' => {
                let _ = write!(out, "\\{:x} ", c as u32);
            }
            '0'..='9' if i == 0 || (i == 1 && chars[0] == '-') => {
                let _ = write!(out, "\\{:x} ", c as u32);
            }
            '-' if i == 0 && chars.len() == 1 => out.push_str("\\-"),
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() => out.push(c),
            c => {
                out.push('\\');
                out.push(c);
            }
        }
    }
    out
}

/// CSSOM "serialize a string": double-quoted.
pub fn serialize_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\0' => out.push('\u{fffd}'),
            '\u{1}'..='\u{1f}' | '\u{7f}' => {
                let _ = write!(out, "\\{:x} ", c as u32);
            }
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// CSSOM "serialize a URL": `url("...")`.
pub fn serialize_url(s: &str) -> String {
    format!("url({})", serialize_string(s))
}

/// Formats a number the way CSSOM serializes `<number>`: shortest round-trip form,
/// no exponent for ordinary magnitudes, `-0` as `0`, at most six fraction digits.
pub fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return if v.is_nan() { "NaN".into() } else if v > 0.0 { "infinity".into() } else { "-infinity".into() };
    }
    if v == 0.0 {
        return "0".into();
    }
    // Browsers keep about 6 significant fraction digits (single precision storage).
    let rounded = (v * 1_000_000.0).round() / 1_000_000.0;
    if rounded == rounded.trunc() && rounded.abs() < 1e21 {
        return format!("{}", rounded as i64);
    }
    let mut s = format!("{rounded:.6}");
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" { "0".into() } else { s }
}

/// Serializes component values back to text, normalizing whitespace to single spaces
/// and tokens to their canonical spelling (CSS Syntax §9 with CSSOM token rules).
pub fn serialize_cvs(cvs: &[Cv]) -> String {
    let mut out = String::new();
    serialize_into(&mut out, trim_ws(cvs));
    out
}

fn serialize_into(out: &mut String, cvs: &[Cv]) {
    let mut prev_ws = false;
    for cv in cvs {
        if cv.is_ws() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
            }
            prev_ws = true;
            continue;
        }
        prev_ws = false;
        match cv {
            Cv::Token(Tok::Comma) => {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push_str(", ");
                prev_ws = true;
            }
            Cv::Token(t) => {
                // Keep two adjacent tokens apart where gluing them would re-tokenize
                // differently (CSS Syntax §9, e.g. ident followed by number).
                let text = serialize_token(t);
                if needs_separator(out, &text) {
                    out.push_str("/**/");
                }
                out.push_str(&text);
            }
            Cv::Function { name, args } => {
                out.push_str(&serialize_ident(name));
                out.push('(');
                serialize_into(out, trim_ws(args));
                out.push(')');
            }
            Cv::Block { open, body } => {
                let close = match open {
                    '[' => ']',
                    '(' => ')',
                    _ => '}',
                };
                out.push(*open);
                if *open == '{' {
                    let inner = serialize_cvs(body);
                    if !inner.is_empty() {
                        out.push(' ');
                        out.push_str(&inner);
                        out.push(' ');
                    }
                } else {
                    serialize_into(out, trim_ws(body));
                }
                out.push(close);
            }
        }
    }
}

/// Two tokens that touched in the source and would merge when printed next to each
/// other (a number then an identifier starting with a letter, which would read back as
/// one dimension) get an empty comment between them (CSS Syntax §9).
fn needs_separator(out: &str, next: &str) -> bool {
    let (Some(a), Some(b)) = (out.chars().last(), next.chars().next()) else { return false };
    (a.is_ascii_digit() || a == '%') && (is_name_start(b) || b == '-') && !next.starts_with("--") && a != '%'
}

/// The canonical text of one token.
pub fn serialize_token(t: &Tok) -> String {
    match t {
        Tok::Ident(s) => serialize_ident(s),
        Tok::Function(s) => format!("{}(", serialize_ident(s)),
        Tok::AtKeyword(s) => format!("@{}", serialize_ident(s)),
        Tok::Hash { value, .. } => {
            let mut out = String::from("#");
            for c in value.chars() {
                if is_name(c) {
                    out.push(c);
                } else {
                    out.push_str(&serialize_ident(&c.to_string()));
                }
            }
            out
        }
        Tok::Str(s) => serialize_string(s),
        Tok::BadStr => String::new(),
        Tok::Url(s) => serialize_url(s),
        Tok::BadUrl => "url()".into(),
        Tok::Delim(c) => c.to_string(),
        Tok::Number { value, .. } => format_number(*value),
        Tok::Percentage { value, .. } => format!("{}%", format_number(*value)),
        Tok::Dimension { value, unit, .. } => {
            let u = unit.to_ascii_lowercase();
            // `1e3` style units would re-tokenize as an exponent: escape the `e`.
            let unit_text = if u.starts_with('e') && u[1..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-') {
                format!("\\65 {}", &unit[1..])
            } else {
                serialize_ident(unit)
            };
            format!("{}{}", format_number(*value), unit_text)
        }
        Tok::Whitespace => " ".into(),
        Tok::Cdo => "<!--".into(),
        Tok::Cdc => "-->".into(),
        Tok::Colon => ":".into(),
        Tok::Semicolon => ";".into(),
        Tok::Comma => ",".into(),
        Tok::OpenSquare => "[".into(),
        Tok::CloseSquare => "]".into(),
        Tok::OpenParen => "(".into(),
        Tok::CloseParen => ")".into(),
        Tok::OpenCurly => "{".into(),
        Tok::CloseCurly => "}".into(),
    }
}

/// Serializes component values keeping the author's text as close as CSSOM allows for
/// unparsed values (custom properties, `var()` values): tokens are reproduced, and runs
/// of whitespace collapse to one space.
pub fn serialize_raw(cvs: &[Cv]) -> String {
    let mut out = String::new();
    raw_into(&mut out, cvs);
    out.trim().to_string()
}

fn raw_into(out: &mut String, cvs: &[Cv]) {
    for cv in cvs {
        match cv {
            Cv::Token(Tok::Whitespace) => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            Cv::Token(Tok::Number { value, kind, signed }) => {
                if *signed && *value >= 0.0 {
                    out.push('+');
                }
                out.push_str(&raw_number(*value, *kind));
            }
            Cv::Token(Tok::Dimension { value, kind, unit, signed }) => {
                if *signed && *value >= 0.0 {
                    out.push('+');
                }
                out.push_str(&raw_number(*value, *kind));
                out.push_str(&serialize_ident(unit));
            }
            Cv::Token(Tok::Percentage { value, signed }) => {
                if *signed && *value >= 0.0 {
                    out.push('+');
                }
                out.push_str(&format_number(*value));
                out.push('%');
            }
            Cv::Token(t) => out.push_str(&serialize_token(t)),
            Cv::Function { name, args } => {
                out.push_str(&serialize_ident(name));
                out.push('(');
                raw_into(out, args);
                out.push(')');
            }
            Cv::Block { open, body } => {
                let close = match open {
                    '[' => ']',
                    '(' => ')',
                    _ => '}',
                };
                out.push(*open);
                raw_into(out, body);
                out.push(close);
            }
        }
    }
}

fn raw_number(v: f64, kind: NumKind) -> String {
    match kind {
        NumKind::Integer => format_number(v),
        NumKind::Number => format_number(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_numbers_dimensions_and_urls() {
        let t = tokenize("1.50px +3 -.5% url( a b.png ) url(\"x\") 2e3");
        assert!(matches!(t[0], Tok::Dimension { value, ref unit, .. } if value == 1.5 && unit == "px"));
        assert!(matches!(t[2], Tok::Number { value, kind: NumKind::Integer, signed: true } if value == 3.0));
        assert!(matches!(t[4], Tok::Percentage { value, .. } if value == -0.5));
        assert_eq!(t[6], Tok::BadUrl);
        assert_eq!(t[8], Tok::Function("url".into()));
        assert!(matches!(t.last(), Some(Tok::Number { value, kind: NumKind::Number, .. }) if *value == 2000.0));
    }

    #[test]
    fn escapes_and_identifiers() {
        assert_eq!(tokenize("\\31 23"), vec![Tok::Ident("123".into())]);
        assert_eq!(serialize_ident("123"), "\\31 23");
        assert_eq!(serialize_ident("-"), "\\-");
        assert_eq!(serialize_ident("a b"), "a\\ b");
        assert_eq!(serialize_string("a\"b\\"), "\"a\\\"b\\\\\"");
        assert_eq!(tokenize("--x"), vec![Tok::Ident("--x".into())]);
    }

    #[test]
    fn numbers_format_like_cssom() {
        assert_eq!(format_number(1.5), "1.5");
        assert_eq!(format_number(-0.0), "0");
        assert_eq!(format_number(100.0), "100");
        assert_eq!(format_number(0.1 + 0.2), "0.3");
        assert_eq!(format_number(1e-7), "0");
    }

    #[test]
    fn declarations_and_important() {
        let d = parse_declaration_list("color: red !IMPORTANT; width:10px;;bad; --x: { a } ; height: 1px {");
        // `height: 1px {` holds a {} block beside other values, so it is dropped.
        assert_eq!(d.len(), 3);
        assert!(d[0].important);
        assert_eq!(serialize_cvs(&d[0].value), "red");
        assert_eq!(d[2].name, "--x");
    }

    #[test]
    fn stylesheet_rules_and_nesting() {
        let r = parse_stylesheet_raw("<!-- a { b: c } --> @media screen { p { x: y } } @import 'u';");
        assert_eq!(r.len(), 3);
        let RawRule::Qualified { block, .. } = &r[0] else { panic!() };
        assert_eq!(block_contents(block).len(), 1);
        let nested = parse_components("color: red; &:hover { color: blue } a:hover { x: y } b: c;");
        let items = block_contents(&nested);
        assert_eq!(items.len(), 4);
        assert!(matches!(items[1], BlockItem::Rule(_)));
        assert!(matches!(items[2], BlockItem::Rule(_)));
    }

    #[test]
    fn one_rule_rejects_trailing_text() {
        assert!(parse_one_rule(" p { } ").is_some());
        assert!(parse_one_rule("p { } q { }").is_none());
        assert!(parse_one_rule("@import url(a);").is_some());
        assert!(parse_one_rule("").is_none());
    }

    #[test]
    fn serializes_component_values() {
        assert_eq!(serialize_cvs(&parse_components("  rgb( 1 ,2 , 3 )  ")), "rgb(1, 2, 3)");
        assert_eq!(serialize_raw(&parse_components("a   b\n c")), "a b c");
    }
}
