//! CSS tokenizer implementation according to CSS Syntax Module Level 3.

use crate::token::{DimensionUnit, Token};

/// Tokenizer that converts raw CSS text into a stream of `Token`s.
pub struct CssTokenizer<'a> {
    input: &'a str,
    pos: usize,
    /// Tokens already produced but not yet returned (popped from the end).
    pending: Vec<Token>,
    /// Inside a `unicode-range` declaration, where `U+0-7F` style ranges are single tokens.
    in_unicode_range: bool,
    /// The raw prelude text of each `@supports` rule, keyed by the index of its
    /// at-keyword in [`Self::tokenize_all_spanned`]'s output. Feature queries need
    /// the exact source (units, functions) that the lossy token stream drops.
    supports_preludes: Vec<(usize, String)>,
}

impl<'a> CssTokenizer<'a> {
    /// Creates a new `CssTokenizer` for the given input.
    pub fn new(input: &'a str) -> Self {
        Self { input, pos: 0, pending: Vec::new(), in_unicode_range: false, supports_preludes: Vec::new() }
    }

    fn remaining(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn next_non_ws_is_colon(&self) -> bool {
        let mut rem = self.remaining();
        loop {
            rem = rem.trim_start_matches(|c: char| c.is_ascii_whitespace());
            if let Some(after) = rem.strip_prefix("/*") {
                if let Some(end) = after.find("*/") {
                    rem = &after[end + 2..];
                    continue;
                }
                return false;
            }
            return rem.starts_with(':');
        }
    }

    /// The source text from the current position to the `{` or `;` that ends an
    /// at-rule prelude, skipping strings, comments and bracketed groups.
    fn raw_prelude(&self) -> &'a str {
        let rem = self.remaining();
        let bytes = rem.as_bytes();
        let mut depth = 0usize;
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i += 1,
                q @ (b'"' | b'\'') => {
                    i += 1;
                    while i < bytes.len() && bytes[i] != q && bytes[i] != b'\n' {
                        if bytes[i] == b'\\' {
                            i += 1;
                        }
                        i += 1;
                    }
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => match rem[i + 2..].find("*/") {
                    Some(end) => i += end + 3,
                    None => return rem,
                },
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                b'{' | b';' if depth == 0 => return &rem[..i],
                _ => {}
            }
            i += 1;
        }
        rem
    }

    /// Takes the `@supports` preludes recorded by [`Self::tokenize_all_spanned`].
    pub fn take_supports_preludes(&mut self) -> Vec<(usize, String)> {
        std::mem::take(&mut self.supports_preludes)
    }

    fn peek_char(&self) -> Option<char> {
        self.remaining().chars().next()
    }

    fn peek_char_at(&self, n: usize) -> Option<char> {
        self.remaining().chars().nth(n)
    }

    fn advance(&mut self) -> Option<char> {
        if let Some(ch) = self.peek_char() {
            self.pos += ch.len_utf8();
            Some(ch)
        } else {
            None
        }
    }

    fn skip_whitespace_and_comments(&mut self) -> bool {
        let mut saw_ws = false;
        loop {
            let rem = self.remaining();
            if rem.is_empty() {
                break;
            }

            if rem.starts_with("/*") {
                saw_ws = true;
                self.pos += 2;
                if let Some(end) = self.remaining().find("*/") {
                    self.pos += end + 2;
                } else {
                    self.pos = self.input.len();
                    break;
                }
                continue;
            }

            if let Some(ch) = self.peek_char()
                && ch.is_ascii_whitespace()
            {
                saw_ws = true;
                self.advance();
                continue;
            }

            break;
        }
        saw_ws
    }

    /// Consumes and returns the next CSS token along with whether whitespace preceded it.
    pub fn next_token_spanned(&mut self) -> (Token, bool) {
        if let Some(t) = self.pending.pop() {
            return (t, false);
        }
        loop {
            let had_ws = self.skip_whitespace_and_comments();

            let ch = match self.peek_char() {
                Some(c) => c,
                None => return (Token::Eof, had_ws),
            };

            if self.in_unicode_range {
                if matches!(ch, ';' | '}' | '!' | '{') {
                    self.in_unicode_range = false;
                } else if let Some(range) = self.consume_unicode_range() {
                    return (Token::Ident(range), had_ws);
                }
            }

            // Number check: starts with digit, or '+' / '-' / '.' followed by digit
            if ch.is_ascii_digit()
                || ((ch == '+' || ch == '-')
                    && self
                        .peek_char_at(1)
                        .is_some_and(|c| c.is_ascii_digit() || (c == '.' && self.peek_char_at(2).is_some_and(|d| d.is_ascii_digit()))))
                || (ch == '.' && self.peek_char_at(1).is_some_and(|c| c.is_ascii_digit()))
            {
                return (self.consume_number_or_dimension(), had_ws);
            }

            match ch {
                '*' => {
                    self.advance();
                    if self.peek_char() == Some('=') {
                        self.advance();
                        return (Token::SubstringMatch, had_ws);
                    }
                    return (Token::Star, had_ws);
                }
                '^' if self.peek_char_at(1) == Some('=') => {
                    self.advance();
                    self.advance();
                    return (Token::PrefixMatch, had_ws);
                }
                '$' if self.peek_char_at(1) == Some('=') => {
                    self.advance();
                    self.advance();
                    return (Token::SuffixMatch, had_ws);
                }
                '|' if self.peek_char_at(1) == Some('=') => {
                    self.advance();
                    self.advance();
                    return (Token::DashMatch, had_ws);
                }
                '~' => {
                    self.advance();
                    if self.peek_char() == Some('=') {
                        self.advance();
                        return (Token::Includes, had_ws);
                    }
                    return (Token::Tilde, had_ws);
                }
                '{' => {
                    self.advance();
                    return (Token::OpenBrace, had_ws);
                }
                '}' => {
                    self.advance();
                    return (Token::CloseBrace, had_ws);
                }
                '(' => {
                    self.advance();
                    return (Token::OpenParen, had_ws);
                }
                ')' => {
                    self.advance();
                    return (Token::CloseParen, had_ws);
                }
                '[' => {
                    self.advance();
                    return (Token::OpenBracket, had_ws);
                }
                ']' => {
                    self.advance();
                    return (Token::CloseBracket, had_ws);
                }
                '>' => {
                    self.advance();
                    return (Token::Greater, had_ws);
                }
                '<' => {
                    self.advance();
                    return (Token::Less, had_ws);
                }
                '+' => {
                    self.advance();
                    return (Token::Plus, had_ws);
                }
                '!' => {
                    self.advance();
                    return (Token::Bang, had_ws);
                }
                '&' => {
                    self.advance();
                    return (Token::Ampersand, had_ws);
                }
                '=' => {
                    self.advance();
                    return (Token::Equals, had_ws);
                }
                '/' => {
                    self.advance();
                    return (Token::Slash, had_ws);
                }
                ':' => {
                    self.advance();
                    return (Token::Colon, had_ws);
                }
                ';' => {
                    self.advance();
                    return (Token::Semicolon, had_ws);
                }
                ',' => {
                    self.advance();
                    return (Token::Comma, had_ws);
                }
                '.' => {
                    self.advance();
                    return (Token::Dot, had_ws);
                }
                '@' => {
                    self.advance();
                    let name = self.consume_ident_chars();
                    return (Token::AtKeyword(name), had_ws);
                }
                '#' => {
                    self.advance();
                    let name = self.consume_ident_chars();
                    return (Token::Hash(name), had_ws);
                }
                quote @ ('"' | '\'') => {
                    self.advance();
                    let mut s = String::new();
                    while let Some(c) = self.advance() {
                        if c == quote {
                            break;
                        }
                        if c == '\\' {
                            if let Some(next) = self.peek_char() {
                                if next == '\n' {
                                    // Escaped newline in CSS string is a line continuation
                                    self.advance();
                                    continue;
                                }
                                if next.is_ascii_hexdigit() {
                                    let mut hex = String::new();
                                    for _ in 0..6 {
                                        if let Some(h) = self.peek_char()
                                            && h.is_ascii_hexdigit()
                                        {
                                            hex.push(h);
                                            self.advance();
                                        } else {
                                            break;
                                        }
                                    }
                                    if self.peek_char().is_some_and(|w| w.is_ascii_whitespace()) {
                                        self.advance();
                                    }
                                    if let Ok(code) = u32::from_str_radix(&hex, 16)
                                        && let Some(decoded) = char::from_u32(code)
                                    {
                                        s.push(decoded);
                                    }
                                    continue;
                                }
                                if let Some(escaped) = self.advance() {
                                    s.push(escaped);
                                    continue;
                                }
                            }
                            continue;
                        }
                        s.push(c);
                    }
                    return (Token::String(s), had_ws);
                }
                _ if is_ident_start(ch) => {
                    let ident = self.consume_ident_chars();
                    if ident.eq_ignore_ascii_case("unicode-range") && self.next_non_ws_is_colon() {
                        self.in_unicode_range = true;
                    }
                    if self.peek_char() == Some('(') {
                        self.advance();
                        if ident.eq_ignore_ascii_case("url")
                            && let Some(url) = self.consume_unquoted_url()
                        {
                            // Handed out as `url(` String `)` so value parsing needs no
                            // separate url-token case.
                            self.pending.push(Token::CloseParen);
                            self.pending.push(Token::String(url));
                        }
                        return (Token::Function(ident), had_ws);
                    }
                    return (Token::Ident(ident), had_ws);
                }
                _ => {
                    self.advance();
                }
            }
        }
    }

    /// Consumes and returns the next CSS token.
    /// CSS Syntax §4.3.6 "consume a url token": after `url(`, an unquoted URL runs to the
    /// closing `)` (slashes, colons and the like included). Returns `None`, consuming
    /// nothing, when the argument is a quoted string, which tokenizes normally.
    fn consume_unquoted_url(&mut self) -> Option<String> {
        let rest = &self.input[self.pos..];
        let body = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if body.is_empty() || body.starts_with('"') || body.starts_with('\'') {
            return None;
        }
        let mut url = String::new();
        let mut chars = body.char_indices();
        let mut end = body.len();
        while let Some((i, c)) = chars.next() {
            match c {
                ')' => {
                    end = i + 1;
                    break;
                }
                '\\' => {
                    if let Some((_, n)) = chars.next() {
                        url.push(n);
                    }
                }
                _ => url.push(c),
            }
        }
        self.pos += (rest.len() - body.len()) + end;
        Some(url.trim_end().to_string())
    }

    /// CSS Syntax §7.1 `<urange>`: `U+` followed by hex digits and `?` wildcards, or a
    /// `start-end` hex pair. Returned as the raw text, e.g. `U+0460-052F`.
    fn consume_unicode_range(&mut self) -> Option<String> {
        let rest = &self.input[self.pos..];
        let b = rest.as_bytes();
        if b.len() < 3 || !matches!(b[0], b'u' | b'U') || b[1] != b'+' {
            return None;
        }
        let is_hexq = |c: u8| c.is_ascii_hexdigit() || c == b'?';
        let mut i = 2;
        while i < b.len() && is_hexq(b[i]) && i < 8 {
            i += 1;
        }
        if i == 2 {
            return None;
        }
        if i + 1 < b.len() && b[i] == b'-' && b[i + 1].is_ascii_hexdigit() {
            i += 1;
            let start = i;
            while i < b.len() && b[i].is_ascii_hexdigit() && i - start < 6 {
                i += 1;
            }
        }
        self.pos += i;
        Some(rest[..i].to_string())
    }

    pub fn next_token(&mut self) -> Token {
        self.next_token_spanned().0
    }

    fn consume_ident_chars(&mut self) -> String {
        let mut s = String::new();
        while let Some(ch) = self.peek_char() {
            if ch == '\\' {
                self.advance();
                if let Some(next) = self.peek_char() {
                    if next.is_ascii_hexdigit() {
                        let mut hex = String::new();
                        for _ in 0..6 {
                            if let Some(h) = self.peek_char()
                                && h.is_ascii_hexdigit()
                            {
                                hex.push(h);
                                self.advance();
                            } else {
                                break;
                            }
                        }
                        if self.peek_char().is_some_and(|w| w.is_ascii_whitespace()) {
                            self.advance();
                        }
                        if let Ok(code) = u32::from_str_radix(&hex, 16)
                            && let Some(decoded) = char::from_u32(code)
                        {
                            s.push(decoded);
                        }
                    } else if next != '\n' {
                        s.push(next);
                        self.advance();
                    }
                }
            } else if is_ident_char(ch) {
                s.push(ch);
                self.advance();
            } else {
                break;
            }
        }
        s
    }

    fn consume_number_or_dimension(&mut self) -> Token {
        let start = self.pos;
        if let Some(ch) = self.peek_char()
            && (ch == '+' || ch == '-')
        {
            self.advance();
        }

        while let Some(ch) = self.peek_char() {
            if ch.is_ascii_digit() {
                self.advance();
            } else {
                break;
            }
        }

        if let Some('.') = self.peek_char()
            && self.peek_char_at(1).is_some_and(|c| c.is_ascii_digit())
        {
            self.advance(); // consume '.'
            while let Some(ch) = self.peek_char() {
                if ch.is_ascii_digit() {
                    self.advance();
                } else {
                    break;
                }
            }
        }

        if let Some('e' | 'E') = self.peek_char()
            && (self.peek_char_at(1).is_some_and(|c| c.is_ascii_digit())
                || (matches!(self.peek_char_at(1), Some('+' | '-'))
                    && self.peek_char_at(2).is_some_and(|c| c.is_ascii_digit())))
        {
            self.advance(); // consume 'e'/'E'
            if matches!(self.peek_char(), Some('+' | '-')) {
                self.advance();
            }
            while let Some(ch) = self.peek_char() {
                if ch.is_ascii_digit() {
                    self.advance();
                } else {
                    break;
                }
            }
        }

        let num_str = &self.input[start..self.pos];
        let val: f32 = num_str.parse().unwrap_or(0.0);

        if let Some('%') = self.peek_char() {
            self.advance();
            return Token::Dimension(val, DimensionUnit::Percent);
        }

        if let Some(ch) = self.peek_char()
            && is_ident_start(ch)
        {
            let before_unit = self.pos;
            let unit_str = self.consume_ident_chars();
            let lower = unit_str.to_ascii_lowercase();
            let unit = match lower.as_str() {
                "px" => Some(DimensionUnit::Px),
                "em" => Some(DimensionUnit::Em),
                "rem" => Some(DimensionUnit::Rem),
                "lh" => Some(DimensionUnit::Lh),
                "pt" => Some(DimensionUnit::Pt),
                "vw" | "dvw" | "svw" | "lvw" | "vi" | "dvi" | "svi" | "lvi" => Some(DimensionUnit::Vw),
                "vh" | "dvh" | "svh" | "lvh" | "vb" | "dvb" | "svb" | "lvb" => Some(DimensionUnit::Vh),
                "vmin" | "dvmin" | "svmin" | "lvmin" => Some(DimensionUnit::Vmin),
                "vmax" | "dvmax" | "svmax" | "lvmax" => Some(DimensionUnit::Vmax),
                "cqw" => Some(DimensionUnit::Cqw),
                "cqh" => Some(DimensionUnit::Cqh),
                "cqi" => Some(DimensionUnit::Cqi),
                "cqb" => Some(DimensionUnit::Cqb),
                "cqmin" => Some(DimensionUnit::Cqmin),
                "cqmax" => Some(DimensionUnit::Cqmax),
                "fr" => Some(DimensionUnit::Fr),
                _ => None,
            };
            if let Some(u) = unit {
                return Token::Dimension(val, u);
            }
            // Absolute physical units map onto CSS px (96 dpi reference pixel).
            let abs_px = match lower.as_str() {
                "cm" => Some(96.0 / 2.54),
                "mm" => Some(96.0 / 25.4),
                "q" => Some(96.0 / 101.6),
                "in" => Some(96.0),
                "pc" => Some(16.0),
                _ => None,
            };
            if let Some(k) = abs_px {
                return Token::Dimension(val * k, DimensionUnit::Px);
            }
            // Lengths of the element's own font, measured once the font is known.
            let font_rel = match lower.as_str() {
                "ch" => Some(DimensionUnit::Ch),
                "ex" => Some(DimensionUnit::Ex),
                "cap" => Some(DimensionUnit::Cap),
                "ic" => Some(DimensionUnit::Ic),
                _ => None,
            };
            if let Some(u) = font_rel {
                return Token::Dimension(val, u);
            }
            // Root font-relative units that need no font metrics beyond an estimate.
            let em_rel = match lower.as_str() {
                "rlh" => Some((DimensionUnit::Rem, 1.2)),
                _ => None,
            };
            if let Some((u, k)) = em_rel {
                return Token::Dimension(val * k, u);
            }
            // Angle units normalise to degrees carried as a bare number.
            let deg = match lower.as_str() {
                "deg" => Some(1.0),
                "grad" => Some(0.9),
                "rad" => Some(180.0 / std::f32::consts::PI),
                "turn" => Some(360.0),
                _ => None,
            };
            if let Some(k) = deg {
                return Token::Number(val * k);
            }
            // Times (`animation-duration`, `transition-delay`, ...) have no length unit to
            // carry them, so they become an identifier in milliseconds (`1.5s` -> `1500ms`),
            // which keeps them apart from the plain numbers next to them in a shorthand
            // (`spin 2 1s`: two iterations of one second).
            let ms = match lower.as_str() {
                "s" => Some(1000.0),
                "ms" => Some(1.0),
                _ => None,
            };
            if let Some(k) = ms {
                return Token::Ident(format!("{}ms", val * k));
            }
            if lower == "n" || lower.starts_with("n-") {
                self.pos = before_unit;
            }
        }

        Token::Number(val)
    }

    /// Consumes all remaining tokens until `Token::Eof`.
    pub fn tokenize_all(&mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        loop {
            let tok = self.next_token();
            let is_eof = tok == Token::Eof;
            tokens.push(tok);
            if is_eof {
                break;
            }
        }
        tokens
    }

    /// Consumes all tokens paired with whether leading whitespace preceded them.
    pub fn tokenize_all_spanned(&mut self) -> Vec<(Token, bool)> {
        let mut tokens = Vec::new();
        loop {
            let (tok, ws) = self.next_token_spanned();
            let is_eof = tok == Token::Eof;
            if let Token::AtKeyword(name) = &tok
                && name.eq_ignore_ascii_case("supports")
                && self.pending.is_empty()
            {
                self.supports_preludes.push((tokens.len(), self.raw_prelude().to_string()));
            }
            tokens.push((tok, ws));
            if is_eof {
                break;
            }
        }
        tokens
    }
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || ch == '_'
        || ch == '-'
        || ch == '\\'
        || (!ch.is_ascii() && ch > '\u{0080}')
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || (!ch.is_ascii() && ch > '\u{0080}')
}
