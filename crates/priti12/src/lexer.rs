//! The lexer: source text to tokens.
//!
//! A `/` is always lexed as division; when the parser is at the start of an
//! expression it calls [`Lexer::rescan_regex`]. Likewise a `}` that closes a template
//! substitution is rescanned with [`Lexer::rescan_template_continuation`].

use crate::span::Span;
use crate::token::{Punct, Token, TokenKind};

#[derive(Debug, Clone, PartialEq)]
pub struct LexError {
    pub message: String,
    pub span: Span,
}

impl std::fmt::Display for LexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SyntaxError: {} (line {})", self.message, self.span.line)
    }
}

impl std::error::Error for LexError {}

/// A saved lexer position, for the parser's backtracking.
#[derive(Debug, Clone, Copy)]
pub struct LexState {
    pos: usize,
    line: u32,
    line_start: usize,
    line_has_token: bool,
}

pub struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    line: u32,
    /// Byte offset where the current line begins (for column numbers).
    line_start: usize,
    /// Whether a token has been produced on the current line (for `-->` comments).
    line_has_token: bool,
    /// Module code: HTML-like comments are not recognised.
    module: bool,
    /// One shared copy of each identifier's text (see `crate::name`).
    names: crate::name::NameTable,
}

pub(crate) fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\u{000B}' | '\u{000C}' | ' ' | '\u{00A0}' | '\u{FEFF}' | '\u{1680}'
            | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

/// ID_Start plus `$` and `_`, from the Unicode tables (Other_ID_Start included).
pub(crate) fn is_id_start(c: char) -> bool {
    c.is_ascii_alphabetic()
        || c == '$'
        || c == '_'
        || (!c.is_ascii() && crate::regexp::charset::is_id_start(c as u32))
}

/// ID_Continue plus `$`, ZWNJ and ZWJ, from the Unicode tables.
pub(crate) fn is_id_continue(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c == '$'
        || c == '_'
        || c == '\u{200C}'
        || c == '\u{200D}'
        || (!c.is_ascii() && crate::regexp::charset::is_id_continue(c as u32))
}


impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Self {
        let mut lx = Self {
            src,
            pos: 0,
            line: 1,
            line_start: 0,
            line_has_token: false,
            module: false,
            names: crate::name::NameTable::default(),
        };
        // A `#!` hashbang line at the very start is a comment.
        if src.starts_with("#!") {
            while let Some(c) = lx.peek() {
                if is_line_terminator(c) {
                    break;
                }
                lx.bump();
            }
        }
        lx
    }

    pub fn set_module(&mut self, module: bool) {
        self.module = module;
    }

    pub fn source(&self) -> &'a str {
        self.src
    }

    /// 1-based column of byte offset `at` on the current line.
    #[inline]
    fn col_of(&self, at: usize) -> u32 {
        (at.saturating_sub(self.line_start) + 1) as u32
    }

    /// Byte offset of the next unread character.
    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn state(&self) -> LexState {
        LexState {
            pos: self.pos,
            line: self.line,
            line_start: self.line_start,
            line_has_token: self.line_has_token,
        }
    }

    pub fn restore(&mut self, state: LexState) {
        self.pos = state.pos;
        self.line = state.line;
        self.line_start = state.line_start;
        self.line_has_token = state.line_has_token;
    }

    #[inline]
    fn peek(&self) -> Option<char> {
        let b = *self.src.as_bytes().get(self.pos)?;
        if b < 0x80 {
            Some(b as char)
        } else {
            self.src[self.pos..].chars().next()
        }
    }

    #[inline]
    fn peek_byte(&self) -> u8 {
        self.src.as_bytes().get(self.pos).copied().unwrap_or(0)
    }

    #[inline]
    fn byte_at(&self, n: usize) -> u8 {
        self.src.as_bytes().get(self.pos + n).copied().unwrap_or(0)
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    #[inline]
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn error(&self, start: usize, message: impl Into<String>) -> LexError {
        LexError {
            message: message.into(),
            span: Span::new(start, self.pos, self.line, self.col_of(start)),
        }
    }

    /// Consumes one line terminator (CR LF counts as one) and bumps the line count.
    fn eat_newline(&mut self, c: char) {
        self.bump();
        if c == '\r' {
            self.eat('\n');
        }
        self.line += 1;
        self.line_start = self.pos;
        self.line_has_token = false;
    }

    /// Skips whitespace and comments. Returns whether a line terminator was crossed.
    fn skip_trivia(&mut self) -> Result<bool, LexError> {
        let mut newline = false;
        loop {
            let b = self.peek_byte();
            if b == b' ' || b == b'\t' {
                self.pos += 1;
                continue;
            }
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
                break;
            }
            let Some(c) = self.peek() else { break };
            if is_line_terminator(c) {
                self.eat_newline(c);
                newline = true;
            } else if is_whitespace(c) {
                self.bump();
            } else if b != b'/' && b != b'<' && b != b'-' {
                break;
            } else if self.rest().starts_with("//") {
                self.skip_line_comment();
            } else if self.rest().starts_with("/*") {
                let start = self.pos;
                self.pos += 2;
                loop {
                    match self.peek() {
                        None => return Err(self.error(start, "unterminated comment")),
                        Some('*') if self.peek_at(1) == Some('/') => {
                            self.pos += 2;
                            break;
                        }
                        Some(c) if is_line_terminator(c) => {
                            self.eat_newline(c);
                            newline = true;
                        }
                        Some(_) => {
                            self.bump();
                        }
                    }
                }
            } else if !self.module && self.rest().starts_with("<!--") {
                // Annex B: HTML open comment.
                self.skip_line_comment();
            } else if !self.module
                && (newline || !self.line_has_token)
                && self.rest().starts_with("-->")
            {
                // Annex B: HTML close comment at the start of a line.
                self.skip_line_comment();
            } else {
                break;
            }
        }
        Ok(newline)
    }

    fn skip_line_comment(&mut self) {
        while let Some(c) = self.peek() {
            if is_line_terminator(c) {
                break;
            }
            self.bump();
        }
    }

    /// Produces the next token.
    pub fn next_token(&mut self) -> Result<Token, LexError> {
        let newline_before = self.skip_trivia()?;
        let start = self.pos;
        let line = self.line;
        let col = self.col_of(start);
        let kind = match self.peek() {
            None => TokenKind::Eof,
            Some(c) => self.scan_token(c, start)?,
        };
        self.line_has_token = true;
        Ok(Token {
            kind,
            span: Span::new(start, self.pos, line, col),
            newline_before,
        })
    }

    fn scan_token(&mut self, c: char, start: usize) -> Result<TokenKind, LexError> {
        if is_id_start(c) || c == '\\' {
            // Fast path: a plain ASCII identifier, looked up as a slice of the source.
            let bytes = self.src.as_bytes();
            let mut end = self.pos;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'$') {
                end += 1;
            }
            let next = bytes.get(end).copied().unwrap_or(0);
            if end > self.pos && next != b'\\' && next < 0x80 {
                let name = self.names.intern(&self.src[self.pos..end]);
                self.pos = end;
                return Ok(TokenKind::Ident { name, escaped: false });
            }
            let (name, escaped) = self.scan_ident_name(start)?;
            return Ok(TokenKind::Ident { name: self.names.intern(&name), escaped });
        }
        if c.is_ascii_digit() || (c == '.' && self.peek_at(1).is_some_and(|d| d.is_ascii_digit())) {
            return self.scan_number(start);
        }
        match c {
            '"' | '\'' => self.scan_string(c, start),
            '`' => {
                self.bump();
                self.scan_template_part(start)
            }
            '#' => {
                self.bump();
                if !self.peek().is_some_and(|c| is_id_start(c) || c == '\\') {
                    return Err(self.error(start, "invalid character '#'"));
                }
                let (name, _) = self.scan_ident_name(start)?;
                Ok(TokenKind::PrivateName(name))
            }
            _ => self.scan_punct(start),
        }
    }

    fn scan_ident_name(&mut self, start: usize) -> Result<(String, bool), LexError> {
        // Fast path: a plain ASCII identifier is a slice of the source.
        let bytes = self.src.as_bytes();
        let mut end = self.pos;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'$') {
            end += 1;
        }
        let next = bytes.get(end).copied().unwrap_or(0);
        if end > self.pos && next != b'\\' && next < 0x80 {
            let name = self.src[self.pos..end].to_string();
            self.pos = end;
            return Ok((name, false));
        }
        let mut name = String::new();
        let mut escaped = false;
        let mut first = true;
        while let Some(c) = self.peek() {
            let ch = if c == '\\' {
                self.bump();
                if !self.eat('u') {
                    return Err(self.error(start, "invalid escape in identifier"));
                }
                escaped = true;
                let ch = self.scan_unicode_escape_body(start)?;
                let ok = if first { is_id_start(ch) } else { is_id_continue(ch) };
                if !ok {
                    return Err(self.error(start, "invalid identifier escape"));
                }
                ch
            } else if (first && is_id_start(c)) || (!first && is_id_continue(c)) {
                self.bump();
                c
            } else {
                break;
            };
            name.push(ch);
            first = false;
        }
        Ok((name, escaped))
    }

    /// After `\u`: either `XXXX` or `{X...}`.
    fn scan_unicode_escape_body(&mut self, start: usize) -> Result<char, LexError> {
        let cp = if self.eat('{') {
            let mut v: u32 = 0;
            let mut digits = 0;
            while let Some(d) = self.peek().and_then(|c| c.to_digit(16)) {
                self.bump();
                v = v.saturating_mul(16).saturating_add(d);
                digits += 1;
            }
            if digits == 0 || !self.eat('}') || v > 0x10FFFF {
                return Err(self.error(start, "invalid Unicode escape"));
            }
            v
        } else {
            self.hex_digits(4)
                .ok_or_else(|| self.error(start, "invalid Unicode escape"))?
        };
        char::from_u32(cp).ok_or_else(|| self.error(start, "invalid code point in escape"))
    }

    fn hex_digits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0;
        let save = self.pos;
        for _ in 0..n {
            match self.peek().and_then(|c| c.to_digit(16)) {
                Some(d) => {
                    self.bump();
                    v = v * 16 + d;
                }
                None => {
                    self.pos = save;
                    return None;
                }
            }
        }
        Some(v)
    }

    fn scan_digits(&mut self, radix: u32, start: usize, out: &mut String) -> Result<(), LexError> {
        let mut last_sep = true;
        let mut any = false;
        loop {
            match self.peek() {
                Some('_') => {
                    if last_sep {
                        return Err(self.error(start, "invalid numeric separator"));
                    }
                    self.bump();
                    last_sep = true;
                }
                Some(c) if c.is_digit(radix) => {
                    self.bump();
                    out.push(c);
                    last_sep = false;
                    any = true;
                }
                _ => break,
            }
        }
        if any && last_sep {
            return Err(self.error(start, "numeric separator at end of digits"));
        }
        Ok(())
    }

    fn scan_number(&mut self, start: usize) -> Result<TokenKind, LexError> {
        let first = self.peek().unwrap_or('0');
        if first == '0' {
            let radix = match self.peek_at(1) {
                Some('x' | 'X') => Some(16),
                Some('o' | 'O') => Some(8),
                Some('b' | 'B') => Some(2),
                _ => None,
            };
            if let Some(radix) = radix {
                self.pos += 2;
                let mut digits = String::new();
                self.scan_digits(radix, start, &mut digits)?;
                if digits.is_empty() {
                    return Err(self.error(start, "missing digits after radix prefix"));
                }
                if self.eat('n') {
                    self.check_after_number(start)?;
                    return Ok(TokenKind::BigInt(radix_to_decimal(&digits, radix)));
                }
                self.check_after_number(start)?;
                return Ok(TokenKind::Number(parse_radix(&digits, radix)));
            }
            if self.peek_at(1) == Some('_') {
                return Err(self.error(start, "numeric separators are not allowed after a leading 0"));
            }
            // Legacy octal (`017`) or a decimal with a leading zero (`089`).
            if self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
                let mut digits = String::new();
                while let Some(c) = self.peek().filter(|c| c.is_ascii_digit()) {
                    self.bump();
                    digits.push(c);
                }
                if digits.chars().all(|c| c < '8') {
                    self.check_after_number(start)?;
                    return Ok(TokenKind::Number(parse_radix(&digits, 8)));
                }
                // Non-octal decimal: may continue with a fraction or exponent.
                let mut text = format!("0{digits}");
                self.scan_fraction_and_exponent(start, &mut text)?;
                self.check_after_number(start)?;
                return Ok(TokenKind::Number(text.parse().unwrap_or(f64::NAN)));
            }
        }
        // Fast path: a short plain integer (`0`, `42`, `1000`) is exact in an f64 and needs
        // no text. Fractions, exponents, separators, BigInts and long digit runs go below.
        let bytes = self.src.as_bytes();
        let mut end = self.pos;
        let mut value: u64 = 0;
        while end < bytes.len() && end - self.pos < 15 && bytes[end].is_ascii_digit() {
            value = value * 10 + u64::from(bytes[end] - b'0');
            end += 1;
        }
        let next = bytes.get(end).copied().unwrap_or(0);
        if end > self.pos && !next.is_ascii_digit() && !matches!(next, b'.' | b'e' | b'E' | b'n' | b'_') {
            self.pos = end;
            self.check_after_number(start)?;
            return Ok(TokenKind::Number(value as f64));
        }
        let mut text = String::new();
        self.scan_digits(10, start, &mut text)?;
        let int_only = !matches!(self.peek(), Some('.' | 'e' | 'E'));
        if int_only && self.eat('n') {
            self.check_after_number(start)?;
            let trimmed = text.trim_start_matches('0');
            return Ok(TokenKind::BigInt(if trimmed.is_empty() { "0".into() } else { trimmed.into() }));
        }
        self.scan_fraction_and_exponent(start, &mut text)?;
        self.check_after_number(start)?;
        Ok(TokenKind::Number(text.parse().unwrap_or(f64::NAN)))
    }

    fn scan_fraction_and_exponent(&mut self, start: usize, text: &mut String) -> Result<(), LexError> {
        if self.peek() == Some('.') {
            self.bump();
            text.push('.');
            if self.peek() == Some('_') {
                return Err(self.error(start, "invalid numeric separator"));
            }
            self.scan_digits(10, start, text)?;
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.bump();
            text.push('e');
            if let Some(sign @ ('+' | '-')) = self.peek() {
                self.bump();
                text.push(sign);
            }
            let before = text.len();
            self.scan_digits(10, start, text)?;
            if text.len() == before {
                return Err(self.error(start, "missing exponent digits"));
            }
        }
        if text.starts_with('.') {
            text.insert(0, '0');
        }
        if text.ends_with('.') {
            text.push('0');
        }
        Ok(())
    }

    fn check_after_number(&self, start: usize) -> Result<(), LexError> {
        if self.peek().is_some_and(|c| is_id_start(c) || c.is_ascii_digit() || c == '\\') {
            return Err(self.error(start, "identifier starts immediately after numeric literal"));
        }
        Ok(())
    }

    fn scan_string(&mut self, quote: char, start: usize) -> Result<TokenKind, LexError> {
        self.bump();
        let mut value = String::new();
        let mut high: Option<(usize, u16)> = None;
        let mut legacy_octal = false;
        loop {
            let Some(c) = self.peek() else {
                return Err(self.error(start, "unterminated string literal"));
            };
            if c == quote {
                self.bump();
                break;
            }
            if c == '\n' || c == '\r' {
                return Err(self.error(start, "unterminated string literal"));
            }
            if c == '\\' {
                self.bump();
                match self.scan_escape(start, false)? {
                    Escape::Char(ch) => value.push(ch),
                    Escape::Unit(u) => push_code_unit(&mut value, u, &mut high),
                    Escape::LineContinuation => {}
                    Escape::LegacyOctal(ch) => {
                        legacy_octal = true;
                        value.push(ch);
                    }
                    Escape::Invalid => return Err(self.error(start, "invalid escape sequence")),
                }
                continue;
            }
            self.bump();
            value.push(c);
        }
        Ok(TokenKind::Str { value, legacy_octal })
    }

    /// Scans one escape after the backslash. In templates, octal escapes are invalid.
    fn scan_escape(&mut self, start: usize, template: bool) -> Result<Escape, LexError> {
        let Some(c) = self.peek() else {
            return Err(self.error(start, "unterminated escape"));
        };
        if is_line_terminator(c) {
            self.eat_newline(c);
            return Ok(Escape::LineContinuation);
        }
        self.bump();
        Ok(match c {
            'n' => Escape::Char('\n'),
            't' => Escape::Char('\t'),
            'r' => Escape::Char('\r'),
            'b' => Escape::Char('\u{8}'),
            'f' => Escape::Char('\u{C}'),
            'v' => Escape::Char('\u{B}'),
            '0' if !self.peek().is_some_and(|d| d.is_ascii_digit()) => Escape::Char('\0'),
            '0'..='7' => {
                if template {
                    return Ok(Escape::Invalid);
                }
                // Up to three octal digits, value at most 0o377.
                let mut v = c.to_digit(8).unwrap_or(0);
                let max_len = if c <= '3' { 3 } else { 2 };
                for _ in 1..max_len {
                    match self.peek().and_then(|d| d.to_digit(8)) {
                        Some(d) => {
                            self.bump();
                            v = v * 8 + d;
                        }
                        None => break,
                    }
                }
                Escape::LegacyOctal(char::from_u32(v).unwrap_or('\0'))
            }
            '8' | '9' => {
                if template {
                    return Ok(Escape::Invalid);
                }
                Escape::LegacyOctal(c)
            }
            'x' => match self.hex_digits(2) {
                Some(v) => Escape::Char(char::from_u32(v).unwrap_or('\0')),
                None => Escape::Invalid,
            },
            'u' => {
                if self.peek() == Some('{') {
                    let save = self.pos;
                    match self.scan_unicode_escape_body(start) {
                        Ok(ch) => Escape::Char(ch),
                        Err(_) => {
                            self.pos = save;
                            Escape::Invalid
                        }
                    }
                } else {
                    match self.hex_digits(4) {
                        Some(v) => match char::from_u32(v) {
                            Some(ch) => Escape::Char(ch),
                            None => Escape::Unit(v as u16),
                        },
                        None => Escape::Invalid,
                    }
                }
            }
            other => Escape::Char(other),
        })
    }

    /// Scans a template piece starting just after `` ` `` or `}`.
    fn scan_template_part(&mut self, start: usize) -> Result<TokenKind, LexError> {
        let mut cooked = Some(String::new());
        let mut cooked_high: Option<(usize, u16)> = None;
        let mut raw = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(self.error(start, "unterminated template literal"));
            };
            match c {
                '`' => {
                    self.bump();
                    return Ok(TokenKind::Template { text: Box::new((cooked, raw)), tail: true });
                }
                '$' if self.peek_at(1) == Some('{') => {
                    self.pos += 2;
                    return Ok(TokenKind::Template { text: Box::new((cooked, raw)), tail: false });
                }
                '\\' => {
                    let esc_start = self.pos;
                    self.bump();
                    let esc = self.scan_escape(start, true)?;
                    let text = &self.src[esc_start..self.pos];
                    raw.push_str(&normalize_newlines(text));
                    match esc {
                        Escape::Char(ch) => {
                            if let Some(s) = cooked.as_mut() {
                                s.push(ch)
                            }
                        }
                        Escape::Unit(u) => {
                            if let Some(s) = cooked.as_mut() {
                                push_code_unit(s, u, &mut cooked_high)
                            }
                        }
                        Escape::LineContinuation => {}
                        Escape::LegacyOctal(_) | Escape::Invalid => cooked = None,
                    }
                }
                '\r' => {
                    self.eat_newline(c);
                    raw.push('\n');
                    if let Some(s) = cooked.as_mut() {
                        s.push('\n')
                    }
                }
                c if is_line_terminator(c) => {
                    self.eat_newline(c);
                    raw.push(c);
                    if let Some(s) = cooked.as_mut() {
                        s.push(c)
                    }
                }
                _ => {
                    self.bump();
                    raw.push(c);
                    if let Some(s) = cooked.as_mut() {
                        s.push(c)
                    }
                }
            }
        }
    }

    /// Moves to the start of the token that `span` covers (a span this lexer produced on
    /// the same source), so it is read again from there.
    pub fn seek_to(&mut self, span: Span) {
        self.pos = span.start as usize;
        self.line = span.line;
        self.line_start = (span.start as usize + 1).saturating_sub(span.col as usize);
        self.line_has_token = false;
    }

    /// Re-reads a `}` token as the continuation of a template literal.
    pub fn rescan_template_continuation(&mut self, brace: &Token) -> Result<Token, LexError> {
        self.pos = brace.span.start as usize + 1;
        self.line = brace.span.line;
        self.line_start = (brace.span.start as usize + 1).saturating_sub(brace.span.col as usize);
        let start = brace.span.start as usize;
        let kind = self.scan_template_part(start)?;
        Ok(Token {
            kind,
            span: Span::new(start, self.pos, brace.span.line, brace.span.col),
            newline_before: brace.newline_before,
        })
    }

    /// Re-reads a `/` or `/=` token as a regular expression literal.
    pub fn rescan_regex(&mut self, slash: &Token) -> Result<Token, LexError> {
        let start = slash.span.start as usize;
        self.pos = start + 1;
        self.line = slash.span.line;
        self.line_start = (start + 1).saturating_sub(slash.span.col as usize);
        let mut in_class = false;
        let mut pattern = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(self.error(start, "unterminated regular expression"));
            };
            if is_line_terminator(c) {
                return Err(self.error(start, "unterminated regular expression"));
            }
            self.bump();
            match c {
                '\\' => {
                    pattern.push(c);
                    match self.peek() {
                        Some(n) if !is_line_terminator(n) => {
                            self.bump();
                            pattern.push(n);
                        }
                        _ => return Err(self.error(start, "unterminated regular expression")),
                    }
                    continue;
                }
                '[' => in_class = true,
                ']' => in_class = false,
                '/' if !in_class => break,
                _ => {}
            }
            pattern.push(c);
        }
        let mut flags = String::new();
        while let Some(c) = self.peek().filter(|&c| is_id_continue(c)) {
            self.bump();
            if !"dgimsuyv".contains(c) || flags.contains(c) {
                return Err(self.error(start, format!("invalid regular expression flag '{c}'")));
            }
            flags.push(c);
        }
        Ok(Token {
            kind: TokenKind::RegExp(Box::new((pattern, flags))),
            span: Span::new(start, self.pos, slash.span.line, slash.span.col),
            newline_before: slash.newline_before,
        })
    }

    fn scan_punct(&mut self, start: usize) -> Result<TokenKind, LexError> {
        use Punct::*;
        let (b1, b2, b3) = (self.byte_at(1), self.byte_at(2), self.byte_at(3));
        // Longest match, decided byte by byte.
        let (p, len) = match self.peek_byte() {
            b'{' => (LBrace, 1),
            b'}' => (RBrace, 1),
            b'(' => (LParen, 1),
            b')' => (RParen, 1),
            b'[' => (LBracket, 1),
            b']' => (RBracket, 1),
            b';' => (Semicolon, 1),
            b',' => (Comma, 1),
            b':' => (Colon, 1),
            b'~' => (Tilde, 1),
            b'@' => (At, 1),
            b'.' if b1 == b'.' && b2 == b'.' => (Ellipsis, 3),
            b'.' => (Dot, 1),
            b'=' => match (b1, b2) {
                (b'=', b'=') => (EqEqEq, 3),
                (b'=', _) => (EqEq, 2),
                (b'>', _) => (Arrow, 2),
                _ => (Eq, 1),
            },
            b'!' => match (b1, b2) {
                (b'=', b'=') => (NotEqEq, 3),
                (b'=', _) => (NotEq, 2),
                _ => (Bang, 1),
            },
            b'<' => match (b1, b2) {
                (b'<', b'=') => (ShlEq, 3),
                (b'<', _) => (Shl, 2),
                (b'=', _) => (LtEq, 2),
                _ => (Lt, 1),
            },
            b'>' => match (b1, b2, b3) {
                (b'>', b'>', b'=') => (UShrEq, 4),
                (b'>', b'>', _) => (UShr, 3),
                (b'>', b'=', _) => (ShrEq, 3),
                (b'>', _, _) => (Shr, 2),
                (b'=', _, _) => (GtEq, 2),
                _ => (Gt, 1),
            },
            b'*' => match (b1, b2) {
                (b'*', b'=') => (StarStarEq, 3),
                (b'*', _) => (StarStar, 2),
                (b'=', _) => (StarEq, 2),
                _ => (Star, 1),
            },
            b'&' => match (b1, b2) {
                (b'&', b'=') => (AmpAmpEq, 3),
                (b'&', _) => (AmpAmp, 2),
                (b'=', _) => (AmpEq, 2),
                _ => (Amp, 1),
            },
            b'|' => match (b1, b2) {
                (b'|', b'=') => (PipePipeEq, 3),
                (b'|', _) => (PipePipe, 2),
                (b'=', _) => (PipeEq, 2),
                _ => (Pipe, 1),
            },
            // `?.` followed by a digit is `?` then a number (`a?.5:b`).
            b'?' => match (b1, b2) {
                (b'?', b'=') => (QuestionQuestionEq, 3),
                (b'?', _) => (QuestionQuestion, 2),
                (b'.', d) if !d.is_ascii_digit() => (QuestionDot, 2),
                _ => (Question, 1),
            },
            b'+' => match b1 {
                b'+' => (PlusPlus, 2),
                b'=' => (PlusEq, 2),
                _ => (Plus, 1),
            },
            b'-' => match b1 {
                b'-' => (MinusMinus, 2),
                b'=' => (MinusEq, 2),
                _ => (Minus, 1),
            },
            b'/' if b1 == b'=' => (SlashEq, 2),
            b'/' => (Slash, 1),
            b'%' if b1 == b'=' => (PercentEq, 2),
            b'%' => (Percent, 1),
            b'^' if b1 == b'=' => (CaretEq, 2),
            b'^' => (Caret, 1),
            _ => {
                let c = self.peek().unwrap_or('?');
                self.bump();
                return Err(self.error(start, format!("unexpected character '{c}'")));
            }
        };
        self.pos += len;
        Ok(TokenKind::Punct(p))
    }
}

enum Escape {
    Char(char),
    /// A lone surrogate from `\uD800`-style escapes.
    Unit(u16),
    LineContinuation,
    LegacyOctal(char),
    Invalid,
}

/// Lone surrogates cannot live in a Rust `String`; they become U+FFFD for now.
/// The VM's own string type (UTF-16) will keep them exactly. An escaped surrogate
/// pair (`\uD83D\uDE00`) is one code point and is joined here. `high` remembers the
/// string length right after the last high surrogate's placeholder, so only an
/// immediately following low surrogate joins it.
fn push_code_unit(s: &mut String, unit: u16, high: &mut Option<(usize, u16)>) {
    if (0xDC00..0xE000).contains(&unit)
        && let Some((len, h)) = high.take()
        && len == s.len()
    {
        s.pop();
        let cp = 0x10000 + (((h as u32) - 0xD800) << 10) + (unit as u32 - 0xDC00);
        s.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
        return;
    }
    s.push('\u{FFFD}');
    *high = if (0xD800..0xDC00).contains(&unit) { Some((s.len(), unit)) } else { None };
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn parse_radix(digits: &str, radix: u32) -> f64 {
    // 2, 8 and 16 only: rounded correctly past 2^53, like the parser of every engine.
    crate::numconv::parse_pow2_digits(digits, radix.trailing_zeros())
}

/// Converts digits in `radix` to a decimal digit string (for BigInt literals of any size).
fn radix_to_decimal(digits: &str, radix: u32) -> String {
    // Little-endian base-10^9 limbs.
    let mut limbs: Vec<u64> = vec![0];
    for c in digits.chars() {
        let mut carry = c.to_digit(radix).unwrap_or(0) as u64;
        for limb in limbs.iter_mut() {
            let v = *limb * radix as u64 + carry;
            *limb = v % 1_000_000_000;
            carry = v / 1_000_000_000;
        }
        while carry > 0 {
            limbs.push(carry % 1_000_000_000);
            carry /= 1_000_000_000;
        }
    }
    let mut out = limbs.last().map(|l| l.to_string()).unwrap_or_default();
    for limb in limbs.iter().rev().skip(1) {
        out.push_str(&format!("{limb:09}"));
    }
    out
}
