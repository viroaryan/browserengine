//! WHATWG HTML tokenizer (HTML Living Standard §13.2.5).
//!
//! A faithful implementation of every tokenizer state, including the script-data
//! escape states, CDATA sections and the full named character reference table. The
//! tree builder drives it one token at a time and switches its state (RCDATA, RAWTEXT,
//! script data, PLAINTEXT) exactly as the spec requires.

use std::collections::VecDeque;

use crate::entities::{match_longest_named_str, numeric_reference_char};
use crate::token::{DoctypeData, TagData, Token};

/// Tokenizer states. `pub` so the tree builder can switch content models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Data,
    Rcdata,
    Rawtext,
    ScriptData,
    Plaintext,
    TagOpen,
    EndTagOpen,
    TagName,
    RcdataLessThanSign,
    RcdataEndTagOpen,
    RcdataEndTagName,
    RawtextLessThanSign,
    RawtextEndTagOpen,
    RawtextEndTagName,
    ScriptDataLessThanSign,
    ScriptDataEndTagOpen,
    ScriptDataEndTagName,
    ScriptDataEscapeStart,
    ScriptDataEscapeStartDash,
    ScriptDataEscaped,
    ScriptDataEscapedDash,
    ScriptDataEscapedDashDash,
    ScriptDataEscapedLessThanSign,
    ScriptDataEscapedEndTagOpen,
    ScriptDataEscapedEndTagName,
    ScriptDataDoubleEscapeStart,
    ScriptDataDoubleEscaped,
    ScriptDataDoubleEscapedDash,
    ScriptDataDoubleEscapedDashDash,
    ScriptDataDoubleEscapedLessThanSign,
    ScriptDataDoubleEscapeEnd,
    BeforeAttributeName,
    AttributeName,
    AfterAttributeName,
    BeforeAttributeValue,
    AttributeValueDoubleQuoted,
    AttributeValueSingleQuoted,
    AttributeValueUnquoted,
    AfterAttributeValueQuoted,
    SelfClosingStartTag,
    BogusComment,
    MarkupDeclarationOpen,
    CommentStart,
    CommentStartDash,
    Comment,
    CommentLessThanSign,
    CommentLessThanSignBang,
    CommentLessThanSignBangDash,
    CommentLessThanSignBangDashDash,
    CommentEndDash,
    CommentEnd,
    CommentEndBang,
    Doctype,
    BeforeDoctypeName,
    DoctypeName,
    AfterDoctypeName,
    AfterDoctypePublicKeyword,
    BeforeDoctypePublicIdentifier,
    DoctypePublicIdentifierDoubleQuoted,
    DoctypePublicIdentifierSingleQuoted,
    AfterDoctypePublicIdentifier,
    BetweenDoctypePublicAndSystemIdentifiers,
    AfterDoctypeSystemKeyword,
    BeforeDoctypeSystemIdentifier,
    DoctypeSystemIdentifierDoubleQuoted,
    DoctypeSystemIdentifierSingleQuoted,
    AfterDoctypeSystemIdentifier,
    BogusDoctype,
    CdataSection,
    CdataSectionBracket,
    CdataSectionEnd,
    CharacterReference,
    NamedCharacterReference,
    AmbiguousAmpersand,
    NumericCharacterReference,
    HexadecimalCharacterReferenceStart,
    DecimalCharacterReferenceStart,
    HexadecimalCharacterReference,
    DecimalCharacterReference,
    NumericCharacterReferenceEnd,
}

const REPLACEMENT: char = '\u{FFFD}';

#[inline]
fn is_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{0C}' | ' ')
}

/// §13.2.3.5: every CR LF pair and every lone CR becomes LF. Works on bytes, since CR and
/// LF are ASCII and never occur inside a multi-byte UTF-8 character, and copies the input
/// whole when it holds no CR at all.
fn normalize_newlines(input: &str) -> String {
    let bytes = input.as_bytes();
    let Some(first_cr) = memchr::memchr(b'\r', bytes) else {
        return input.to_owned();
    };
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..first_cr]);
    let mut i = first_cr;
    while i < bytes.len() {
        match memchr::memchr(b'\r', &bytes[i..]) {
            Some(off) => {
                out.extend_from_slice(&bytes[i..i + off]);
                out.push(b'\n');
                i += off + 1;
                if bytes.get(i) == Some(&b'\n') {
                    i += 1;
                }
            }
            None => {
                out.extend_from_slice(&bytes[i..]);
                break;
            }
        }
    }
    // Only ASCII bytes were replaced or dropped, so the result is still valid UTF-8.
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

pub struct Tokenizer {
    /// The preprocessed input (newlines normalized); `pos` is a byte offset into it. Kept as
    /// UTF-8 rather than one `char` per character, which took four times the page's size.
    input: String,
    pos: usize,
    state: State,
    return_state: State,
    pending: VecDeque<Token>,
    eof_emitted: bool,

    // Current tag token.
    tag_name: String,
    tag_is_end: bool,
    tag_self_closing: bool,
    tag_attrs: Vec<(String, String)>,
    attr_name: String,
    attr_value: String,
    attr_open: bool,

    comment: String,
    doctype: DoctypeData,
    doctype_name_seen: bool,

    temp_buffer: String,
    char_ref_code: u32,
    last_start_tag: String,

    /// Set by the tree builder when the adjusted current node is a foreign element.
    pub allow_cdata: bool,
    /// When true (standalone `tokenize_all`), the tokenizer switches content models itself.
    auto_content_model: bool,
}

impl Tokenizer {
    pub fn new(input: &str) -> Self {
        // §13.2.3.5 Preprocessing the input stream: normalize newlines.
        let chars = normalize_newlines(input);
        // U+FEFF passes through as text here; a leading byte-order mark is removed by
        // the document decoding layer (`parse_html_with_options`), not the tokenizer.
        Self {
            input: chars,
            pos: 0,
            state: State::Data,
            return_state: State::Data,
            pending: VecDeque::new(),
            eof_emitted: false,
            tag_name: String::new(),
            tag_is_end: false,
            tag_self_closing: false,
            tag_attrs: Vec::new(),
            attr_name: String::new(),
            attr_value: String::new(),
            attr_open: false,
            comment: String::new(),
            doctype: DoctypeData::new(""),
            doctype_name_seen: false,
            temp_buffer: String::new(),
            char_ref_code: 0,
            last_start_tag: String::new(),
            allow_cdata: false,
            auto_content_model: false,
        }
    }

    /// Switches the tokenizer state (used by the tree builder).
    pub fn set_state(&mut self, state: State) {
        self.state = state;
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Sets the "last start tag" (used by the fragment parsing algorithm).
    pub fn set_last_start_tag(&mut self, name: &str) {
        self.last_start_tag = name.to_string();
    }

    /// Tokenizes the whole input standalone. Without a tree builder the tokenizer picks
    /// content models itself from the start tags it emits (script, style, title, ...).
    pub fn tokenize_all(&mut self) -> Vec<Token> {
        self.auto_content_model = true;
        let mut tokens = Vec::new();
        loop {
            let t = self.next_token();
            let eof = t == Token::Eof;
            tokens.push(t);
            if eof {
                break;
            }
        }
        tokens
    }

    /// Returns the next token. After the end of input it keeps returning `Token::Eof`.
    pub fn next_token(&mut self) -> Token {
        loop {
            if let Some(t) = self.pending.pop_front() {
                return t;
            }
            if self.eof_emitted {
                return Token::Eof;
            }
            self.step();
        }
    }

    // ---------------------------------------------------------------------------------
    // Input helpers
    // ---------------------------------------------------------------------------------

    #[inline]
    fn consume(&mut self) -> Option<char> {
        let bytes = self.input.as_bytes();
        match bytes.get(self.pos) {
            Some(&b) if b < 0x80 => {
                self.pos += 1;
                Some(b as char)
            }
            Some(_) => {
                let c = self.input[self.pos..].chars().next();
                self.pos += c.map_or(1, char::len_utf8);
                c
            }
            None => {
                // Past the end: still advance, so `reconsume` lands back on the end.
                self.pos += 1;
                None
            }
        }
    }

    /// Reconsumes the current input character in the next state.
    #[inline]
    fn reconsume(&mut self) {
        self.pos -= 1;
        while self.pos < self.input.len() && !self.input.is_char_boundary(self.pos) {
            self.pos -= 1;
        }
    }

    fn lookahead_is(&self, s: &str, case_insensitive: bool) -> bool {
        let rest = self.input.get(self.pos..).unwrap_or("");
        let mut have = rest.chars();
        for expected in s.chars() {
            match have.next() {
                Some(c) => {
                    let eq = if case_insensitive {
                        c.eq_ignore_ascii_case(&expected)
                    } else {
                        c == expected
                    };
                    if !eq {
                        return false;
                    }
                }
                None => return false,
            }
        }
        true
    }

    // ---------------------------------------------------------------------------------
    // Emission helpers
    // ---------------------------------------------------------------------------------

    /// Copies the run of plain characters of a quoted attribute value in one go, up to the
    /// closing quote, a character reference or a NUL, which the state machine then handles.
    /// A multi-megabyte `data:` URL would otherwise go through the state machine one char at
    /// a time.
    #[inline]
    fn take_attr_value_run(&mut self, quote: char) {
        let start = self.pos;
        let Some(rest) = self.input.get(start..) else {
            return;
        };
        // The stop characters are ASCII, and UTF-8 never reuses ASCII bytes inside a
        // multi-byte character, so a byte search finds exactly the stop characters.
        let len = memchr::memchr3(quote as u8, b'&', 0, rest.as_bytes()).unwrap_or(rest.len());
        if len > 0 {
            self.attr_value.push_str(&rest[..len]);
            self.pos = start + len;
        }
    }

    /// Takes, in one piece, the text at the current position that the present state would
    /// otherwise emit as one `Character` token per character: in the data and RCDATA states
    /// up to `<`, `&` or NUL, in RAWTEXT and script data up to `<` or NUL, and in PLAINTEXT
    /// up to NUL. The stop characters are left for the state machine. Returns the byte range
    /// of the run in the input, or None when tokens are already queued, the state is any
    /// other, or the run is empty.
    pub fn take_text_run(&mut self) -> Option<std::ops::Range<usize>> {
        if !self.pending.is_empty() || self.eof_emitted {
            return None;
        }
        let stop_at_amp = match self.state {
            State::Data | State::Rcdata => true,
            State::Rawtext | State::ScriptData | State::Plaintext => false,
            _ => return None,
        };
        let stop_at_lt = self.state != State::Plaintext;
        let start = self.pos;
        let rest = self.input.as_bytes().get(start..)?;
        // The stop characters are ASCII, which UTF-8 never reuses inside a multi-byte
        // character, so the run always ends on a character boundary.
        let found = match (stop_at_lt, stop_at_amp) {
            (true, true) => memchr::memchr3(b'<', b'&', 0, rest),
            (true, false) => memchr::memchr2(b'<', 0, rest),
            _ => memchr::memchr(0, rest),
        };
        let len = found.unwrap_or(rest.len());
        if len == 0 {
            return None;
        }
        self.pos = start + len;
        Some(start..start + len)
    }

    /// The input text in `range`, as returned by [`Tokenizer::take_text_run`].
    pub fn input_slice(&self, range: std::ops::Range<usize>) -> &str {
        self.input.get(range).unwrap_or("")
    }

    fn emit_char(&mut self, c: char) {
        self.pending.push_back(Token::Character(c));
    }

    fn emit_str(&mut self, s: &str) {
        for c in s.chars() {
            self.pending.push_back(Token::Character(c));
        }
    }

    fn emit_eof(&mut self) {
        self.pending.push_back(Token::Eof);
        self.eof_emitted = true;
    }

    fn new_tag(&mut self, end: bool) {
        self.tag_name.clear();
        self.tag_is_end = end;
        self.tag_self_closing = false;
        self.tag_attrs.clear();
        self.attr_open = false;
    }

    fn start_attr(&mut self) {
        self.commit_attr();
        self.attr_name.clear();
        self.attr_value.clear();
        self.attr_open = true;
    }

    fn commit_attr(&mut self) {
        if !self.attr_open {
            return;
        }
        self.attr_open = false;
        // Duplicate attributes are dropped (first one wins).
        if !self.tag_attrs.iter().any(|(k, _)| *k == self.attr_name) {
            self.tag_attrs.push((
                std::mem::take(&mut self.attr_name),
                std::mem::take(&mut self.attr_value),
            ));
        }
    }

    fn emit_tag(&mut self) {
        self.commit_attr();
        let tag = TagData {
            name: std::mem::take(&mut self.tag_name),
            self_closing: self.tag_self_closing,
            attributes: std::mem::take(&mut self.tag_attrs),
        };
        if self.tag_is_end {
            self.pending.push_back(Token::EndTag(tag));
        } else {
            self.last_start_tag = tag.name.clone();
            if self.auto_content_model {
                self.state = match tag.name.as_str() {
                    "title" | "textarea" => State::Rcdata,
                    "style" | "xmp" | "iframe" | "noembed" | "noframes" => State::Rawtext,
                    "script" => State::ScriptData,
                    "plaintext" => State::Plaintext,
                    _ => self.state,
                };
            }
            self.pending.push_back(Token::StartTag(tag));
        }
    }

    fn emit_comment(&mut self) {
        let c = std::mem::take(&mut self.comment);
        self.pending.push_back(Token::Comment(c));
    }

    fn new_doctype(&mut self) {
        self.doctype = DoctypeData {
            name: String::new(),
            public_identifier: None,
            system_identifier: None,
            force_quirks: false,
        };
        self.doctype_name_seen = false;
    }

    fn emit_doctype(&mut self) {
        let d = std::mem::replace(&mut self.doctype, DoctypeData::new(""));
        self.pending.push_back(Token::Doctype(d));
    }

    fn is_appropriate_end_tag(&self) -> bool {
        !self.last_start_tag.is_empty() && self.tag_name == self.last_start_tag
    }

    fn in_attribute_return_state(&self) -> bool {
        matches!(
            self.return_state,
            State::AttributeValueDoubleQuoted
                | State::AttributeValueSingleQuoted
                | State::AttributeValueUnquoted
        )
    }

    fn flush_char_ref_buffer(&mut self) {
        let buf = std::mem::take(&mut self.temp_buffer);
        if self.in_attribute_return_state() {
            self.attr_value.push_str(&buf);
        } else {
            self.emit_str(&buf);
        }
    }

    /// Shared "anything else" path of the RCDATA/RAWTEXT/script end tag name states.
    fn end_tag_name_fallback(&mut self, back_to: State) {
        self.emit_str("</");
        let buf = std::mem::take(&mut self.temp_buffer);
        self.emit_str(&buf);
        self.state = back_to;
        self.reconsume();
    }

    // ---------------------------------------------------------------------------------
    // The state machine
    // ---------------------------------------------------------------------------------

    fn step(&mut self) {
        use State as S;
        match self.state {
            S::Data => match self.consume() {
                Some('&') => {
                    self.return_state = S::Data;
                    self.state = S::CharacterReference;
                }
                Some('<') => self.state = S::TagOpen,
                Some('\0') => self.emit_char('\0'),
                Some(c) => self.emit_char(c),
                None => self.emit_eof(),
            },
            S::Rcdata => match self.consume() {
                Some('&') => {
                    self.return_state = S::Rcdata;
                    self.state = S::CharacterReference;
                }
                Some('<') => self.state = S::RcdataLessThanSign,
                Some('\0') => self.emit_char(REPLACEMENT),
                Some(c) => self.emit_char(c),
                None => self.emit_eof(),
            },
            S::Rawtext => match self.consume() {
                Some('<') => self.state = S::RawtextLessThanSign,
                Some('\0') => self.emit_char(REPLACEMENT),
                Some(c) => self.emit_char(c),
                None => self.emit_eof(),
            },
            S::ScriptData => match self.consume() {
                Some('<') => self.state = S::ScriptDataLessThanSign,
                Some('\0') => self.emit_char(REPLACEMENT),
                Some(c) => self.emit_char(c),
                None => self.emit_eof(),
            },
            S::Plaintext => match self.consume() {
                Some('\0') => self.emit_char(REPLACEMENT),
                Some(c) => self.emit_char(c),
                None => self.emit_eof(),
            },
            S::TagOpen => match self.consume() {
                Some('!') => self.state = S::MarkupDeclarationOpen,
                Some('/') => self.state = S::EndTagOpen,
                Some(c) if c.is_ascii_alphabetic() => {
                    self.new_tag(false);
                    self.state = S::TagName;
                    self.reconsume();
                }
                Some('?') => {
                    self.comment.clear();
                    self.state = S::BogusComment;
                    self.reconsume();
                }
                Some(_) => {
                    self.emit_char('<');
                    self.state = S::Data;
                    self.reconsume();
                }
                None => {
                    self.emit_char('<');
                    self.emit_eof();
                }
            },
            S::EndTagOpen => match self.consume() {
                Some(c) if c.is_ascii_alphabetic() => {
                    self.new_tag(true);
                    self.state = S::TagName;
                    self.reconsume();
                }
                Some('>') => self.state = S::Data,
                Some(_) => {
                    self.comment.clear();
                    self.state = S::BogusComment;
                    self.reconsume();
                }
                None => {
                    self.emit_str("</");
                    self.emit_eof();
                }
            },
            S::TagName => match self.consume() {
                Some(c) if is_ws(c) => self.state = S::BeforeAttributeName,
                Some('/') => self.state = S::SelfClosingStartTag,
                Some('>') => {
                    self.state = S::Data;
                    self.emit_tag();
                }
                Some('\0') => self.tag_name.push(REPLACEMENT),
                Some(c) => self.tag_name.push(c.to_ascii_lowercase()),
                None => self.emit_eof(),
            },

            // ----- RCDATA end tags -----
            S::RcdataLessThanSign => match self.consume() {
                Some('/') => {
                    self.temp_buffer.clear();
                    self.state = S::RcdataEndTagOpen;
                }
                _ => {
                    self.emit_char('<');
                    self.state = S::Rcdata;
                    self.reconsume();
                }
            },
            S::RcdataEndTagOpen => match self.consume() {
                Some(c) if c.is_ascii_alphabetic() => {
                    self.new_tag(true);
                    self.state = S::RcdataEndTagName;
                    self.reconsume();
                }
                _ => {
                    self.emit_str("</");
                    self.state = S::Rcdata;
                    self.reconsume();
                }
            },
            S::RcdataEndTagName => self.raw_end_tag_name(S::Rcdata),

            // ----- RAWTEXT end tags -----
            S::RawtextLessThanSign => match self.consume() {
                Some('/') => {
                    self.temp_buffer.clear();
                    self.state = S::RawtextEndTagOpen;
                }
                _ => {
                    self.emit_char('<');
                    self.state = S::Rawtext;
                    self.reconsume();
                }
            },
            S::RawtextEndTagOpen => match self.consume() {
                Some(c) if c.is_ascii_alphabetic() => {
                    self.new_tag(true);
                    self.state = S::RawtextEndTagName;
                    self.reconsume();
                }
                _ => {
                    self.emit_str("</");
                    self.state = S::Rawtext;
                    self.reconsume();
                }
            },
            S::RawtextEndTagName => self.raw_end_tag_name(S::Rawtext),

            // ----- Script data -----
            S::ScriptDataLessThanSign => match self.consume() {
                Some('/') => {
                    self.temp_buffer.clear();
                    self.state = S::ScriptDataEndTagOpen;
                }
                Some('!') => {
                    self.state = S::ScriptDataEscapeStart;
                    self.emit_str("<!");
                }
                _ => {
                    self.emit_char('<');
                    self.state = S::ScriptData;
                    self.reconsume();
                }
            },
            S::ScriptDataEndTagOpen => match self.consume() {
                Some(c) if c.is_ascii_alphabetic() => {
                    self.new_tag(true);
                    self.state = S::ScriptDataEndTagName;
                    self.reconsume();
                }
                _ => {
                    self.emit_str("</");
                    self.state = S::ScriptData;
                    self.reconsume();
                }
            },
            S::ScriptDataEndTagName => self.raw_end_tag_name(S::ScriptData),
            S::ScriptDataEscapeStart => match self.consume() {
                Some('-') => {
                    self.state = S::ScriptDataEscapeStartDash;
                    self.emit_char('-');
                }
                _ => {
                    self.state = S::ScriptData;
                    self.reconsume();
                }
            },
            S::ScriptDataEscapeStartDash => match self.consume() {
                Some('-') => {
                    self.state = S::ScriptDataEscapedDashDash;
                    self.emit_char('-');
                }
                _ => {
                    self.state = S::ScriptData;
                    self.reconsume();
                }
            },
            S::ScriptDataEscaped => match self.consume() {
                Some('-') => {
                    self.state = S::ScriptDataEscapedDash;
                    self.emit_char('-');
                }
                Some('<') => self.state = S::ScriptDataEscapedLessThanSign,
                Some('\0') => self.emit_char(REPLACEMENT),
                Some(c) => self.emit_char(c),
                None => self.emit_eof(),
            },
            S::ScriptDataEscapedDash => match self.consume() {
                Some('-') => {
                    self.state = S::ScriptDataEscapedDashDash;
                    self.emit_char('-');
                }
                Some('<') => self.state = S::ScriptDataEscapedLessThanSign,
                Some('\0') => {
                    self.state = S::ScriptDataEscaped;
                    self.emit_char(REPLACEMENT);
                }
                Some(c) => {
                    self.state = S::ScriptDataEscaped;
                    self.emit_char(c);
                }
                None => self.emit_eof(),
            },
            S::ScriptDataEscapedDashDash => match self.consume() {
                Some('-') => self.emit_char('-'),
                Some('<') => self.state = S::ScriptDataEscapedLessThanSign,
                Some('>') => {
                    self.state = S::ScriptData;
                    self.emit_char('>');
                }
                Some('\0') => {
                    self.state = S::ScriptDataEscaped;
                    self.emit_char(REPLACEMENT);
                }
                Some(c) => {
                    self.state = S::ScriptDataEscaped;
                    self.emit_char(c);
                }
                None => self.emit_eof(),
            },
            S::ScriptDataEscapedLessThanSign => match self.consume() {
                Some('/') => {
                    self.temp_buffer.clear();
                    self.state = S::ScriptDataEscapedEndTagOpen;
                }
                Some(c) if c.is_ascii_alphabetic() => {
                    self.temp_buffer.clear();
                    self.emit_char('<');
                    self.state = S::ScriptDataDoubleEscapeStart;
                    self.reconsume();
                }
                _ => {
                    self.emit_char('<');
                    self.state = S::ScriptDataEscaped;
                    self.reconsume();
                }
            },
            S::ScriptDataEscapedEndTagOpen => match self.consume() {
                Some(c) if c.is_ascii_alphabetic() => {
                    self.new_tag(true);
                    self.state = S::ScriptDataEscapedEndTagName;
                    self.reconsume();
                }
                _ => {
                    self.emit_str("</");
                    self.state = S::ScriptDataEscaped;
                    self.reconsume();
                }
            },
            S::ScriptDataEscapedEndTagName => self.raw_end_tag_name(S::ScriptDataEscaped),
            S::ScriptDataDoubleEscapeStart => match self.consume() {
                Some(c) if is_ws(c) || c == '/' || c == '>' => {
                    self.state = if self.temp_buffer == "script" {
                        S::ScriptDataDoubleEscaped
                    } else {
                        S::ScriptDataEscaped
                    };
                    self.emit_char(c);
                }
                Some(c) if c.is_ascii_alphabetic() => {
                    self.temp_buffer.push(c.to_ascii_lowercase());
                    self.emit_char(c);
                }
                _ => {
                    self.state = S::ScriptDataEscaped;
                    self.reconsume();
                }
            },
            S::ScriptDataDoubleEscaped => match self.consume() {
                Some('-') => {
                    self.state = S::ScriptDataDoubleEscapedDash;
                    self.emit_char('-');
                }
                Some('<') => {
                    self.state = S::ScriptDataDoubleEscapedLessThanSign;
                    self.emit_char('<');
                }
                Some('\0') => self.emit_char(REPLACEMENT),
                Some(c) => self.emit_char(c),
                None => self.emit_eof(),
            },
            S::ScriptDataDoubleEscapedDash => match self.consume() {
                Some('-') => {
                    self.state = S::ScriptDataDoubleEscapedDashDash;
                    self.emit_char('-');
                }
                Some('<') => {
                    self.state = S::ScriptDataDoubleEscapedLessThanSign;
                    self.emit_char('<');
                }
                Some('\0') => {
                    self.state = S::ScriptDataDoubleEscaped;
                    self.emit_char(REPLACEMENT);
                }
                Some(c) => {
                    self.state = S::ScriptDataDoubleEscaped;
                    self.emit_char(c);
                }
                None => self.emit_eof(),
            },
            S::ScriptDataDoubleEscapedDashDash => match self.consume() {
                Some('-') => self.emit_char('-'),
                Some('<') => {
                    self.state = S::ScriptDataDoubleEscapedLessThanSign;
                    self.emit_char('<');
                }
                Some('>') => {
                    self.state = S::ScriptData;
                    self.emit_char('>');
                }
                Some('\0') => {
                    self.state = S::ScriptDataDoubleEscaped;
                    self.emit_char(REPLACEMENT);
                }
                Some(c) => {
                    self.state = S::ScriptDataDoubleEscaped;
                    self.emit_char(c);
                }
                None => self.emit_eof(),
            },
            S::ScriptDataDoubleEscapedLessThanSign => match self.consume() {
                Some('/') => {
                    self.temp_buffer.clear();
                    self.state = S::ScriptDataDoubleEscapeEnd;
                    self.emit_char('/');
                }
                _ => {
                    self.state = S::ScriptDataDoubleEscaped;
                    self.reconsume();
                }
            },
            S::ScriptDataDoubleEscapeEnd => match self.consume() {
                Some(c) if is_ws(c) || c == '/' || c == '>' => {
                    self.state = if self.temp_buffer == "script" {
                        S::ScriptDataEscaped
                    } else {
                        S::ScriptDataDoubleEscaped
                    };
                    self.emit_char(c);
                }
                Some(c) if c.is_ascii_alphabetic() => {
                    self.temp_buffer.push(c.to_ascii_lowercase());
                    self.emit_char(c);
                }
                _ => {
                    self.state = S::ScriptDataDoubleEscaped;
                    self.reconsume();
                }
            },

            // ----- Attributes -----
            S::BeforeAttributeName => match self.consume() {
                Some(c) if is_ws(c) => {}
                Some('/') | Some('>') | None => {
                    self.state = S::AfterAttributeName;
                    self.reconsume();
                }
                Some('=') => {
                    self.start_attr();
                    self.attr_name.push('=');
                    self.state = S::AttributeName;
                }
                Some(_) => {
                    self.start_attr();
                    self.state = S::AttributeName;
                    self.reconsume();
                }
            },
            S::AttributeName => match self.consume() {
                Some(c) if is_ws(c) || c == '/' || c == '>' => {
                    self.state = S::AfterAttributeName;
                    self.reconsume();
                }
                None => {
                    self.state = S::AfterAttributeName;
                    self.reconsume();
                }
                Some('=') => self.state = S::BeforeAttributeValue,
                Some('\0') => self.attr_name.push(REPLACEMENT),
                Some(c) => self.attr_name.push(c.to_ascii_lowercase()),
            },
            S::AfterAttributeName => match self.consume() {
                Some(c) if is_ws(c) => {}
                Some('/') => self.state = S::SelfClosingStartTag,
                Some('=') => self.state = S::BeforeAttributeValue,
                Some('>') => {
                    self.state = S::Data;
                    self.emit_tag();
                }
                None => self.emit_eof(),
                Some(_) => {
                    self.start_attr();
                    self.state = S::AttributeName;
                    self.reconsume();
                }
            },
            S::BeforeAttributeValue => match self.consume() {
                Some(c) if is_ws(c) => {}
                Some('"') => self.state = S::AttributeValueDoubleQuoted,
                Some('\'') => self.state = S::AttributeValueSingleQuoted,
                Some('>') => {
                    self.state = S::Data;
                    self.emit_tag();
                }
                _ => {
                    self.state = S::AttributeValueUnquoted;
                    self.reconsume();
                }
            },
            S::AttributeValueDoubleQuoted => {
                self.take_attr_value_run('"');
                match self.consume() {
                    Some('"') => self.state = S::AfterAttributeValueQuoted,
                    Some('&') => {
                        self.return_state = S::AttributeValueDoubleQuoted;
                        self.state = S::CharacterReference;
                    }
                    Some('\0') => self.attr_value.push(REPLACEMENT),
                    Some(c) => self.attr_value.push(c),
                    None => self.emit_eof(),
                }
            }
            S::AttributeValueSingleQuoted => {
                self.take_attr_value_run('\'');
                match self.consume() {
                    Some('\'') => self.state = S::AfterAttributeValueQuoted,
                    Some('&') => {
                        self.return_state = S::AttributeValueSingleQuoted;
                        self.state = S::CharacterReference;
                    }
                    Some('\0') => self.attr_value.push(REPLACEMENT),
                    Some(c) => self.attr_value.push(c),
                    None => self.emit_eof(),
                }
            }
            S::AttributeValueUnquoted => match self.consume() {
                Some(c) if is_ws(c) => self.state = S::BeforeAttributeName,
                Some('&') => {
                    self.return_state = S::AttributeValueUnquoted;
                    self.state = S::CharacterReference;
                }
                Some('>') => {
                    self.state = S::Data;
                    self.emit_tag();
                }
                Some('\0') => self.attr_value.push(REPLACEMENT),
                Some(c) => self.attr_value.push(c),
                None => self.emit_eof(),
            },
            S::AfterAttributeValueQuoted => match self.consume() {
                Some(c) if is_ws(c) => self.state = S::BeforeAttributeName,
                Some('/') => self.state = S::SelfClosingStartTag,
                Some('>') => {
                    self.state = S::Data;
                    self.emit_tag();
                }
                None => self.emit_eof(),
                Some(_) => {
                    self.state = S::BeforeAttributeName;
                    self.reconsume();
                }
            },
            S::SelfClosingStartTag => match self.consume() {
                Some('>') => {
                    self.tag_self_closing = true;
                    self.state = S::Data;
                    self.emit_tag();
                }
                None => self.emit_eof(),
                Some(_) => {
                    self.state = S::BeforeAttributeName;
                    self.reconsume();
                }
            },

            // ----- Comments -----
            S::BogusComment => match self.consume() {
                Some('>') => {
                    self.state = S::Data;
                    self.emit_comment();
                }
                None => {
                    self.emit_comment();
                    self.emit_eof();
                }
                Some('\0') => self.comment.push(REPLACEMENT),
                Some(c) => self.comment.push(c),
            },
            S::MarkupDeclarationOpen => {
                if self.lookahead_is("--", false) {
                    self.pos += 2;
                    self.comment.clear();
                    self.state = S::CommentStart;
                } else if self.lookahead_is("doctype", true) {
                    self.pos += 7;
                    self.state = S::Doctype;
                } else if self.lookahead_is("[CDATA[", false) {
                    self.pos += 7;
                    if self.allow_cdata {
                        self.state = S::CdataSection;
                    } else {
                        self.comment.clear();
                        self.comment.push_str("[CDATA[");
                        self.state = S::BogusComment;
                    }
                } else {
                    self.comment.clear();
                    self.state = S::BogusComment;
                }
            }
            S::CommentStart => match self.consume() {
                Some('-') => self.state = S::CommentStartDash,
                Some('>') => {
                    self.state = S::Data;
                    self.emit_comment();
                }
                _ => {
                    self.state = S::Comment;
                    self.reconsume();
                }
            },
            S::CommentStartDash => match self.consume() {
                Some('-') => self.state = S::CommentEnd,
                Some('>') => {
                    self.state = S::Data;
                    self.emit_comment();
                }
                None => {
                    self.emit_comment();
                    self.emit_eof();
                }
                Some(_) => {
                    self.comment.push('-');
                    self.state = S::Comment;
                    self.reconsume();
                }
            },
            S::Comment => match self.consume() {
                Some('<') => {
                    self.comment.push('<');
                    self.state = S::CommentLessThanSign;
                }
                Some('-') => self.state = S::CommentEndDash,
                Some('\0') => self.comment.push(REPLACEMENT),
                Some(c) => self.comment.push(c),
                None => {
                    self.emit_comment();
                    self.emit_eof();
                }
            },
            S::CommentLessThanSign => match self.consume() {
                Some('!') => {
                    self.comment.push('!');
                    self.state = S::CommentLessThanSignBang;
                }
                Some('<') => self.comment.push('<'),
                _ => {
                    self.state = S::Comment;
                    self.reconsume();
                }
            },
            S::CommentLessThanSignBang => match self.consume() {
                Some('-') => self.state = S::CommentLessThanSignBangDash,
                _ => {
                    self.state = S::Comment;
                    self.reconsume();
                }
            },
            S::CommentLessThanSignBangDash => match self.consume() {
                Some('-') => self.state = S::CommentLessThanSignBangDashDash,
                _ => {
                    self.state = S::CommentEndDash;
                    self.reconsume();
                }
            },
            S::CommentLessThanSignBangDashDash => {
                // Both `>` / EOF and anything else reconsume in the comment end state.
                self.consume();
                self.state = S::CommentEnd;
                self.reconsume();
            }
            S::CommentEndDash => match self.consume() {
                Some('-') => self.state = S::CommentEnd,
                None => {
                    self.emit_comment();
                    self.emit_eof();
                }
                Some(_) => {
                    self.comment.push('-');
                    self.state = S::Comment;
                    self.reconsume();
                }
            },
            S::CommentEnd => match self.consume() {
                Some('>') => {
                    self.state = S::Data;
                    self.emit_comment();
                }
                Some('!') => self.state = S::CommentEndBang,
                Some('-') => self.comment.push('-'),
                None => {
                    self.emit_comment();
                    self.emit_eof();
                }
                Some(_) => {
                    self.comment.push_str("--");
                    self.state = S::Comment;
                    self.reconsume();
                }
            },
            S::CommentEndBang => match self.consume() {
                Some('-') => {
                    self.comment.push_str("--!");
                    self.state = S::CommentEndDash;
                }
                Some('>') => {
                    self.state = S::Data;
                    self.emit_comment();
                }
                None => {
                    self.emit_comment();
                    self.emit_eof();
                }
                Some(_) => {
                    self.comment.push_str("--!");
                    self.state = S::Comment;
                    self.reconsume();
                }
            },

            // ----- DOCTYPE -----
            S::Doctype => match self.consume() {
                Some(c) if is_ws(c) => self.state = S::BeforeDoctypeName,
                Some('>') => {
                    self.state = S::BeforeDoctypeName;
                    self.reconsume();
                }
                None => {
                    self.new_doctype();
                    self.doctype.force_quirks = true;
                    self.emit_doctype();
                    self.emit_eof();
                }
                Some(_) => {
                    self.state = S::BeforeDoctypeName;
                    self.reconsume();
                }
            },
            S::BeforeDoctypeName => match self.consume() {
                Some(c) if is_ws(c) => {}
                Some('>') => {
                    self.new_doctype();
                    self.doctype.force_quirks = true;
                    self.state = S::Data;
                    self.emit_doctype();
                }
                None => {
                    self.new_doctype();
                    self.doctype.force_quirks = true;
                    self.emit_doctype();
                    self.emit_eof();
                }
                Some(c) => {
                    self.new_doctype();
                    self.doctype_name_seen = true;
                    self.doctype
                        .name
                        .push(if c == '\0' { REPLACEMENT } else { c.to_ascii_lowercase() });
                    self.state = S::DoctypeName;
                }
            },
            S::DoctypeName => match self.consume() {
                Some(c) if is_ws(c) => self.state = S::AfterDoctypeName,
                Some('>') => {
                    self.state = S::Data;
                    self.emit_doctype();
                }
                Some('\0') => self.doctype.name.push(REPLACEMENT),
                Some(c) => self.doctype.name.push(c.to_ascii_lowercase()),
                None => {
                    self.doctype.force_quirks = true;
                    self.emit_doctype();
                    self.emit_eof();
                }
            },
            S::AfterDoctypeName => {
                if self.lookahead_is(">", false) {
                    self.pos += 1;
                    self.state = S::Data;
                    self.emit_doctype();
                } else if self.pos >= self.input.len() {
                    self.doctype.force_quirks = true;
                    self.emit_doctype();
                    self.emit_eof();
                } else if self.input.as_bytes()[self.pos].is_ascii_whitespace()
                    && is_ws(self.input.as_bytes()[self.pos] as char)
                {
                    self.pos += 1;
                } else if self.lookahead_is("public", true) {
                    self.pos += 6;
                    self.state = S::AfterDoctypePublicKeyword;
                } else if self.lookahead_is("system", true) {
                    self.pos += 6;
                    self.state = S::AfterDoctypeSystemKeyword;
                } else {
                    self.doctype.force_quirks = true;
                    self.state = S::BogusDoctype;
                }
            }
            S::AfterDoctypePublicKeyword => match self.consume() {
                Some(c) if is_ws(c) => self.state = S::BeforeDoctypePublicIdentifier,
                Some('"') => {
                    self.doctype.public_identifier = Some(String::new());
                    self.state = S::DoctypePublicIdentifierDoubleQuoted;
                }
                Some('\'') => {
                    self.doctype.public_identifier = Some(String::new());
                    self.state = S::DoctypePublicIdentifierSingleQuoted;
                }
                other => self.doctype_missing_quote(other),
            },
            S::BeforeDoctypePublicIdentifier => match self.consume() {
                Some(c) if is_ws(c) => {}
                Some('"') => {
                    self.doctype.public_identifier = Some(String::new());
                    self.state = S::DoctypePublicIdentifierDoubleQuoted;
                }
                Some('\'') => {
                    self.doctype.public_identifier = Some(String::new());
                    self.state = S::DoctypePublicIdentifierSingleQuoted;
                }
                other => self.doctype_missing_quote(other),
            },
            S::DoctypePublicIdentifierDoubleQuoted => {
                self.doctype_identifier_char('"', true, S::AfterDoctypePublicIdentifier)
            }
            S::DoctypePublicIdentifierSingleQuoted => {
                self.doctype_identifier_char('\'', true, S::AfterDoctypePublicIdentifier)
            }
            S::AfterDoctypePublicIdentifier => match self.consume() {
                Some(c) if is_ws(c) => self.state = S::BetweenDoctypePublicAndSystemIdentifiers,
                Some('>') => {
                    self.state = S::Data;
                    self.emit_doctype();
                }
                Some('"') => {
                    self.doctype.system_identifier = Some(String::new());
                    self.state = S::DoctypeSystemIdentifierDoubleQuoted;
                }
                Some('\'') => {
                    self.doctype.system_identifier = Some(String::new());
                    self.state = S::DoctypeSystemIdentifierSingleQuoted;
                }
                other => self.doctype_missing_quote(other),
            },
            S::BetweenDoctypePublicAndSystemIdentifiers => match self.consume() {
                Some(c) if is_ws(c) => {}
                Some('>') => {
                    self.state = S::Data;
                    self.emit_doctype();
                }
                Some('"') => {
                    self.doctype.system_identifier = Some(String::new());
                    self.state = S::DoctypeSystemIdentifierDoubleQuoted;
                }
                Some('\'') => {
                    self.doctype.system_identifier = Some(String::new());
                    self.state = S::DoctypeSystemIdentifierSingleQuoted;
                }
                other => self.doctype_missing_quote(other),
            },
            S::AfterDoctypeSystemKeyword => match self.consume() {
                Some(c) if is_ws(c) => self.state = S::BeforeDoctypeSystemIdentifier,
                Some('"') => {
                    self.doctype.system_identifier = Some(String::new());
                    self.state = S::DoctypeSystemIdentifierDoubleQuoted;
                }
                Some('\'') => {
                    self.doctype.system_identifier = Some(String::new());
                    self.state = S::DoctypeSystemIdentifierSingleQuoted;
                }
                other => self.doctype_missing_quote(other),
            },
            S::BeforeDoctypeSystemIdentifier => match self.consume() {
                Some(c) if is_ws(c) => {}
                Some('"') => {
                    self.doctype.system_identifier = Some(String::new());
                    self.state = S::DoctypeSystemIdentifierDoubleQuoted;
                }
                Some('\'') => {
                    self.doctype.system_identifier = Some(String::new());
                    self.state = S::DoctypeSystemIdentifierSingleQuoted;
                }
                other => self.doctype_missing_quote(other),
            },
            S::DoctypeSystemIdentifierDoubleQuoted => {
                self.doctype_identifier_char('"', false, S::AfterDoctypeSystemIdentifier)
            }
            S::DoctypeSystemIdentifierSingleQuoted => {
                self.doctype_identifier_char('\'', false, S::AfterDoctypeSystemIdentifier)
            }
            S::AfterDoctypeSystemIdentifier => match self.consume() {
                Some(c) if is_ws(c) => {}
                Some('>') => {
                    self.state = S::Data;
                    self.emit_doctype();
                }
                None => {
                    self.doctype.force_quirks = true;
                    self.emit_doctype();
                    self.emit_eof();
                }
                Some(_) => {
                    // Not quirks: just a parse error.
                    self.state = S::BogusDoctype;
                    self.reconsume();
                }
            },
            S::BogusDoctype => match self.consume() {
                Some('>') => {
                    self.state = S::Data;
                    self.emit_doctype();
                }
                None => {
                    self.emit_doctype();
                    self.emit_eof();
                }
                Some(_) => {}
            },

            // ----- CDATA -----
            S::CdataSection => match self.consume() {
                Some(']') => self.state = S::CdataSectionBracket,
                Some(c) => self.emit_char(c),
                None => self.emit_eof(),
            },
            S::CdataSectionBracket => match self.consume() {
                Some(']') => self.state = S::CdataSectionEnd,
                _ => {
                    self.emit_char(']');
                    self.state = S::CdataSection;
                    self.reconsume();
                }
            },
            S::CdataSectionEnd => match self.consume() {
                Some(']') => self.emit_char(']'),
                Some('>') => self.state = S::Data,
                _ => {
                    self.emit_str("]]");
                    self.state = S::CdataSection;
                    self.reconsume();
                }
            },

            // ----- Character references -----
            S::CharacterReference => {
                self.temp_buffer.clear();
                self.temp_buffer.push('&');
                match self.consume() {
                    Some(c) if c.is_ascii_alphanumeric() => {
                        self.state = S::NamedCharacterReference;
                        self.reconsume();
                    }
                    Some('#') => {
                        self.temp_buffer.push('#');
                        self.state = S::NumericCharacterReference;
                    }
                    _ => {
                        self.flush_char_ref_buffer();
                        self.state = self.return_state;
                        self.reconsume();
                    }
                }
            }
            S::NamedCharacterReference => {
                match match_longest_named_str(self.input.get(self.pos..).unwrap_or("")) {
                    Some((len, value)) => {
                        let last = self.input.as_bytes()[self.pos + len - 1] as char;
                        let next = self.input[self.pos + len..].chars().next();
                        if self.in_attribute_return_state()
                            && last != ';'
                            && next.is_some_and(|n| n == '=' || n.is_ascii_alphanumeric())
                        {
                            let (from, to) = (self.pos, self.pos + len);
                            self.temp_buffer.push_str(&self.input[from..to]);
                            self.pos += len;
                            self.flush_char_ref_buffer();
                            self.state = self.return_state;
                        } else {
                            self.pos += len;
                            self.temp_buffer.clear();
                            self.temp_buffer.push_str(value);
                            self.flush_char_ref_buffer();
                            self.state = self.return_state;
                        }
                    }
                    None => {
                        self.flush_char_ref_buffer();
                        self.state = S::AmbiguousAmpersand;
                    }
                }
            }
            S::AmbiguousAmpersand => match self.consume() {
                Some(c) if c.is_ascii_alphanumeric() => {
                    if self.in_attribute_return_state() {
                        self.attr_value.push(c);
                    } else {
                        self.emit_char(c);
                    }
                }
                _ => {
                    self.state = self.return_state;
                    self.reconsume();
                }
            },
            S::NumericCharacterReference => {
                self.char_ref_code = 0;
                match self.consume() {
                    Some(c @ ('x' | 'X')) => {
                        self.temp_buffer.push(c);
                        self.state = S::HexadecimalCharacterReferenceStart;
                    }
                    _ => {
                        self.state = S::DecimalCharacterReferenceStart;
                        self.reconsume();
                    }
                }
            }
            S::HexadecimalCharacterReferenceStart => match self.consume() {
                Some(c) if c.is_ascii_hexdigit() => {
                    self.state = S::HexadecimalCharacterReference;
                    self.reconsume();
                }
                _ => {
                    self.flush_char_ref_buffer();
                    self.state = self.return_state;
                    self.reconsume();
                }
            },
            S::DecimalCharacterReferenceStart => match self.consume() {
                Some(c) if c.is_ascii_digit() => {
                    self.state = S::DecimalCharacterReference;
                    self.reconsume();
                }
                _ => {
                    self.flush_char_ref_buffer();
                    self.state = self.return_state;
                    self.reconsume();
                }
            },
            S::HexadecimalCharacterReference => match self.consume() {
                Some(c) if c.is_ascii_hexdigit() => {
                    let d = c.to_digit(16).unwrap_or(0);
                    self.char_ref_code = (self.char_ref_code * 16 + d).min(0x110000);
                }
                Some(';') => self.state = S::NumericCharacterReferenceEnd,
                _ => {
                    self.state = S::NumericCharacterReferenceEnd;
                    self.reconsume();
                }
            },
            S::DecimalCharacterReference => match self.consume() {
                Some(c) if c.is_ascii_digit() => {
                    let d = c.to_digit(10).unwrap_or(0);
                    self.char_ref_code = (self.char_ref_code * 10 + d).min(0x110000);
                }
                Some(';') => self.state = S::NumericCharacterReferenceEnd,
                _ => {
                    self.state = S::NumericCharacterReferenceEnd;
                    self.reconsume();
                }
            },
            S::NumericCharacterReferenceEnd => {
                let ch = numeric_reference_char(self.char_ref_code);
                self.temp_buffer.clear();
                self.temp_buffer.push(ch);
                self.flush_char_ref_buffer();
                self.state = self.return_state;
            }
        }
    }

    /// RCDATA / RAWTEXT / script data (escaped) end tag name state.
    fn raw_end_tag_name(&mut self, back_to: State) {
        match self.consume() {
            Some(c) if is_ws(c) && self.is_appropriate_end_tag() => {
                self.state = State::BeforeAttributeName;
            }
            Some('/') if self.is_appropriate_end_tag() => self.state = State::SelfClosingStartTag,
            Some('>') if self.is_appropriate_end_tag() => {
                self.state = State::Data;
                self.emit_tag();
            }
            Some(c) if c.is_ascii_alphabetic() => {
                self.tag_name.push(c.to_ascii_lowercase());
                self.temp_buffer.push(c);
            }
            _ => self.end_tag_name_fallback(back_to),
        }
    }

    fn doctype_missing_quote(&mut self, c: Option<char>) {
        match c {
            Some('>') => {
                self.doctype.force_quirks = true;
                self.state = State::Data;
                self.emit_doctype();
            }
            None => {
                self.doctype.force_quirks = true;
                self.emit_doctype();
                self.emit_eof();
            }
            Some(_) => {
                self.doctype.force_quirks = true;
                self.state = State::BogusDoctype;
                self.reconsume();
            }
        }
    }

    fn doctype_identifier_char(&mut self, quote: char, public: bool, after: State) {
        let c = self.consume();
        match c {
            Some(q) if q == quote => self.state = after,
            Some('>') => {
                self.doctype.force_quirks = true;
                self.state = State::Data;
                self.emit_doctype();
            }
            None => {
                self.doctype.force_quirks = true;
                self.emit_doctype();
                self.emit_eof();
            }
            Some(ch) => {
                let ch = if ch == '\0' { REPLACEMENT } else { ch };
                let target = if public {
                    &mut self.doctype.public_identifier
                } else {
                    &mut self.doctype.system_identifier
                };
                target.get_or_insert_with(String::new).push(ch);
            }
        }
    }

    /// Whether a DOCTYPE token's name was present (distinguishes `<!DOCTYPE>` from an
    /// empty name). Exposed for diagnostics.
    pub fn last_doctype_had_name(&self) -> bool {
        self.doctype_name_seen
    }
}
