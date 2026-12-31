//! Full WebGPU Shading Language (WGSL) Compiler & SPIR-V 1.5 Binary Emitter.
//!
//! Architecture:
//! 1. **Diagnostics & Spans**: Source-mapped diagnostics with line/column caret rendering.
//! 2. **WGSL Lexer**: Full WGSL lexical grammar, nested block comments `/* /* */ */`,
//!    decimal/hex integer & float literals with `i`/`u`/`f`/`h` suffixes, and the
//!    WGSL Spec Section 3.9 template-list `<...>` disambiguation pass.
//! 3. **AST & Recursive-Descent Parser**: Full WGSL declarations, attributes, types,
//!    statements (`if`/`else`, `switch`/`case`/`default`, `loop`/`continuing`/`break if`,
//!    `for`, `while`, `return`, `discard`, compound assignments), and exact precedence
//!    expressions with error recovery and recursion guards.
//! 4. **Layout Calculator & Const Evaluator**: WGSL host-shareable alignment/size/stride
//!    rules for `uniform` and `storage` address spaces plus compile-time constant folding
//!    and `const_assert` evaluation.
//! 5. **Static Type Checker & Uniformity Analyzer**: Abstract numeric concretization,
//!    50+ WGSL built-in functions, swizzle validation, entry-point IO/location checking,
//!    and control-flow uniformity analysis for barriers and implicit derivatives.
//! 6. **SPIR-V 1.5 Binary Emitter & Structural Verifier**: Deduplicated types/constants,
//!    structured control flow (`OpSelectionMerge`/`OpLoopMerge`), GLSL.std.450 extended
//!    instructions, entry-point interface packing/unpacking, and full SPIR-V binary
//!    structural verification.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

// ============================================================================
// SECTION 1: DIAGNOSTICS, SPANS & SOURCE MAP
// ============================================================================

/// A half-open byte range `[start, end)` in WGSL source text with 1-based line and column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub line: u32,
    pub col: u32,
}

impl Span {
    /// Creates a new source span.
    pub const fn new(start: usize, end: usize, line: u32, col: u32) -> Self {
        Self {
            start,
            end,
            line,
            col,
        }
    }

    /// Merges two spans into a span covering both.
    pub const fn merge(self, other: Self) -> Self {
        let (start, line, col) = if self.start <= other.start {
            (self.start, self.line, self.col)
        } else {
            (other.start, other.line, other.col)
        };
        let end = if self.end >= other.end {
            self.end
        } else {
            other.end
        };
        Self {
            start,
            end,
            line,
            col,
        }
    }

    /// Byte length of the span.
    pub const fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Whether the span is empty.
    pub const fn is_empty(self) -> bool {
        self.end <= self.start
    }
}

/// Severity of a compiler diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Note,
}

impl fmt::Display for DiagnosticSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => write!(f, "error"),
            Self::Warning => write!(f, "warning"),
            Self::Note => write!(f, "note"),
        }
    }
}

/// Compiler phase that produced a diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagnosticPhase {
    Lexer,
    Parser,
    TypeChecker,
    Layout,
    ConstEval,
    Uniformity,
    SpirvEmit,
    SpirvVerify,
}

impl fmt::Display for DiagnosticPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lexer => write!(f, "lexer"),
            Self::Parser => write!(f, "parser"),
            Self::TypeChecker => write!(f, "type-check"),
            Self::Layout => write!(f, "layout"),
            Self::ConstEval => write!(f, "const-eval"),
            Self::Uniformity => write!(f, "uniformity"),
            Self::SpirvEmit => write!(f, "spirv-emit"),
            Self::SpirvVerify => write!(f, "spirv-verify"),
        }
    }
}

/// A structured WGSL compiler error or warning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WgslError {
    pub severity: DiagnosticSeverity,
    pub phase: DiagnosticPhase,
    pub span: Span,
    pub message: String,
    pub note: Option<String>,
}

impl WgslError {
    /// Creates an error diagnostic.
    pub fn error(phase: DiagnosticPhase, span: Span, message: impl Into<String>) -> Self {
        Self {
            severity: DiagnosticSeverity::Error,
            phase,
            span,
            message: message.into(),
            note: None,
        }
    }

    /// Attaches an explanatory note to this diagnostic.
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// Renders this diagnostic with the corresponding source line and caret underline.
    pub fn render_with_source(&self, source: &str) -> String {
        let mut out = format!(
            "{}[{}] at {}:{}: {}\n",
            self.severity, self.phase, self.span.line, self.span.col, self.message
        );
        if self.span.line > 0 {
            let line_idx = (self.span.line - 1) as usize;
            if let Some(line_str) = source.lines().nth(line_idx) {
                let line_num = self.span.line.to_string();
                let pad = " ".repeat(line_num.len());
                out.push_str(&format!("{pad} |\n{line_num} | {line_str}\n{pad} | "));
                let col_offset = self.span.col.saturating_sub(1) as usize;
                for _ in 0..col_offset.min(line_str.len()) {
                    out.push(' ');
                }
                let caret_len = self.span.len().max(1).min(line_str.len().saturating_sub(col_offset).max(1));
                for _ in 0..caret_len {
                    out.push('^');
                }
                out.push('\n');
            }
        }
        if let Some(note) = &self.note {
            out.push_str(&format!("note: {note}\n"));
        }
        out
    }
}

impl fmt::Display for WgslError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}[{}] {}:{}: {}",
            self.severity, self.phase, self.span.line, self.span.col, self.message
        )?;
        if let Some(note) = &self.note {
            write!(f, " ({note})")?;
        }
        Ok(())
    }
}

impl std::error::Error for WgslError {}

// ============================================================================
// SECTION 2: WGSL LEXER & TEMPLATE-LIST DISAMBIGUATOR
// ============================================================================

/// Numeric suffix for WGSL integer literals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntSuffix {
    Abstract,
    I32,
    U32,
}

/// Numeric suffix for WGSL floating-point literals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatSuffix {
    Abstract,
    F32,
    F16,
}

/// All lexical token kinds defined by the WGSL specification.
#[derive(Clone, Debug, PartialEq)]
pub enum WgslTokenKind {
    // Keywords
    KwAlias,
    KwBreak,
    KwCase,
    KwConst,
    KwConstAssert,
    KwContinue,
    KwContinuing,
    KwDefault,
    KwDiagnostic,
    KwDiscard,
    KwElse,
    KwEnable,
    KwFalse,
    KwFn,
    KwFor,
    KwIf,
    KwLet,
    KwLoop,
    KwOverride,
    KwRequires,
    KwReturn,
    KwStruct,
    KwSwitch,
    KwTrue,
    KwVar,
    KwWhile,

    // Identifiers and literals
    Ident(String),
    IntLiteral(i128, IntSuffix),
    FloatLiteral(f64, FloatSuffix),

    // Delimiters
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,

    // Template-list disambiguated angle brackets (WGSL Spec 3.9)
    TemplateArgsStart,
    TemplateArgsEnd,

    // Operators and punctuation
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Bang,
    AmpAmp,
    PipePipe,
    ShiftLeft,
    ShiftRight,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    EqualEqual,
    BangEqual,
    Equal,
    PlusEqual,
    MinusEqual,
    StarEqual,
    SlashEqual,
    PercentEqual,
    AmpEqual,
    PipeEqual,
    CaretEqual,
    ShiftLeftEqual,
    ShiftRightEqual,
    PlusPlus,
    MinusMinus,
    Dot,
    Comma,
    Colon,
    Semicolon,
    Arrow,
    At,
    Underscore,

    /// End of input stream.
    Eof,
}

impl WgslTokenKind {
    /// Returns a human-readable description of this token kind for diagnostics.
    pub fn describe(&self) -> &'static str {
        match self {
            Self::KwAlias => "`alias`",
            Self::KwBreak => "`break`",
            Self::KwCase => "`case`",
            Self::KwConst => "`const`",
            Self::KwConstAssert => "`const_assert`",
            Self::KwContinue => "`continue`",
            Self::KwContinuing => "`continuing`",
            Self::KwDefault => "`default`",
            Self::KwDiagnostic => "`diagnostic`",
            Self::KwDiscard => "`discard`",
            Self::KwElse => "`else`",
            Self::KwEnable => "`enable`",
            Self::KwFalse => "`false`",
            Self::KwFn => "`fn`",
            Self::KwFor => "`for`",
            Self::KwIf => "`if`",
            Self::KwLet => "`let`",
            Self::KwLoop => "`loop`",
            Self::KwOverride => "`override`",
            Self::KwRequires => "`requires`",
            Self::KwReturn => "`return`",
            Self::KwStruct => "`struct`",
            Self::KwSwitch => "`switch`",
            Self::KwTrue => "`true`",
            Self::KwVar => "`var`",
            Self::KwWhile => "`while`",
            Self::Ident(_) => "identifier",
            Self::IntLiteral(_, _) => "integer literal",
            Self::FloatLiteral(_, _) => "float literal",
            Self::LParen => "`(`",
            Self::RParen => "`)`",
            Self::LBrace => "`{`",
            Self::RBrace => "`}`",
            Self::LBracket => "`[`",
            Self::RBracket => "`]`",
            Self::TemplateArgsStart => "`<` (template)",
            Self::TemplateArgsEnd => "`>` (template)",
            Self::Plus => "`+`",
            Self::Minus => "`-`",
            Self::Star => "`*`",
            Self::Slash => "`/`",
            Self::Percent => "`%`",
            Self::Amp => "`&`",
            Self::Pipe => "`|`",
            Self::Caret => "`^`",
            Self::Tilde => "`~`",
            Self::Bang => "`!`",
            Self::AmpAmp => "`&&`",
            Self::PipePipe => "`||`",
            Self::ShiftLeft => "`<<`",
            Self::ShiftRight => "`>>`",
            Self::Less => "`<`",
            Self::LessEqual => "`<=`",
            Self::Greater => "`>`",
            Self::GreaterEqual => "`>=`",
            Self::EqualEqual => "`==`",
            Self::BangEqual => "`!=`",
            Self::Equal => "`=`",
            Self::PlusEqual => "`+=`",
            Self::MinusEqual => "`-=`",
            Self::StarEqual => "`*=`",
            Self::SlashEqual => "`/=`",
            Self::PercentEqual => "`%=`",
            Self::AmpEqual => "`&=`",
            Self::PipeEqual => "`|=`",
            Self::CaretEqual => "`^=`",
            Self::ShiftLeftEqual => "`<<=`",
            Self::ShiftRightEqual => "`>>=`",
            Self::PlusPlus => "`++`",
            Self::MinusMinus => "`--`",
            Self::Dot => "`.`",
            Self::Comma => "`,`",
            Self::Colon => "`:`",
            Self::Semicolon => "`;`",
            Self::Arrow => "`->`",
            Self::At => "`@`",
            Self::Underscore => "`_`",
            Self::Eof => "end of file",
        }
    }
}

/// A lexed WGSL token with its source span.
#[derive(Clone, Debug, PartialEq)]
pub struct WgslToken {
    pub kind: WgslTokenKind,
    pub span: Span,
}

impl WgslToken {
    pub const fn new(kind: WgslTokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// WGSL reserved words (WGSL Spec Section 15.2) that cannot be used as identifiers.
fn is_wgsl_reserved_word(ident: &str) -> bool {
    matches!(
        ident,
        "NULL"
            | "Self"
            | "abstract"
            | "active"
            | "alignas"
            | "alignof"
            | "as"
            | "asm"
            | "asm_fragment"
            | "async"
            | "attribute"
            | "auto"
            | "await"
            | "become"
            | "cast"
            | "catch"
            | "class"
            | "co_await"
            | "co_return"
            | "co_yield"
            | "coherent"
            | "column_major"
            | "common"
            | "compile"
            | "compile_fragment"
            | "concept"
            | "const_cast"
            | "consteval"
            | "constexpr"
            | "constinit"
            | "crate"
            | "debugger"
            | "decltype"
            | "delete"
            | "demote"
            | "demote_to_helper"
            | "do"
            | "dynamic_cast"
            | "enum"
            | "explicit"
            | "export"
            | "extends"
            | "extern"
            | "external"
            | "fallthrough"
            | "filter"
            | "final"
            | "finally"
            | "friend"
            | "from"
            | "fxgroup"
            | "get"
            | "goto"
            | "groupshared"
            | "highp"
            | "impl"
            | "implements"
            | "import"
            | "inline"
            | "instanceof"
            | "interface"
            | "layout"
            | "lowp"
            | "macro"
            | "macro_rules"
            | "match"
            | "mediump"
            | "meta"
            | "mod"
            | "module"
            | "move"
            | "mut"
            | "mutable"
            | "namespace"
            | "new"
            | "nil"
            | "noexcept"
            | "noinline"
            | "nointerpolation"
            | "non_coherent"
            | "noncoherent"
            | "noperspective"
            | "null"
            | "nullptr"
            | "of"
            | "operator"
            | "package"
            | "packoffset"
            | "partition"
            | "pass"
            | "patch"
            | "pixelfragment"
            | "precise"
            | "precision"
            | "premerge"
            | "priv"
            | "protected"
            | "pub"
            | "public"
            | "readonly"
            | "ref"
            | "regardless"
            | "register"
            | "reinterpret_cast"
            | "require"
            | "resource"
            | "restrict"
            | "self"
            | "set"
            | "shared"
            | "sizeof"
            | "smooth"
            | "snorm"
            | "static"
            | "static_assert"
            | "static_cast"
            | "std"
            | "subroutine"
            | "super"
            | "target"
            | "template"
            | "this"
            | "thread_local"
            | "throw"
            | "trait"
            | "try"
            | "type"
            | "typedef"
            | "typeid"
            | "typename"
            | "typeof"
            | "union"
            | "unless"
            | "unorm"
            | "unsafe"
            | "unsized"
            | "use"
            | "using"
            | "varying"
            | "virtual"
            | "volatile"
            | "wgsl"
            | "where"
            | "with"
            | "writeonly"
            | "yield"
    )
}

/// WGSL lexical analyzer with nested block comment support and template-list disambiguation.
pub struct WgslLexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: u32,
    col: u32,
}

impl<'a> WgslLexer<'a> {
    /// Creates a new lexer over WGSL source text.
    pub fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    /// Tokenizes the entire source and runs the WGSL template-list disambiguation pass.
    pub fn tokenize(&mut self) -> Result<Vec<WgslToken>, Vec<WgslError>> {
        let mut raw_tokens = Vec::new();
        let mut errors = Vec::new();

        loop {
            self.skip_whitespace_and_comments(&mut errors);
            if self.pos >= self.bytes.len() {
                raw_tokens.push(WgslToken::new(
                    WgslTokenKind::Eof,
                    Span::new(self.pos, self.pos, self.line, self.col),
                ));
                break;
            }

            let start_pos = self.pos;
            let start_line = self.line;
            let start_col = self.col;
            let b = self.bytes[self.pos];

            if b.is_ascii_digit() || (b == b'.' && self.peek_byte(1).is_some_and(|n| n.is_ascii_digit())) {
                match self.lex_number(start_pos, start_line, start_col) {
                    Ok(tok) => raw_tokens.push(tok),
                    Err(err) => errors.push(err),
                }
            } else if is_ident_start(b) {
                match self.lex_ident_or_keyword(start_pos, start_line, start_col) {
                    Ok(tok) => raw_tokens.push(tok),
                    Err(err) => errors.push(err),
                }
            } else {
                match self.lex_punctuation(start_pos, start_line, start_col) {
                    Ok(tok) => raw_tokens.push(tok),
                    Err(err) => errors.push(err),
                }
            }
        }

        if !errors.is_empty() {
            return Err(errors);
        }

        Ok(disambiguate_template_lists(raw_tokens))
    }

    fn peek_byte(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn advance_byte(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    fn skip_whitespace_and_comments(&mut self, errors: &mut Vec<WgslError>) {
        loop {
            while let Some(&b) = self.bytes.get(self.pos) {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0B | 0x0C) {
                    self.advance_byte();
                } else {
                    break;
                }
            }

            // Line comment `//`
            if self.peek_byte(0) == Some(b'/') && self.peek_byte(1) == Some(b'/') {
                self.advance_byte();
                self.advance_byte();
                while let Some(b) = self.advance_byte() {
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }

            // Nested block comment `/* ... /* ... */ ... */`
            if self.peek_byte(0) == Some(b'/') && self.peek_byte(1) == Some(b'*') {
                let comment_start = self.pos;
                let comment_line = self.line;
                let comment_col = self.col;
                self.advance_byte();
                self.advance_byte();
                let mut depth: u32 = 1;

                while depth > 0 {
                    if self.pos >= self.bytes.len() {
                        errors.push(WgslError::error(
                            DiagnosticPhase::Lexer,
                            Span::new(comment_start, self.pos, comment_line, comment_col),
                            format!("unterminated block comment (nesting depth {depth})"),
                        ));
                        return;
                    }
                    if self.peek_byte(0) == Some(b'/') && self.peek_byte(1) == Some(b'*') {
                        self.advance_byte();
                        self.advance_byte();
                        depth += 1;
                    } else if self.peek_byte(0) == Some(b'*') && self.peek_byte(1) == Some(b'/') {
                        self.advance_byte();
                        self.advance_byte();
                        depth -= 1;
                    } else {
                        self.advance_byte();
                    }
                }
                continue;
            }

            break;
        }
    }

    fn lex_ident_or_keyword(
        &mut self,
        start_pos: usize,
        start_line: u32,
        start_col: u32,
    ) -> Result<WgslToken, WgslError> {
        while let Some(b) = self.peek_byte(0) {
            if is_ident_continue(b) {
                self.advance_byte();
            } else {
                break;
            }
        }
        let text = &self.src[start_pos..self.pos];
        let span = Span::new(start_pos, self.pos, start_line, start_col);

        if text == "_" {
            return Ok(WgslToken::new(WgslTokenKind::Underscore, span));
        }

        // WGSL disallows identifiers starting with `__`
        if text.starts_with("__") {
            return Err(WgslError::error(
                DiagnosticPhase::Lexer,
                span,
                format!("identifier `{text}` cannot start with double underscore `__`"),
            ));
        }

        let kind = match text {
            "alias" => WgslTokenKind::KwAlias,
            "break" => WgslTokenKind::KwBreak,
            "case" => WgslTokenKind::KwCase,
            "const" => WgslTokenKind::KwConst,
            "const_assert" => WgslTokenKind::KwConstAssert,
            "continue" => WgslTokenKind::KwContinue,
            "continuing" => WgslTokenKind::KwContinuing,
            "default" => WgslTokenKind::KwDefault,
            "diagnostic" => WgslTokenKind::KwDiagnostic,
            "discard" => WgslTokenKind::KwDiscard,
            "else" => WgslTokenKind::KwElse,
            "enable" => WgslTokenKind::KwEnable,
            "false" => WgslTokenKind::KwFalse,
            "fn" => WgslTokenKind::KwFn,
            "for" => WgslTokenKind::KwFor,
            "if" => WgslTokenKind::KwIf,
            "let" => WgslTokenKind::KwLet,
            "loop" => WgslTokenKind::KwLoop,
            "override" => WgslTokenKind::KwOverride,
            "requires" => WgslTokenKind::KwRequires,
            "return" => WgslTokenKind::KwReturn,
            "struct" => WgslTokenKind::KwStruct,
            "switch" => WgslTokenKind::KwSwitch,
            "true" => WgslTokenKind::KwTrue,
            "var" => WgslTokenKind::KwVar,
            "while" => WgslTokenKind::KwWhile,
            _ => {
                if is_wgsl_reserved_word(text) {
                    return Err(WgslError::error(
                        DiagnosticPhase::Lexer,
                        span,
                        format!("`{text}` is a reserved keyword in WGSL"),
                    ));
                }
                WgslTokenKind::Ident(text.to_owned())
            }
        };

        Ok(WgslToken::new(kind, span))
    }

    fn lex_number(
        &mut self,
        start_pos: usize,
        start_line: u32,
        start_col: u32,
    ) -> Result<WgslToken, WgslError> {
        // Check for hexadecimal literal `0x` or `0X`
        if self.peek_byte(0) == Some(b'0')
            && matches!(self.peek_byte(1), Some(b'x' | b'X'))
        {
            return self.lex_hex_number(start_pos, start_line, start_col);
        }

        // Decimal integer or float
        let mut is_float = false;
        let mut has_leading_zero = false;
        let digit_start = self.pos;

        if self.peek_byte(0) == Some(b'0') && self.peek_byte(1).is_some_and(|b| b.is_ascii_digit()) {
            has_leading_zero = true;
        }

        while self.peek_byte(0).is_some_and(|b| b.is_ascii_digit()) {
            self.advance_byte();
        }
        let int_digits_end = self.pos;

        // Fractional part `.digits`
        if self.peek_byte(0) == Some(b'.') {
            is_float = true;
            self.advance_byte();
            while self.peek_byte(0).is_some_and(|b| b.is_ascii_digit()) {
                self.advance_byte();
            }
        }

        // Exponent part `e[+-]?digits`
        if matches!(self.peek_byte(0), Some(b'e' | b'E')) {
            is_float = true;
            self.advance_byte();
            if matches!(self.peek_byte(0), Some(b'+' | b'-')) {
                self.advance_byte();
            }
            let exp_start = self.pos;
            while self.peek_byte(0).is_some_and(|b| b.is_ascii_digit()) {
                self.advance_byte();
            }
            if self.pos == exp_start {
                let span = Span::new(start_pos, self.pos, start_line, start_col);
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    "float literal exponent requires at least one digit",
                ));
            }
        }

        let num_end = self.pos;
        let suffix_byte = self.peek_byte(0);

        if matches!(suffix_byte, Some(b'f' | b'h')) {
            let suffix = if suffix_byte == Some(b'f') {
                FloatSuffix::F32
            } else {
                FloatSuffix::F16
            };
            self.advance_byte();
            if self.peek_byte(0).is_some_and(is_ident_continue) {
                while self.peek_byte(0).is_some_and(is_ident_continue) {
                    self.advance_byte();
                }
                let span = Span::new(start_pos, self.pos, start_line, start_col);
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    format!("invalid suffix on numeric literal `{}`", &self.src[start_pos..self.pos]),
                ));
            }
            let num_str = &self.src[start_pos..num_end];
            let span = Span::new(start_pos, self.pos, start_line, start_col);
            let val: f64 = num_str.parse().map_err(|_| {
                WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    format!("invalid float literal `{num_str}`"),
                )
            })?;
            if !val.is_finite() {
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    format!("float literal `{num_str}` overflows finite range"),
                ));
            }
            return Ok(WgslToken::new(WgslTokenKind::FloatLiteral(val, suffix), span));
        }

        if is_float {
            if self.peek_byte(0).is_some_and(is_ident_continue) {
                while self.peek_byte(0).is_some_and(is_ident_continue) {
                    self.advance_byte();
                }
                let span = Span::new(start_pos, self.pos, start_line, start_col);
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    format!("invalid suffix on float literal `{}`", &self.src[start_pos..self.pos]),
                ));
            }
            let num_str = &self.src[start_pos..num_end];
            let span = Span::new(start_pos, self.pos, start_line, start_col);
            let val: f64 = num_str.parse().map_err(|_| {
                WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    format!("invalid float literal `{num_str}`"),
                )
            })?;
            if !val.is_finite() {
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    format!("float literal `{num_str}` overflows finite range"),
                ));
            }
            return Ok(WgslToken::new(
                WgslTokenKind::FloatLiteral(val, FloatSuffix::Abstract),
                span,
            ));
        }

        // Integer literal
        if has_leading_zero && int_digits_end - digit_start > 1 {
            let span = Span::new(start_pos, self.pos, start_line, start_col);
            return Err(WgslError::error(
                DiagnosticPhase::Lexer,
                span,
                "decimal integer literals cannot have leading zeros in WGSL",
            ));
        }

        let suffix = match suffix_byte {
            Some(b'i') => {
                self.advance_byte();
                IntSuffix::I32
            }
            Some(b'u') => {
                self.advance_byte();
                IntSuffix::U32
            }
            _ => IntSuffix::Abstract,
        };

        if self.peek_byte(0).is_some_and(is_ident_continue) {
            while self.peek_byte(0).is_some_and(is_ident_continue) {
                self.advance_byte();
            }
            let span = Span::new(start_pos, self.pos, start_line, start_col);
            return Err(WgslError::error(
                DiagnosticPhase::Lexer,
                span,
                format!("invalid suffix on integer literal `{}`", &self.src[start_pos..self.pos]),
            ));
        }

        let num_str = &self.src[start_pos..num_end];
        let span = Span::new(start_pos, self.pos, start_line, start_col);
        let val: i128 = num_str.parse().map_err(|_| {
            WgslError::error(
                DiagnosticPhase::Lexer,
                span,
                format!("integer literal `{num_str}` out of range"),
            )
        })?;
        validate_int_range(val, suffix, span)?;
        Ok(WgslToken::new(WgslTokenKind::IntLiteral(val, suffix), span))
    }

    fn lex_hex_number(
        &mut self,
        start_pos: usize,
        start_line: u32,
        start_col: u32,
    ) -> Result<WgslToken, WgslError> {
        // Consume `0x` / `0X`
        self.advance_byte();
        self.advance_byte();

        let int_start = self.pos;
        while self.peek_byte(0).is_some_and(|b| b.is_ascii_hexdigit()) {
            self.advance_byte();
        }
        let int_end = self.pos;

        let mut is_hex_float = false;
        let frac_start;
        let frac_end;
        if self.peek_byte(0) == Some(b'.') {
            is_hex_float = true;
            self.advance_byte();
            frac_start = self.pos;
            while self.peek_byte(0).is_some_and(|b| b.is_ascii_hexdigit()) {
                self.advance_byte();
            }
            frac_end = self.pos;
        } else {
            frac_start = self.pos;
            frac_end = self.pos;
        }

        if matches!(self.peek_byte(0), Some(b'p' | b'P')) {
            self.advance_byte();
            let neg_exp = match self.peek_byte(0) {
                Some(b'-') => {
                    self.advance_byte();
                    true
                }
                Some(b'+') => {
                    self.advance_byte();
                    false
                }
                _ => false,
            };
            let exp_start = self.pos;
            while self.peek_byte(0).is_some_and(|b| b.is_ascii_digit()) {
                self.advance_byte();
            }
            if self.pos == exp_start {
                let span = Span::new(start_pos, self.pos, start_line, start_col);
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    "hexadecimal float literal requires binary exponent digits after `p`",
                ));
            }
            let exp_val: i32 = self.src[exp_start..self.pos].parse().unwrap_or(i32::MAX);
            let exp = if neg_exp { -exp_val } else { exp_val };

            let suffix = match self.peek_byte(0) {
                Some(b'f') => {
                    self.advance_byte();
                    FloatSuffix::F32
                }
                Some(b'h') => {
                    self.advance_byte();
                    FloatSuffix::F16
                }
                _ => FloatSuffix::Abstract,
            };

            let span = Span::new(start_pos, self.pos, start_line, start_col);
            if int_start == int_end && frac_start == frac_end {
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    "hexadecimal float literal has no significand digits",
                ));
            }

            let val = parse_hex_float(
                &self.src[int_start..int_end],
                &self.src[frac_start..frac_end],
                exp,
            );
            if !val.is_finite() {
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    "hexadecimal float literal overflows finite range",
                ));
            }
            return Ok(WgslToken::new(WgslTokenKind::FloatLiteral(val, suffix), span));
        }

        if is_hex_float {
            let span = Span::new(start_pos, self.pos, start_line, start_col);
            return Err(WgslError::error(
                DiagnosticPhase::Lexer,
                span,
                "hexadecimal float literal requires a `p` binary exponent",
            ));
        }

        if int_start == int_end {
            let span = Span::new(start_pos, self.pos, start_line, start_col);
            return Err(WgslError::error(
                DiagnosticPhase::Lexer,
                span,
                "hexadecimal integer literal requires at least one hex digit",
            ));
        }

        let suffix = match self.peek_byte(0) {
            Some(b'i') => {
                self.advance_byte();
                IntSuffix::I32
            }
            Some(b'u') => {
                self.advance_byte();
                IntSuffix::U32
            }
            _ => IntSuffix::Abstract,
        };

        if self.peek_byte(0).is_some_and(is_ident_continue) {
            while self.peek_byte(0).is_some_and(is_ident_continue) {
                self.advance_byte();
            }
            let span = Span::new(start_pos, self.pos, start_line, start_col);
            return Err(WgslError::error(
                DiagnosticPhase::Lexer,
                span,
                format!("invalid suffix on hex literal `{}`", &self.src[start_pos..self.pos]),
            ));
        }

        let span = Span::new(start_pos, self.pos, start_line, start_col);
        let hex_digits = &self.src[int_start..int_end];
        let val = i128::from_str_radix(hex_digits, 16).map_err(|_| {
            WgslError::error(
                DiagnosticPhase::Lexer,
                span,
                format!("hexadecimal integer literal `0x{hex_digits}` out of range"),
            )
        })?;
        validate_int_range(val, suffix, span)?;
        Ok(WgslToken::new(WgslTokenKind::IntLiteral(val, suffix), span))
    }

    fn lex_punctuation(
        &mut self,
        start_pos: usize,
        start_line: u32,
        start_col: u32,
    ) -> Result<WgslToken, WgslError> {
        let b0 = self.advance_byte().unwrap_or(0);
        let b1 = self.peek_byte(0);
        let b2 = self.peek_byte(1);

        let kind = match (b0, b1, b2) {
            (b'<', Some(b'<'), Some(b'=')) => {
                self.advance_byte();
                self.advance_byte();
                WgslTokenKind::ShiftLeftEqual
            }
            (b'>', Some(b'>'), Some(b'=')) => {
                self.advance_byte();
                self.advance_byte();
                WgslTokenKind::ShiftRightEqual
            }
            (b'<', Some(b'<'), _) => {
                self.advance_byte();
                WgslTokenKind::ShiftLeft
            }
            (b'>', Some(b'>'), _) => {
                self.advance_byte();
                WgslTokenKind::ShiftRight
            }
            (b'<', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::LessEqual
            }
            (b'>', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::GreaterEqual
            }
            (b'=', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::EqualEqual
            }
            (b'!', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::BangEqual
            }
            (b'&', Some(b'&'), _) => {
                self.advance_byte();
                WgslTokenKind::AmpAmp
            }
            (b'|', Some(b'|'), _) => {
                self.advance_byte();
                WgslTokenKind::PipePipe
            }
            (b'+', Some(b'+'), _) => {
                self.advance_byte();
                WgslTokenKind::PlusPlus
            }
            (b'-', Some(b'-'), _) => {
                self.advance_byte();
                WgslTokenKind::MinusMinus
            }
            (b'-', Some(b'>'), _) => {
                self.advance_byte();
                WgslTokenKind::Arrow
            }
            (b'+', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::PlusEqual
            }
            (b'-', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::MinusEqual
            }
            (b'*', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::StarEqual
            }
            (b'/', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::SlashEqual
            }
            (b'%', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::PercentEqual
            }
            (b'&', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::AmpEqual
            }
            (b'|', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::PipeEqual
            }
            (b'^', Some(b'='), _) => {
                self.advance_byte();
                WgslTokenKind::CaretEqual
            }
            (b'(', _, _) => WgslTokenKind::LParen,
            (b')', _, _) => WgslTokenKind::RParen,
            (b'{', _, _) => WgslTokenKind::LBrace,
            (b'}', _, _) => WgslTokenKind::RBrace,
            (b'[', _, _) => WgslTokenKind::LBracket,
            (b']', _, _) => WgslTokenKind::RBracket,
            (b'<', _, _) => WgslTokenKind::Less,
            (b'>', _, _) => WgslTokenKind::Greater,
            (b'+', _, _) => WgslTokenKind::Plus,
            (b'-', _, _) => WgslTokenKind::Minus,
            (b'*', _, _) => WgslTokenKind::Star,
            (b'/', _, _) => WgslTokenKind::Slash,
            (b'%', _, _) => WgslTokenKind::Percent,
            (b'&', _, _) => WgslTokenKind::Amp,
            (b'|', _, _) => WgslTokenKind::Pipe,
            (b'^', _, _) => WgslTokenKind::Caret,
            (b'~', _, _) => WgslTokenKind::Tilde,
            (b'!', _, _) => WgslTokenKind::Bang,
            (b'=', _, _) => WgslTokenKind::Equal,
            (b'.', _, _) => WgslTokenKind::Dot,
            (b',', _, _) => WgslTokenKind::Comma,
            (b':', _, _) => WgslTokenKind::Colon,
            (b';', _, _) => WgslTokenKind::Semicolon,
            (b'@', _, _) => WgslTokenKind::At,
            _ => {
                let span = Span::new(start_pos, self.pos, start_line, start_col);
                let ch = self.src[start_pos..].chars().next().unwrap_or('\0');
                if ch.len_utf8() > 1 {
                    for _ in 1..ch.len_utf8() {
                        self.advance_byte();
                    }
                }
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    format!("unexpected character `{ch}` (U+{:04X})", ch as u32),
                ));
            }
        };

        let span = Span::new(start_pos, self.pos, start_line, start_col);
        Ok(WgslToken::new(kind, span))
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn validate_int_range(val: i128, suffix: IntSuffix, span: Span) -> Result<(), WgslError> {
    match suffix {
        IntSuffix::I32 => {
            // Allow 2147483648i so unary `-2147483648i` can be parsed and checked later.
            if val > (i32::MAX as i128) + 1 {
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    format!("signed 32-bit integer literal `{val}i` overflows `i32`"),
                ));
            }
        }
        IntSuffix::U32 => {
            if val < 0 || val > u32::MAX as i128 {
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    format!("unsigned 32-bit integer literal `{val}u` overflows `u32`"),
                ));
            }
        }
        IntSuffix::Abstract => {
            if val > (i64::MAX as i128) + 1 {
                return Err(WgslError::error(
                    DiagnosticPhase::Lexer,
                    span,
                    format!("abstract integer literal `{val}` overflows 64-bit abstract int"),
                ));
            }
        }
    }
    Ok(())
}

fn parse_hex_float(int_part: &str, frac_part: &str, exp: i32) -> f64 {
    let mut val = 0.0_f64;
    for b in int_part.bytes() {
        let d = hex_digit_val(b) as f64;
        val = val * 16.0 + d;
    }
    let mut scale = 1.0_f64 / 16.0;
    for b in frac_part.bytes() {
        let d = hex_digit_val(b) as f64;
        val += d * scale;
        scale /= 16.0;
    }
    val * 2.0_f64.powi(exp)
}

fn hex_digit_val(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

/// WGSL Spec Section 3.9 Template List Discovery Algorithm.
///
/// Disambiguates `<` and `>` into `TemplateArgsStart` / `TemplateArgsEnd` vs relational
/// or shift operators (`<`, `>`, `>=`, `>>`, `>>=`), including nested templates like
/// `array<vec4<f32>, 16>` and `var<storage, read_write>`.
fn disambiguate_template_lists(mut tokens: Vec<WgslToken>) -> Vec<WgslToken> {
    #[derive(Clone, Copy)]
    struct UnclosedTemplate {
        token_idx: usize,
        nesting_depth: u32,
    }

    let mut pending: Vec<UnclosedTemplate> = Vec::new();
    let mut nesting_depth: u32 = 0;
    let mut i = 0;

    while i < tokens.len() {
        match tokens[i].kind {
            WgslTokenKind::Less => {
                // Only candidate if immediately preceded by an identifier or `var`.
                let can_open = i > 0
                    && matches!(
                        tokens[i - 1].kind,
                        WgslTokenKind::Ident(_) | WgslTokenKind::KwVar
                    );
                if can_open {
                    pending.push(UnclosedTemplate {
                        token_idx: i,
                        nesting_depth,
                    });
                }
                i += 1;
            }
            WgslTokenKind::Greater
            | WgslTokenKind::GreaterEqual
            | WgslTokenKind::ShiftRight
            | WgslTokenKind::ShiftRightEqual => {
                if let Some(&top) = pending.last()
                    && top.nesting_depth == nesting_depth
                {
                    pending.pop();
                    tokens[top.token_idx].kind = WgslTokenKind::TemplateArgsStart;
                    let span = tokens[i].span;
                    match tokens[i].kind {
                        WgslTokenKind::Greater => {
                            tokens[i].kind = WgslTokenKind::TemplateArgsEnd;
                            i += 1;
                        }
                        WgslTokenKind::GreaterEqual => {
                            // Split `>=` into `>` (TemplateArgsEnd) and `=`
                            let first_span = Span::new(span.start, span.start + 1, span.line, span.col);
                            let second_span = Span::new(span.start + 1, span.end, span.line, span.col + 1);
                            tokens[i] = WgslToken::new(WgslTokenKind::TemplateArgsEnd, first_span);
                            tokens.insert(i + 1, WgslToken::new(WgslTokenKind::Equal, second_span));
                            i += 1;
                        }
                        WgslTokenKind::ShiftRight => {
                            // Split `>>` into `>` (TemplateArgsEnd) and `>` (re-evaluated!)
                            let first_span = Span::new(span.start, span.start + 1, span.line, span.col);
                            let second_span = Span::new(span.start + 1, span.end, span.line, span.col + 1);
                            tokens[i] = WgslToken::new(WgslTokenKind::TemplateArgsEnd, first_span);
                            tokens.insert(i + 1, WgslToken::new(WgslTokenKind::Greater, second_span));
                            i += 1;
                        }
                        WgslTokenKind::ShiftRightEqual => {
                            // Split `>>=` into `>` (TemplateArgsEnd) and `>=` (re-evaluated!)
                            let first_span = Span::new(span.start, span.start + 1, span.line, span.col);
                            let second_span = Span::new(span.start + 1, span.end, span.line, span.col + 1);
                            tokens[i] = WgslToken::new(WgslTokenKind::TemplateArgsEnd, first_span);
                            tokens.insert(i + 1, WgslToken::new(WgslTokenKind::GreaterEqual, second_span));
                            i += 1;
                        }
                        _ => {
                            i += 1;
                        }
                    }
                    continue;
                }
                i += 1;
            }
            WgslTokenKind::LParen | WgslTokenKind::LBracket => {
                nesting_depth += 1;
                i += 1;
            }
            WgslTokenKind::RParen | WgslTokenKind::RBracket => {
                while pending.last().is_some_and(|p| p.nesting_depth == nesting_depth) {
                    pending.pop();
                }
                nesting_depth = nesting_depth.saturating_sub(1);
                i += 1;
            }
            // Expression/statement boundaries that cannot appear directly inside a template list
            WgslTokenKind::Semicolon
            | WgslTokenKind::LBrace
            | WgslTokenKind::RBrace
            | WgslTokenKind::Colon => {
                pending.clear();
                nesting_depth = 0;
                i += 1;
            }
            WgslTokenKind::AmpAmp | WgslTokenKind::PipePipe | WgslTokenKind::Equal => {
                while pending.last().is_some_and(|p| p.nesting_depth == nesting_depth) {
                    pending.pop();
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    tokens
}

// ============================================================================
// SECTION 3: WGSL AST DEFINITIONS
// ============================================================================

/// WGSL address space (`var<address_space>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddressSpace {
    Function,
    Private,
    Workgroup,
    Uniform,
    Storage,
    Handle,
}

impl AddressSpace {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "function" => Some(Self::Function),
            "private" => Some(Self::Private),
            "workgroup" => Some(Self::Workgroup),
            "uniform" => Some(Self::Uniform),
            "storage" => Some(Self::Storage),
            _ => None,
        }
    }

    pub fn default_access_mode(self) -> AccessMode {
        match self {
            Self::Function | Self::Private | Self::Workgroup => AccessMode::ReadWrite,
            Self::Uniform | Self::Storage | Self::Handle => AccessMode::Read,
        }
    }
}

impl fmt::Display for AddressSpace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Function => write!(f, "function"),
            Self::Private => write!(f, "private"),
            Self::Workgroup => write!(f, "workgroup"),
            Self::Uniform => write!(f, "uniform"),
            Self::Storage => write!(f, "storage"),
            Self::Handle => write!(f, "handle"),
        }
    }
}

/// WGSL memory access mode (`read`, `write`, `read_write`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccessMode {
    Read,
    Write,
    ReadWrite,
}

impl AccessMode {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "read_write" => Some(Self::ReadWrite),
            _ => None,
        }
    }
}

impl fmt::Display for AccessMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read => write!(f, "read"),
            Self::Write => write!(f, "write"),
            Self::ReadWrite => write!(f, "read_write"),
        }
    }
}

/// WGSL built-in values for `@builtin(...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuiltinValue {
    VertexIndex,
    InstanceIndex,
    Position,
    FrontFacing,
    FragDepth,
    SampleIndex,
    SampleMask,
    LocalInvocationId,
    LocalInvocationIndex,
    GlobalInvocationId,
    WorkgroupId,
    NumWorkgroups,
    SubgroupInvocationId,
    SubgroupSize,
    ClipDistances,
}

impl BuiltinValue {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "vertex_index" => Some(Self::VertexIndex),
            "instance_index" => Some(Self::InstanceIndex),
            "position" => Some(Self::Position),
            "front_facing" => Some(Self::FrontFacing),
            "frag_depth" => Some(Self::FragDepth),
            "sample_index" => Some(Self::SampleIndex),
            "sample_mask" => Some(Self::SampleMask),
            "local_invocation_id" => Some(Self::LocalInvocationId),
            "local_invocation_index" => Some(Self::LocalInvocationIndex),
            "global_invocation_id" => Some(Self::GlobalInvocationId),
            "workgroup_id" => Some(Self::WorkgroupId),
            "num_workgroups" => Some(Self::NumWorkgroups),
            "subgroup_invocation_id" => Some(Self::SubgroupInvocationId),
            "subgroup_size" => Some(Self::SubgroupSize),
            "clip_distances" => Some(Self::ClipDistances),
            _ => None,
        }
    }

    /// Whether this built-in value is uniform across all invocations in a workgroup/quad.
    pub fn is_uniform(self) -> bool {
        matches!(self, Self::WorkgroupId | Self::NumWorkgroups | Self::SubgroupSize)
    }

    /// Expected WGSL type for this built-in value.
    pub fn expected_type(self) -> WgslType {
        match self {
            Self::VertexIndex
            | Self::InstanceIndex
            | Self::SampleIndex
            | Self::SampleMask
            | Self::LocalInvocationIndex
            | Self::SubgroupInvocationId
            | Self::SubgroupSize => WgslType::U32,
            Self::Position => WgslType::Vec(4, Box::new(WgslType::F32)),
            Self::FrontFacing => WgslType::Bool,
            Self::FragDepth => WgslType::F32,
            Self::LocalInvocationId
            | Self::GlobalInvocationId
            | Self::WorkgroupId
            | Self::NumWorkgroups => WgslType::Vec(3, Box::new(WgslType::U32)),
            Self::ClipDistances => WgslType::Array {
                elem: Box::new(WgslType::F32),
                count: Some(8),
                stride: 4,
            },
        }
    }
}

/// WGSL interpolation type for `@interpolate(type, sampling?)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InterpolationType {
    Perspective,
    Linear,
    Flat,
}

impl InterpolationType {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "perspective" => Some(Self::Perspective),
            "linear" => Some(Self::Linear),
            "flat" => Some(Self::Flat),
            _ => None,
        }
    }
}

/// WGSL interpolation sampling mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InterpolationSampling {
    Center,
    Centroid,
    Sample,
    First,
    Either,
}

impl InterpolationSampling {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "center" => Some(Self::Center),
            "centroid" => Some(Self::Centroid),
            "sample" => Some(Self::Sample),
            "first" => Some(Self::First),
            "either" => Some(Self::Either),
            _ => None,
        }
    }
}

/// WGSL storage texture texel formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TexelFormat {
    Rgba8Unorm,
    Rgba8Snorm,
    Rgba8Uint,
    Rgba8Sint,
    Rgba16Uint,
    Rgba16Sint,
    Rgba16Float,
    R32Uint,
    R32Sint,
    R32Float,
    Rg32Uint,
    Rg32Sint,
    Rg32Float,
    Rgba32Uint,
    Rgba32Sint,
    Rgba32Float,
    Bgra8Unorm,
}

impl TexelFormat {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "rgba8unorm" => Some(Self::Rgba8Unorm),
            "rgba8snorm" => Some(Self::Rgba8Snorm),
            "rgba8uint" => Some(Self::Rgba8Uint),
            "rgba8sint" => Some(Self::Rgba8Sint),
            "rgba16uint" => Some(Self::Rgba16Uint),
            "rgba16sint" => Some(Self::Rgba16Sint),
            "rgba16float" => Some(Self::Rgba16Float),
            "r32uint" => Some(Self::R32Uint),
            "r32sint" => Some(Self::R32Sint),
            "r32float" => Some(Self::R32Float),
            "rg32uint" => Some(Self::Rg32Uint),
            "rg32sint" => Some(Self::Rg32Sint),
            "rg32float" => Some(Self::Rg32Float),
            "rgba32uint" => Some(Self::Rgba32Uint),
            "rgba32sint" => Some(Self::Rgba32Sint),
            "rgba32float" => Some(Self::Rgba32Float),
            "bgra8unorm" => Some(Self::Bgra8Unorm),
            _ => None,
        }
    }

    /// Channel scalar type for `textureLoad` / `textureStore`.
    pub fn channel_type(self) -> WgslType {
        match self {
            Self::Rgba8Uint
            | Self::Rgba16Uint
            | Self::R32Uint
            | Self::Rg32Uint
            | Self::Rgba32Uint => WgslType::U32,
            Self::Rgba8Sint
            | Self::Rgba16Sint
            | Self::R32Sint
            | Self::Rg32Sint
            | Self::Rgba32Sint => WgslType::I32,
            _ => WgslType::F32,
        }
    }
}

/// WGSL shader entry-point stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Vertex,
    Fragment,
    Compute,
}

/// WGSL `@attribute` AST node.
#[derive(Clone, Debug, PartialEq)]
pub struct WgslAttribute {
    pub kind: WgslAttrKind,
    pub span: Span,
}

/// Supported WGSL attribute kinds.
#[derive(Clone, Debug, PartialEq)]
pub enum WgslAttrKind {
    Vertex,
    Fragment,
    Compute,
    Group(WgslExpr),
    Binding(WgslExpr),
    Location(WgslExpr),
    BlendSrc(WgslExpr),
    Builtin(BuiltinValue),
    WorkgroupSize {
        x: Box<WgslExpr>,
        y: Option<Box<WgslExpr>>,
        z: Option<Box<WgslExpr>>,
    },
    Align(WgslExpr),
    Size(WgslExpr),
    Interpolate {
        kind: InterpolationType,
        sampling: Option<InterpolationSampling>,
    },
    Invariant,
    MustUse,
    Id(WgslExpr),
    Diagnostic(String, String),
}

/// WGSL `enable` directive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnableDirective {
    pub extensions: Vec<String>,
    pub span: Span,
}

/// WGSL `requires` directive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequiresDirective {
    pub extensions: Vec<String>,
    pub span: Span,
}

/// WGSL `diagnostic` directive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnosticDirective {
    pub severity: String,
    pub rule: String,
    pub span: Span,
}

/// Root WGSL translation unit AST.
#[derive(Clone, Debug, PartialEq)]
pub struct WgslModule {
    pub enables: Vec<EnableDirective>,
    pub requires: Vec<RequiresDirective>,
    pub diagnostics: Vec<DiagnosticDirective>,
    pub decls: Vec<WgslDecl>,
}

/// Top-level WGSL module declaration.
#[derive(Clone, Debug, PartialEq)]
pub enum WgslDecl {
    Struct(StructDecl),
    TypeAlias(TypeAliasDecl),
    GlobalVar(GlobalVarDecl),
    GlobalConst(GlobalConstDecl),
    Override(OverrideDecl),
    Function(FunctionDecl),
    ConstAssert(ConstAssertDecl),
}

/// WGSL `struct` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct StructDecl {
    pub name: String,
    pub members: Vec<StructMember>,
    pub span: Span,
}

/// Member of a WGSL `struct`.
#[derive(Clone, Debug, PartialEq)]
pub struct StructMember {
    pub attrs: Vec<WgslAttribute>,
    pub name: String,
    pub ty: WgslTypeExpr,
    pub span: Span,
}

/// WGSL `alias Name = Type;` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeAliasDecl {
    pub name: String,
    pub ty: WgslTypeExpr,
    pub span: Span,
}

/// WGSL module-scope `var<space, access> name: Type = init;` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct GlobalVarDecl {
    pub attrs: Vec<WgslAttribute>,
    pub address_space: Option<AddressSpace>,
    pub access_mode: Option<AccessMode>,
    pub name: String,
    pub ty: Option<WgslTypeExpr>,
    pub init: Option<WgslExpr>,
    pub span: Span,
}

/// WGSL module-scope `const name: Type = expr;` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct GlobalConstDecl {
    pub name: String,
    pub ty: Option<WgslTypeExpr>,
    pub init: WgslExpr,
    pub span: Span,
}

/// WGSL pipeline-overridable constant `override name: Type = expr;` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct OverrideDecl {
    pub attrs: Vec<WgslAttribute>,
    pub name: String,
    pub ty: Option<WgslTypeExpr>,
    pub init: Option<WgslExpr>,
    pub span: Span,
}

/// WGSL `const_assert expr;` declaration or statement.
#[derive(Clone, Debug, PartialEq)]
pub struct ConstAssertDecl {
    pub expr: WgslExpr,
    pub span: Span,
}

/// WGSL function parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionParam {
    pub attrs: Vec<WgslAttribute>,
    pub name: String,
    pub ty: WgslTypeExpr,
    pub span: Span,
}

/// WGSL function declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionDecl {
    pub attrs: Vec<WgslAttribute>,
    pub name: String,
    pub params: Vec<FunctionParam>,
    pub return_attrs: Vec<WgslAttribute>,
    pub return_ty: Option<WgslTypeExpr>,
    pub body: Vec<WgslStmt>,
    pub span: Span,
}

/// Syntactic type expression in WGSL.
#[derive(Clone, Debug, PartialEq)]
pub struct WgslTypeExpr {
    pub name: String,
    pub template_args: Vec<WgslTemplateArg>,
    pub span: Span,
}

/// Argument inside a WGSL template list `<...>`.
#[derive(Clone, Debug, PartialEq)]
pub enum WgslTemplateArg {
    Type(WgslTypeExpr),
    Expr(WgslExpr),
    AddressSpace(AddressSpace),
    AccessMode(AccessMode),
    TexelFormat(TexelFormat),
}

/// WGSL statement AST node.
#[derive(Clone, Debug, PartialEq)]
pub enum WgslStmt {
    Block(Vec<WgslStmt>, Span),
    Var {
        address_space: Option<AddressSpace>,
        name: String,
        ty: Option<WgslTypeExpr>,
        init: Option<WgslExpr>,
        span: Span,
    },
    Let {
        name: String,
        ty: Option<WgslTypeExpr>,
        init: WgslExpr,
        span: Span,
    },
    Const {
        name: String,
        ty: Option<WgslTypeExpr>,
        init: WgslExpr,
        span: Span,
    },
    Assign {
        lhs: WgslExpr,
        rhs: WgslExpr,
        span: Span,
    },
    CompoundAssign {
        lhs: WgslExpr,
        op: CompoundOp,
        rhs: WgslExpr,
        span: Span,
    },
    Increment {
        target: WgslExpr,
        span: Span,
    },
    Decrement {
        target: WgslExpr,
        span: Span,
    },
    PhonyAssign {
        rhs: WgslExpr,
        span: Span,
    },
    If {
        cond: WgslExpr,
        then_body: Vec<WgslStmt>,
        else_branch: Option<Box<WgslStmt>>,
        span: Span,
    },
    Switch {
        selector: WgslExpr,
        cases: Vec<SwitchCase>,
        span: Span,
    },
    Loop {
        body: Vec<WgslStmt>,
        continuing: Option<ContinuingBlock>,
        span: Span,
    },
    For {
        init: Option<Box<WgslStmt>>,
        cond: Option<WgslExpr>,
        update: Option<Box<WgslStmt>>,
        body: Vec<WgslStmt>,
        span: Span,
    },
    While {
        cond: WgslExpr,
        body: Vec<WgslStmt>,
        span: Span,
    },
    Break(Span),
    Continue(Span),
    Return {
        value: Option<WgslExpr>,
        span: Span,
    },
    Discard(Span),
    Call {
        expr: WgslExpr,
        span: Span,
    },
    ConstAssert(ConstAssertDecl),
    Empty(Span),
}

/// A `case` or `default` clause inside a WGSL `switch` statement.
#[derive(Clone, Debug, PartialEq)]
pub struct SwitchCase {
    /// Empty selectors list represents `default`.
    pub selectors: Vec<Option<WgslExpr>>,
    pub body: Vec<WgslStmt>,
    pub span: Span,
}

/// Optional `continuing { ... break if cond; }` block inside a `loop`.
#[derive(Clone, Debug, PartialEq)]
pub struct ContinuingBlock {
    pub body: Vec<WgslStmt>,
    pub break_if: Option<WgslExpr>,
    pub span: Span,
}

/// Compound assignment operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompoundOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

impl CompoundOp {
    pub fn to_binary_op(self) -> BinaryOp {
        match self {
            Self::Add => BinaryOp::Add,
            Self::Sub => BinaryOp::Sub,
            Self::Mul => BinaryOp::Mul,
            Self::Div => BinaryOp::Div,
            Self::Rem => BinaryOp::Rem,
            Self::BitAnd => BinaryOp::BitAnd,
            Self::BitOr => BinaryOp::BitOr,
            Self::BitXor => BinaryOp::BitXor,
            Self::Shl => BinaryOp::Shl,
            Self::Shr => BinaryOp::Shr,
        }
    }
}

/// Binary operators in WGSL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    LogAnd,
    LogOr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// Unary operators in WGSL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
    Deref,
    AddrOf,
}

/// WGSL expression AST node.
#[derive(Clone, Debug, PartialEq)]
pub struct WgslExpr {
    pub kind: WgslExprKind,
    pub span: Span,
}

impl WgslExpr {
    pub fn new(kind: WgslExprKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Expression variants in WGSL.
#[derive(Clone, Debug, PartialEq)]
pub enum WgslExprKind {
    IntLit(i128, IntSuffix),
    FloatLit(f64, FloatSuffix),
    BoolLit(bool),
    Ident(String),
    Unary {
        op: UnaryOp,
        expr: Box<WgslExpr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<WgslExpr>,
        rhs: Box<WgslExpr>,
    },
    Call {
        callee: String,
        template_args: Vec<WgslTemplateArg>,
        args: Vec<WgslExpr>,
    },
    Bitcast {
        target_ty: WgslTypeExpr,
        expr: Box<WgslExpr>,
    },
    Member {
        base: Box<WgslExpr>,
        member: String,
    },
    Index {
        base: Box<WgslExpr>,
        index: Box<WgslExpr>,
    },
    Paren(Box<WgslExpr>),
}

// ============================================================================
// SECTION 4: WGSL RECURSIVE-DESCENT PARSER
// ============================================================================

const MAX_PARSE_DEPTH: u32 = 128;

/// Recursive-descent WGSL parser with syntax error recovery and recursion limits.
pub struct WgslParser {
    tokens: Vec<WgslToken>,
    pos: usize,
    errors: Vec<WgslError>,
    depth: u32,
}

impl WgslParser {
    /// Creates a new parser from a disambiguated token stream.
    pub fn new(tokens: Vec<WgslToken>) -> Self {
        Self {
            tokens,
            pos: 0,
            errors: Vec::new(),
            depth: 0,
        }
    }

    /// Parses a complete WGSL module.
    pub fn parse_module(&mut self) -> Result<WgslModule, Vec<WgslError>> {
        let mut enables = Vec::new();
        let mut requires = Vec::new();
        let mut diagnostics = Vec::new();
        let mut decls = Vec::new();

        // Parse leading global directives (`enable`, `requires`, `diagnostic`)
        loop {
            match self.peek_kind() {
                WgslTokenKind::KwEnable => {
                    if let Ok(d) = self.parse_enable_directive() {
                        enables.push(d);
                    } else {
                        self.synchronize_top_level();
                    }
                }
                WgslTokenKind::KwRequires => {
                    if let Ok(d) = self.parse_requires_directive() {
                        requires.push(d);
                    } else {
                        self.synchronize_top_level();
                    }
                }
                WgslTokenKind::KwDiagnostic => {
                    if let Ok(d) = self.parse_diagnostic_directive() {
                        diagnostics.push(d);
                    } else {
                        self.synchronize_top_level();
                    }
                }
                _ => break,
            }
        }

        // Parse global declarations
        while !self.is_eof() {
            if matches!(self.peek_kind(), WgslTokenKind::Semicolon) {
                self.advance();
                continue;
            }
            match self.parse_global_decl() {
                Ok(decl) => decls.push(decl),
                Err(err) => {
                    self.errors.push(err);
                    self.synchronize_top_level();
                }
            }
        }

        if !self.errors.is_empty() {
            return Err(std::mem::take(&mut self.errors));
        }

        Ok(WgslModule {
            enables,
            requires,
            diagnostics,
            decls,
        })
    }

    fn peek(&self) -> &WgslToken {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("token stream contains Eof"))
    }

    fn peek_offset(&self, offset: usize) -> &WgslToken {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().expect("token stream contains Eof"))
    }

    fn peek_kind(&self) -> &WgslTokenKind {
        &self.peek().kind
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek_kind(), WgslTokenKind::Eof)
    }

    fn advance(&mut self) -> WgslToken {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn eat(&mut self, expected: &WgslTokenKind) -> Option<WgslToken> {
        if self.peek_kind() == expected {
            Some(self.advance())
        } else {
            None
        }
    }

    fn expect(&mut self, expected: &WgslTokenKind) -> Result<WgslToken, WgslError> {
        if self.peek_kind() == expected {
            Ok(self.advance())
        } else {
            let tok = self.peek();
            Err(WgslError::error(
                DiagnosticPhase::Parser,
                tok.span,
                format!(
                    "expected {}, found {}",
                    expected.describe(),
                    tok.kind.describe()
                ),
            ))
        }
    }

    fn expect_ident(&mut self) -> Result<(String, Span), WgslError> {
        let tok = self.peek().clone();
        match tok.kind {
            WgslTokenKind::Ident(name) => {
                self.advance();
                Ok((name, tok.span))
            }
            _ => Err(WgslError::error(
                DiagnosticPhase::Parser,
                tok.span,
                format!("expected identifier, found {}", tok.kind.describe()),
            )),
        }
    }

    fn enter_recursion(&mut self, span: Span) -> Result<(), WgslError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            self.depth -= 1;
            return Err(WgslError::error(
                DiagnosticPhase::Parser,
                span,
                "maximum nesting depth exceeded while parsing WGSL",
            ));
        }
        Ok(())
    }

    fn leave_recursion(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn synchronize_top_level(&mut self) {
        let mut brace_depth: u32 = 0;
        while !self.is_eof() {
            match self.peek_kind() {
                WgslTokenKind::LBrace => {
                    brace_depth += 1;
                    self.advance();
                }
                WgslTokenKind::RBrace => {
                    self.advance();
                    if brace_depth == 0 {
                        return;
                    }
                    brace_depth -= 1;
                    if brace_depth == 0 {
                        return;
                    }
                }
                WgslTokenKind::Semicolon if brace_depth == 0 => {
                    self.advance();
                    return;
                }
                WgslTokenKind::At
                | WgslTokenKind::KwFn
                | WgslTokenKind::KwStruct
                | WgslTokenKind::KwAlias
                | WgslTokenKind::KwVar
                | WgslTokenKind::KwConst
                | WgslTokenKind::KwOverride
                | WgslTokenKind::KwConstAssert
                    if brace_depth == 0 =>
                {
                    return;
                }
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn synchronize_stmt(&mut self) {
        while !self.is_eof() {
            match self.peek_kind() {
                WgslTokenKind::Semicolon => {
                    self.advance();
                    return;
                }
                WgslTokenKind::RBrace => return,
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn parse_enable_directive(&mut self) -> Result<EnableDirective, WgslError> {
        let start = self.expect(&WgslTokenKind::KwEnable)?.span;
        let mut extensions = Vec::new();
        loop {
            let (ext, _) = self.expect_ident()?;
            extensions.push(ext);
            if self.eat(&WgslTokenKind::Comma).is_none() {
                break;
            }
            if matches!(self.peek_kind(), WgslTokenKind::Semicolon) {
                break;
            }
        }
        let end = self.expect(&WgslTokenKind::Semicolon)?.span;
        Ok(EnableDirective {
            extensions,
            span: start.merge(end),
        })
    }

    fn parse_requires_directive(&mut self) -> Result<RequiresDirective, WgslError> {
        let start = self.expect(&WgslTokenKind::KwRequires)?.span;
        let mut extensions = Vec::new();
        loop {
            let (ext, _) = self.expect_ident()?;
            extensions.push(ext);
            if self.eat(&WgslTokenKind::Comma).is_none() {
                break;
            }
            if matches!(self.peek_kind(), WgslTokenKind::Semicolon) {
                break;
            }
        }
        let end = self.expect(&WgslTokenKind::Semicolon)?.span;
        Ok(RequiresDirective {
            extensions,
            span: start.merge(end),
        })
    }

    fn parse_diagnostic_directive(&mut self) -> Result<DiagnosticDirective, WgslError> {
        let start = self.expect(&WgslTokenKind::KwDiagnostic)?.span;
        self.expect(&WgslTokenKind::LParen)?;
        let (severity, _) = self.expect_ident()?;
        self.expect(&WgslTokenKind::Comma)?;
        let (mut rule, _) = self.expect_ident()?;
        if self.eat(&WgslTokenKind::Dot).is_some() {
            let (sub, _) = self.expect_ident()?;
            rule.push('.');
            rule.push_str(&sub);
        }
        self.eat(&WgslTokenKind::Comma);
        self.expect(&WgslTokenKind::RParen)?;
        let end = self.expect(&WgslTokenKind::Semicolon)?.span;
        Ok(DiagnosticDirective {
            severity,
            rule,
            span: start.merge(end),
        })
    }

    fn parse_attributes(&mut self) -> Result<Vec<WgslAttribute>, WgslError> {
        let mut attrs = Vec::new();
        while matches!(self.peek_kind(), WgslTokenKind::At) {
            attrs.push(self.parse_attribute()?);
        }
        Ok(attrs)
    }

    fn parse_attribute(&mut self) -> Result<WgslAttribute, WgslError> {
        let at_span = self.expect(&WgslTokenKind::At)?.span;
        // Handle `@diagnostic(...)` where `diagnostic` is a keyword
        if self.eat(&WgslTokenKind::KwDiagnostic).is_some() {
            self.expect(&WgslTokenKind::LParen)?;
            let (severity, _) = self.expect_ident()?;
            self.expect(&WgslTokenKind::Comma)?;
            let (mut rule, _) = self.expect_ident()?;
            if self.eat(&WgslTokenKind::Dot).is_some() {
                let (sub, _) = self.expect_ident()?;
                rule.push('.');
                rule.push_str(&sub);
            }
            self.eat(&WgslTokenKind::Comma);
            let end = self.expect(&WgslTokenKind::RParen)?.span;
            return Ok(WgslAttribute {
                kind: WgslAttrKind::Diagnostic(severity, rule),
                span: at_span.merge(end),
            });
        }

        let (name, name_span) = self.expect_ident()?;
        match name.as_str() {
            "vertex" => Ok(WgslAttribute {
                kind: WgslAttrKind::Vertex,
                span: at_span.merge(name_span),
            }),
            "fragment" => Ok(WgslAttribute {
                kind: WgslAttrKind::Fragment,
                span: at_span.merge(name_span),
            }),
            "compute" => Ok(WgslAttribute {
                kind: WgslAttrKind::Compute,
                span: at_span.merge(name_span),
            }),
            "invariant" => Ok(WgslAttribute {
                kind: WgslAttrKind::Invariant,
                span: at_span.merge(name_span),
            }),
            "must_use" => Ok(WgslAttribute {
                kind: WgslAttrKind::MustUse,
                span: at_span.merge(name_span),
            }),
            "group" => {
                self.expect(&WgslTokenKind::LParen)?;
                let expr = self.parse_expr()?;
                self.eat(&WgslTokenKind::Comma);
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslAttribute {
                    kind: WgslAttrKind::Group(expr),
                    span: at_span.merge(end),
                })
            }
            "binding" => {
                self.expect(&WgslTokenKind::LParen)?;
                let expr = self.parse_expr()?;
                self.eat(&WgslTokenKind::Comma);
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslAttribute {
                    kind: WgslAttrKind::Binding(expr),
                    span: at_span.merge(end),
                })
            }
            "location" => {
                self.expect(&WgslTokenKind::LParen)?;
                let expr = self.parse_expr()?;
                self.eat(&WgslTokenKind::Comma);
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslAttribute {
                    kind: WgslAttrKind::Location(expr),
                    span: at_span.merge(end),
                })
            }
            "blend_src" => {
                self.expect(&WgslTokenKind::LParen)?;
                let expr = self.parse_expr()?;
                self.eat(&WgslTokenKind::Comma);
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslAttribute {
                    kind: WgslAttrKind::BlendSrc(expr),
                    span: at_span.merge(end),
                })
            }
            "align" => {
                self.expect(&WgslTokenKind::LParen)?;
                let expr = self.parse_expr()?;
                self.eat(&WgslTokenKind::Comma);
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslAttribute {
                    kind: WgslAttrKind::Align(expr),
                    span: at_span.merge(end),
                })
            }
            "size" => {
                self.expect(&WgslTokenKind::LParen)?;
                let expr = self.parse_expr()?;
                self.eat(&WgslTokenKind::Comma);
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslAttribute {
                    kind: WgslAttrKind::Size(expr),
                    span: at_span.merge(end),
                })
            }
            "id" => {
                self.expect(&WgslTokenKind::LParen)?;
                let expr = self.parse_expr()?;
                self.eat(&WgslTokenKind::Comma);
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslAttribute {
                    kind: WgslAttrKind::Id(expr),
                    span: at_span.merge(end),
                })
            }
            "builtin" => {
                self.expect(&WgslTokenKind::LParen)?;
                let (bname, bspan) = self.expect_ident()?;
                let builtin = BuiltinValue::from_name(&bname).ok_or_else(|| {
                    WgslError::error(
                        DiagnosticPhase::Parser,
                        bspan,
                        format!("unknown built-in value `{bname}`"),
                    )
                })?;
                self.eat(&WgslTokenKind::Comma);
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslAttribute {
                    kind: WgslAttrKind::Builtin(builtin),
                    span: at_span.merge(end),
                })
            }
            "workgroup_size" => {
                self.expect(&WgslTokenKind::LParen)?;
                let x = Box::new(self.parse_expr()?);
                let mut y = None;
                let mut z = None;
                if self.eat(&WgslTokenKind::Comma).is_some()
                    && !matches!(self.peek_kind(), WgslTokenKind::RParen)
                {
                    y = Some(Box::new(self.parse_expr()?));
                    if self.eat(&WgslTokenKind::Comma).is_some()
                        && !matches!(self.peek_kind(), WgslTokenKind::RParen)
                    {
                        z = Some(Box::new(self.parse_expr()?));
                        self.eat(&WgslTokenKind::Comma);
                    }
                }
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslAttribute {
                    kind: WgslAttrKind::WorkgroupSize { x, y, z },
                    span: at_span.merge(end),
                })
            }
            "interpolate" => {
                self.expect(&WgslTokenKind::LParen)?;
                let (tname, tspan) = self.expect_ident()?;
                let kind = InterpolationType::from_name(&tname).ok_or_else(|| {
                    WgslError::error(
                        DiagnosticPhase::Parser,
                        tspan,
                        format!("unknown interpolation type `{tname}`"),
                    )
                })?;
                let mut sampling = None;
                if self.eat(&WgslTokenKind::Comma).is_some()
                    && !matches!(self.peek_kind(), WgslTokenKind::RParen)
                {
                    let (sname, sspan) = self.expect_ident()?;
                    sampling = Some(InterpolationSampling::from_name(&sname).ok_or_else(|| {
                        WgslError::error(
                            DiagnosticPhase::Parser,
                            sspan,
                            format!("unknown interpolation sampling `{sname}`"),
                        )
                    })?);
                    self.eat(&WgslTokenKind::Comma);
                }
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslAttribute {
                    kind: WgslAttrKind::Interpolate { kind, sampling },
                    span: at_span.merge(end),
                })
            }
            _ => Err(WgslError::error(
                DiagnosticPhase::Parser,
                at_span.merge(name_span),
                format!("unknown attribute `@{name}`"),
            )),
        }
    }

    fn parse_global_decl(&mut self) -> Result<WgslDecl, WgslError> {
        let attrs = self.parse_attributes()?;
        match self.peek_kind() {
            WgslTokenKind::KwStruct => {
                if !attrs.is_empty() {
                    return Err(WgslError::error(
                        DiagnosticPhase::Parser,
                        attrs[0].span,
                        "attributes are not allowed on `struct` declarations",
                    ));
                }
                Ok(WgslDecl::Struct(self.parse_struct_decl()?))
            }
            WgslTokenKind::KwAlias => {
                if !attrs.is_empty() {
                    return Err(WgslError::error(
                        DiagnosticPhase::Parser,
                        attrs[0].span,
                        "attributes are not allowed on `alias` declarations",
                    ));
                }
                Ok(WgslDecl::TypeAlias(self.parse_type_alias_decl()?))
            }
            WgslTokenKind::KwVar => Ok(WgslDecl::GlobalVar(self.parse_global_var_decl(attrs)?)),
            WgslTokenKind::KwConst => {
                if !attrs.is_empty() {
                    return Err(WgslError::error(
                        DiagnosticPhase::Parser,
                        attrs[0].span,
                        "attributes are not allowed on `const` declarations",
                    ));
                }
                Ok(WgslDecl::GlobalConst(self.parse_global_const_decl()?))
            }
            WgslTokenKind::KwOverride => Ok(WgslDecl::Override(self.parse_override_decl(attrs)?)),
            WgslTokenKind::KwFn => Ok(WgslDecl::Function(self.parse_function_decl(attrs)?)),
            WgslTokenKind::KwConstAssert => {
                if !attrs.is_empty() {
                    return Err(WgslError::error(
                        DiagnosticPhase::Parser,
                        attrs[0].span,
                        "attributes are not allowed on `const_assert`",
                    ));
                }
                Ok(WgslDecl::ConstAssert(self.parse_const_assert()?))
            }
            _ => {
                let tok = self.peek();
                Err(WgslError::error(
                    DiagnosticPhase::Parser,
                    tok.span,
                    format!(
                        "expected top-level declaration (`fn`, `struct`, `var`, `const`, `override`, `alias`), found {}",
                        tok.kind.describe()
                    ),
                ))
            }
        }
    }

    fn parse_struct_decl(&mut self) -> Result<StructDecl, WgslError> {
        let start = self.expect(&WgslTokenKind::KwStruct)?.span;
        let (name, _) = self.expect_ident()?;
        self.expect(&WgslTokenKind::LBrace)?;
        let mut members = Vec::new();
        while !matches!(self.peek_kind(), WgslTokenKind::RBrace | WgslTokenKind::Eof) {
            let member_attrs = self.parse_attributes()?;
            let (member_name, mspan) = self.expect_ident()?;
            self.expect(&WgslTokenKind::Colon)?;
            let member_ty = self.parse_type_expr()?;
            let span = mspan.merge(member_ty.span);
            members.push(StructMember {
                attrs: member_attrs,
                name: member_name,
                ty: member_ty,
                span,
            });
            if self.eat(&WgslTokenKind::Comma).is_none() {
                break;
            }
        }
        let end = self.expect(&WgslTokenKind::RBrace)?.span;
        // Optional trailing semicolon tolerated by some WGSL producers? Standard WGSL does not require it.
        Ok(StructDecl {
            name,
            members,
            span: start.merge(end),
        })
    }

    fn parse_type_alias_decl(&mut self) -> Result<TypeAliasDecl, WgslError> {
        let start = self.expect(&WgslTokenKind::KwAlias)?.span;
        let (name, _) = self.expect_ident()?;
        self.expect(&WgslTokenKind::Equal)?;
        let ty = self.parse_type_expr()?;
        let end = self.expect(&WgslTokenKind::Semicolon)?.span;
        Ok(TypeAliasDecl {
            name,
            ty,
            span: start.merge(end),
        })
    }

    fn parse_var_qualifiers(&mut self) -> Result<(Option<AddressSpace>, Option<AccessMode>), WgslError> {
        if self.eat(&WgslTokenKind::TemplateArgsStart).is_none() {
            return Ok((None, None));
        }
        let (as_name, as_span) = self.expect_ident()?;
        let space = AddressSpace::from_name(&as_name).ok_or_else(|| {
            WgslError::error(
                DiagnosticPhase::Parser,
                as_span,
                format!("unknown address space `{as_name}`"),
            )
        })?;
        let mut access = None;
        if self.eat(&WgslTokenKind::Comma).is_some()
            && !matches!(self.peek_kind(), WgslTokenKind::TemplateArgsEnd)
        {
            let (am_name, am_span) = self.expect_ident()?;
            access = Some(AccessMode::from_name(&am_name).ok_or_else(|| {
                WgslError::error(
                    DiagnosticPhase::Parser,
                    am_span,
                    format!("unknown access mode `{am_name}`"),
                )
            })?);
            self.eat(&WgslTokenKind::Comma);
        }
        self.expect(&WgslTokenKind::TemplateArgsEnd)?;
        Ok((Some(space), access))
    }

    fn parse_global_var_decl(&mut self, attrs: Vec<WgslAttribute>) -> Result<GlobalVarDecl, WgslError> {
        let start = self.expect(&WgslTokenKind::KwVar)?.span;
        let (address_space, access_mode) = self.parse_var_qualifiers()?;
        let (name, _) = self.expect_ident()?;
        let ty = if self.eat(&WgslTokenKind::Colon).is_some() {
            Some(self.parse_type_expr()?)
        } else {
            None
        };
        let init = if self.eat(&WgslTokenKind::Equal).is_some() {
            Some(self.parse_expr()?)
        } else {
            None
        };
        let end = self.expect(&WgslTokenKind::Semicolon)?.span;
        Ok(GlobalVarDecl {
            attrs,
            address_space,
            access_mode,
            name,
            ty,
            init,
            span: start.merge(end),
        })
    }

    fn parse_global_const_decl(&mut self) -> Result<GlobalConstDecl, WgslError> {
        let start = self.expect(&WgslTokenKind::KwConst)?.span;
        let (name, _) = self.expect_ident()?;
        let ty = if self.eat(&WgslTokenKind::Colon).is_some() {
            Some(self.parse_type_expr()?)
        } else {
            None
        };
        self.expect(&WgslTokenKind::Equal)?;
        let init = self.parse_expr()?;
        let end = self.expect(&WgslTokenKind::Semicolon)?.span;
        Ok(GlobalConstDecl {
            name,
            ty,
            init,
            span: start.merge(end),
        })
    }

    fn parse_override_decl(&mut self, attrs: Vec<WgslAttribute>) -> Result<OverrideDecl, WgslError> {
        let start = self.expect(&WgslTokenKind::KwOverride)?.span;
        let (name, _) = self.expect_ident()?;
        let ty = if self.eat(&WgslTokenKind::Colon).is_some() {
            Some(self.parse_type_expr()?)
        } else {
            None
        };
        let init = if self.eat(&WgslTokenKind::Equal).is_some() {
            Some(self.parse_expr()?)
        } else {
            None
        };
        let end = self.expect(&WgslTokenKind::Semicolon)?.span;
        Ok(OverrideDecl {
            attrs,
            name,
            ty,
            init,
            span: start.merge(end),
        })
    }

    fn parse_const_assert(&mut self) -> Result<ConstAssertDecl, WgslError> {
        let start = self.expect(&WgslTokenKind::KwConstAssert)?.span;
        let expr = self.parse_expr()?;
        let end = self.expect(&WgslTokenKind::Semicolon)?.span;
        Ok(ConstAssertDecl {
            expr,
            span: start.merge(end),
        })
    }

    fn parse_function_decl(&mut self, attrs: Vec<WgslAttribute>) -> Result<FunctionDecl, WgslError> {
        let start = self.expect(&WgslTokenKind::KwFn)?.span;
        let (name, _) = self.expect_ident()?;
        self.expect(&WgslTokenKind::LParen)?;
        let mut params = Vec::new();
        while !matches!(self.peek_kind(), WgslTokenKind::RParen | WgslTokenKind::Eof) {
            let pattrs = self.parse_attributes()?;
            let (pname, pspan) = self.expect_ident()?;
            self.expect(&WgslTokenKind::Colon)?;
            let pty = self.parse_type_expr()?;
            let span = pspan.merge(pty.span);
            params.push(FunctionParam {
                attrs: pattrs,
                name: pname,
                ty: pty,
                span,
            });
            if self.eat(&WgslTokenKind::Comma).is_none() {
                break;
            }
        }
        self.expect(&WgslTokenKind::RParen)?;

        let (return_attrs, return_ty) = if self.eat(&WgslTokenKind::Arrow).is_some() {
            let rattrs = self.parse_attributes()?;
            let rty = self.parse_type_expr()?;
            (rattrs, Some(rty))
        } else {
            (Vec::new(), None)
        };

        let (body, body_span) = self.parse_block()?;
        Ok(FunctionDecl {
            attrs,
            name,
            params,
            return_attrs,
            return_ty,
            body,
            span: start.merge(body_span),
        })
    }

    fn parse_type_expr(&mut self) -> Result<WgslTypeExpr, WgslError> {
        let (name, start_span) = self.expect_ident()?;
        let mut end_span = start_span;
        let mut template_args = Vec::new();

        if self.eat(&WgslTokenKind::TemplateArgsStart).is_some() {
            template_args = self.parse_template_args(&name)?;
            end_span = self.expect(&WgslTokenKind::TemplateArgsEnd)?.span;
        }

        Ok(WgslTypeExpr {
            name,
            template_args,
            span: start_span.merge(end_span),
        })
    }

    fn parse_template_args(&mut self, owner_name: &str) -> Result<Vec<WgslTemplateArg>, WgslError> {
        let mut args = Vec::new();
        let mut arg_idx = 0usize;
        while !matches!(
            self.peek_kind(),
            WgslTokenKind::TemplateArgsEnd | WgslTokenKind::Eof
        ) {
            let arg = if owner_name == "ptr" && arg_idx == 0 {
                let (n, sp) = self.expect_ident()?;
                let space = AddressSpace::from_name(&n).ok_or_else(|| {
                    WgslError::error(
                        DiagnosticPhase::Parser,
                        sp,
                        format!("expected address space in `ptr<...>`, found `{n}`"),
                    )
                })?;
                WgslTemplateArg::AddressSpace(space)
            } else if owner_name == "ptr" && arg_idx == 2 {
                let (n, sp) = self.expect_ident()?;
                let mode = AccessMode::from_name(&n).ok_or_else(|| {
                    WgslError::error(
                        DiagnosticPhase::Parser,
                        sp,
                        format!("expected access mode in `ptr<...>`, found `{n}`"),
                    )
                })?;
                WgslTemplateArg::AccessMode(mode)
            } else if owner_name.starts_with("texture_storage_") && arg_idx == 0 {
                let (n, sp) = self.expect_ident()?;
                let fmt = TexelFormat::from_name(&n).ok_or_else(|| {
                    WgslError::error(
                        DiagnosticPhase::Parser,
                        sp,
                        format!("unknown storage texture format `{n}`"),
                    )
                })?;
                WgslTemplateArg::TexelFormat(fmt)
            } else if owner_name.starts_with("texture_storage_") && arg_idx == 1 {
                let (n, sp) = self.expect_ident()?;
                let mode = AccessMode::from_name(&n).ok_or_else(|| {
                    WgslError::error(
                        DiagnosticPhase::Parser,
                        sp,
                        format!("expected access mode in storage texture, found `{n}`"),
                    )
                })?;
                WgslTemplateArg::AccessMode(mode)
            } else if owner_name == "array" && arg_idx == 1 {
                WgslTemplateArg::Expr(self.parse_expr()?)
            } else {
                // Distinguish between type arg vs expression arg
                match self.peek_kind() {
                    WgslTokenKind::Ident(_) => {
                        let ty = self.parse_type_expr()?;
                        WgslTemplateArg::Type(ty)
                    }
                    _ => WgslTemplateArg::Expr(self.parse_expr()?),
                }
            };
            args.push(arg);
            arg_idx += 1;
            if self.eat(&WgslTokenKind::Comma).is_none() {
                break;
            }
        }
        Ok(args)
    }

    fn parse_block(&mut self) -> Result<(Vec<WgslStmt>, Span), WgslError> {
        let start = self.expect(&WgslTokenKind::LBrace)?.span;
        self.enter_recursion(start)?;
        let mut stmts = Vec::new();
        while !matches!(self.peek_kind(), WgslTokenKind::RBrace | WgslTokenKind::Eof) {
            match self.parse_stmt() {
                Ok(stmt) => stmts.push(stmt),
                Err(err) => {
                    self.errors.push(err);
                    self.synchronize_stmt();
                }
            }
        }
        self.leave_recursion();
        let end = self.expect(&WgslTokenKind::RBrace)?.span;
        Ok((stmts, start.merge(end)))
    }

    fn parse_stmt(&mut self) -> Result<WgslStmt, WgslError> {
        match self.peek_kind() {
            WgslTokenKind::Semicolon => {
                let sp = self.advance().span;
                Ok(WgslStmt::Empty(sp))
            }
            WgslTokenKind::LBrace => {
                let (stmts, sp) = self.parse_block()?;
                Ok(WgslStmt::Block(stmts, sp))
            }
            WgslTokenKind::KwVar => {
                let stmt = self.parse_local_var_stmt(true)?;
                Ok(stmt)
            }
            WgslTokenKind::KwLet => self.parse_let_stmt(true),
            WgslTokenKind::KwConst => self.parse_local_const_stmt(),
            WgslTokenKind::KwIf => self.parse_if_stmt(),
            WgslTokenKind::KwSwitch => self.parse_switch_stmt(),
            WgslTokenKind::KwLoop => self.parse_loop_stmt(),
            WgslTokenKind::KwFor => self.parse_for_stmt(),
            WgslTokenKind::KwWhile => self.parse_while_stmt(),
            WgslTokenKind::KwBreak => {
                let start = self.advance().span;
                let end = self.expect(&WgslTokenKind::Semicolon)?.span;
                Ok(WgslStmt::Break(start.merge(end)))
            }
            WgslTokenKind::KwContinue => {
                let start = self.advance().span;
                let end = self.expect(&WgslTokenKind::Semicolon)?.span;
                Ok(WgslStmt::Continue(start.merge(end)))
            }
            WgslTokenKind::KwDiscard => {
                let start = self.advance().span;
                let end = self.expect(&WgslTokenKind::Semicolon)?.span;
                Ok(WgslStmt::Discard(start.merge(end)))
            }
            WgslTokenKind::KwReturn => {
                let start = self.advance().span;
                if let Some(semi) = self.eat(&WgslTokenKind::Semicolon) {
                    Ok(WgslStmt::Return {
                        value: None,
                        span: start.merge(semi.span),
                    })
                } else {
                    let value = self.parse_expr()?;
                    let end = self.expect(&WgslTokenKind::Semicolon)?.span;
                    Ok(WgslStmt::Return {
                        value: Some(value),
                        span: start.merge(end),
                    })
                }
            }
            WgslTokenKind::KwConstAssert => {
                Ok(WgslStmt::ConstAssert(self.parse_const_assert()?))
            }
            WgslTokenKind::Underscore => {
                let start = self.advance().span;
                self.expect(&WgslTokenKind::Equal)?;
                let rhs = self.parse_expr()?;
                let end = self.expect(&WgslTokenKind::Semicolon)?.span;
                Ok(WgslStmt::PhonyAssign {
                    rhs,
                    span: start.merge(end),
                })
            }
            _ => self.parse_expr_or_assign_stmt(true),
        }
    }

    fn parse_local_var_stmt(&mut self, require_semi: bool) -> Result<WgslStmt, WgslError> {
        let start = self.expect(&WgslTokenKind::KwVar)?.span;
        let (address_space, _) = self.parse_var_qualifiers()?;
        let (name, mut end) = self.expect_ident()?;
        let ty = if self.eat(&WgslTokenKind::Colon).is_some() {
            let t = self.parse_type_expr()?;
            end = t.span;
            Some(t)
        } else {
            None
        };
        let init = if self.eat(&WgslTokenKind::Equal).is_some() {
            let e = self.parse_expr()?;
            end = e.span;
            Some(e)
        } else {
            None
        };
        if require_semi {
            end = self.expect(&WgslTokenKind::Semicolon)?.span;
        }
        Ok(WgslStmt::Var {
            address_space,
            name,
            ty,
            init,
            span: start.merge(end),
        })
    }

    fn parse_let_stmt(&mut self, require_semi: bool) -> Result<WgslStmt, WgslError> {
        let start = self.expect(&WgslTokenKind::KwLet)?.span;
        let (name, _) = self.expect_ident()?;
        let ty = if self.eat(&WgslTokenKind::Colon).is_some() {
            Some(self.parse_type_expr()?)
        } else {
            None
        };
        self.expect(&WgslTokenKind::Equal)?;
        let init = self.parse_expr()?;
        let end = if require_semi {
            self.expect(&WgslTokenKind::Semicolon)?.span
        } else {
            init.span
        };
        Ok(WgslStmt::Let {
            name,
            ty,
            init,
            span: start.merge(end),
        })
    }

    fn parse_local_const_stmt(&mut self) -> Result<WgslStmt, WgslError> {
        let start = self.expect(&WgslTokenKind::KwConst)?.span;
        let (name, _) = self.expect_ident()?;
        let ty = if self.eat(&WgslTokenKind::Colon).is_some() {
            Some(self.parse_type_expr()?)
        } else {
            None
        };
        self.expect(&WgslTokenKind::Equal)?;
        let init = self.parse_expr()?;
        let end = self.expect(&WgslTokenKind::Semicolon)?.span;
        Ok(WgslStmt::Const {
            name,
            ty,
            init,
            span: start.merge(end),
        })
    }

    fn parse_expr_or_assign_stmt(&mut self, require_semi: bool) -> Result<WgslStmt, WgslError> {
        let lhs = self.parse_expr()?;
        let start = lhs.span;

        if self.eat(&WgslTokenKind::Equal).is_some() {
            let rhs = self.parse_expr()?;
            let end = if require_semi {
                self.expect(&WgslTokenKind::Semicolon)?.span
            } else {
                rhs.span
            };
            return Ok(WgslStmt::Assign {
                lhs,
                rhs,
                span: start.merge(end),
            });
        }

        if let Some(op) = self.eat_compound_op() {
            let rhs = self.parse_expr()?;
            let end = if require_semi {
                self.expect(&WgslTokenKind::Semicolon)?.span
            } else {
                rhs.span
            };
            return Ok(WgslStmt::CompoundAssign {
                lhs,
                op,
                rhs,
                span: start.merge(end),
            });
        }

        if let Some(pp) = self.eat(&WgslTokenKind::PlusPlus) {
            let end = if require_semi {
                self.expect(&WgslTokenKind::Semicolon)?.span
            } else {
                pp.span
            };
            return Ok(WgslStmt::Increment {
                target: lhs,
                span: start.merge(end),
            });
        }

        if let Some(mm) = self.eat(&WgslTokenKind::MinusMinus) {
            let end = if require_semi {
                self.expect(&WgslTokenKind::Semicolon)?.span
            } else {
                mm.span
            };
            return Ok(WgslStmt::Decrement {
                target: lhs,
                span: start.merge(end),
            });
        }

        let end = if require_semi {
            self.expect(&WgslTokenKind::Semicolon)?.span
        } else {
            lhs.span
        };
        if !matches!(lhs.kind, WgslExprKind::Call { .. }) {
            return Err(WgslError::error(
                DiagnosticPhase::Parser,
                start.merge(end),
                "expression statement must be a function call or assignment",
            ));
        }
        Ok(WgslStmt::Call {
            expr: lhs,
            span: start.merge(end),
        })
    }

    fn eat_compound_op(&mut self) -> Option<CompoundOp> {
        let op = match self.peek_kind() {
            WgslTokenKind::PlusEqual => CompoundOp::Add,
            WgslTokenKind::MinusEqual => CompoundOp::Sub,
            WgslTokenKind::StarEqual => CompoundOp::Mul,
            WgslTokenKind::SlashEqual => CompoundOp::Div,
            WgslTokenKind::PercentEqual => CompoundOp::Rem,
            WgslTokenKind::AmpEqual => CompoundOp::BitAnd,
            WgslTokenKind::PipeEqual => CompoundOp::BitOr,
            WgslTokenKind::CaretEqual => CompoundOp::BitXor,
            WgslTokenKind::ShiftLeftEqual => CompoundOp::Shl,
            WgslTokenKind::ShiftRightEqual => CompoundOp::Shr,
            _ => return None,
        };
        self.advance();
        Some(op)
    }

    fn parse_if_stmt(&mut self) -> Result<WgslStmt, WgslError> {
        let start = self.expect(&WgslTokenKind::KwIf)?.span;
        self.enter_recursion(start)?;
        let cond = self.parse_expr()?;
        let (then_body, mut end) = self.parse_block()?;
        let else_branch = if self.eat(&WgslTokenKind::KwElse).is_some() {
            if matches!(self.peek_kind(), WgslTokenKind::KwIf) {
                let elif = self.parse_if_stmt()?;
                if let WgslStmt::If { span, .. } = &elif {
                    end = *span;
                }
                Some(Box::new(elif))
            } else {
                let (ebody, espan) = self.parse_block()?;
                end = espan;
                Some(Box::new(WgslStmt::Block(ebody, espan)))
            }
        } else {
            None
        };
        self.leave_recursion();
        Ok(WgslStmt::If {
            cond,
            then_body,
            else_branch,
            span: start.merge(end),
        })
    }

    fn parse_switch_stmt(&mut self) -> Result<WgslStmt, WgslError> {
        let start = self.expect(&WgslTokenKind::KwSwitch)?.span;
        self.enter_recursion(start)?;
        let selector = self.parse_expr()?;
        self.expect(&WgslTokenKind::LBrace)?;
        let mut cases = Vec::new();
        while !matches!(self.peek_kind(), WgslTokenKind::RBrace | WgslTokenKind::Eof) {
            let case_start = self.peek().span;
            let mut selectors = Vec::new();
            if self.eat(&WgslTokenKind::KwDefault).is_some() {
                selectors.push(None);
                self.eat(&WgslTokenKind::Colon);
            } else {
                self.expect(&WgslTokenKind::KwCase)?;
                loop {
                    if self.eat(&WgslTokenKind::KwDefault).is_some() {
                        selectors.push(None);
                    } else {
                        selectors.push(Some(self.parse_expr()?));
                    }
                    if self.eat(&WgslTokenKind::Comma).is_none() {
                        break;
                    }
                    if matches!(
                        self.peek_kind(),
                        WgslTokenKind::Colon | WgslTokenKind::LBrace
                    ) {
                        break;
                    }
                }
                self.eat(&WgslTokenKind::Colon);
            }
            let (body, body_span) = self.parse_block()?;
            cases.push(SwitchCase {
                selectors,
                body,
                span: case_start.merge(body_span),
            });
        }
        self.leave_recursion();
        let end = self.expect(&WgslTokenKind::RBrace)?.span;
        Ok(WgslStmt::Switch {
            selector,
            cases,
            span: start.merge(end),
        })
    }

    fn parse_loop_stmt(&mut self) -> Result<WgslStmt, WgslError> {
        let start = self.expect(&WgslTokenKind::KwLoop)?.span;
        self.enter_recursion(start)?;
        self.expect(&WgslTokenKind::LBrace)?;
        let mut body = Vec::new();
        let mut continuing = None;
        while !matches!(self.peek_kind(), WgslTokenKind::RBrace | WgslTokenKind::Eof) {
            if matches!(self.peek_kind(), WgslTokenKind::KwContinuing) {
                continuing = Some(self.parse_continuing_block()?);
                break;
            }
            body.push(self.parse_stmt()?);
        }
        self.leave_recursion();
        let end = self.expect(&WgslTokenKind::RBrace)?.span;
        Ok(WgslStmt::Loop {
            body,
            continuing,
            span: start.merge(end),
        })
    }

    fn parse_continuing_block(&mut self) -> Result<ContinuingBlock, WgslError> {
        let start = self.expect(&WgslTokenKind::KwContinuing)?.span;
        self.expect(&WgslTokenKind::LBrace)?;
        let mut body = Vec::new();
        let mut break_if = None;
        while !matches!(self.peek_kind(), WgslTokenKind::RBrace | WgslTokenKind::Eof) {
            if matches!(self.peek_kind(), WgslTokenKind::KwBreak)
                && matches!(self.peek_offset(1).kind, WgslTokenKind::KwIf)
            {
                self.advance(); // break
                self.advance(); // if
                let cond = self.parse_expr()?;
                self.expect(&WgslTokenKind::Semicolon)?;
                break_if = Some(cond);
                break;
            }
            body.push(self.parse_stmt()?);
        }
        let end = self.expect(&WgslTokenKind::RBrace)?.span;
        Ok(ContinuingBlock {
            body,
            break_if,
            span: start.merge(end),
        })
    }

    fn parse_for_stmt(&mut self) -> Result<WgslStmt, WgslError> {
        let start = self.expect(&WgslTokenKind::KwFor)?.span;
        self.enter_recursion(start)?;
        self.expect(&WgslTokenKind::LParen)?;

        let init = if matches!(self.peek_kind(), WgslTokenKind::Semicolon) {
            None
        } else if matches!(self.peek_kind(), WgslTokenKind::KwVar) {
            Some(Box::new(self.parse_local_var_stmt(false)?))
        } else if matches!(self.peek_kind(), WgslTokenKind::KwLet) {
            Some(Box::new(self.parse_let_stmt(false)?))
        } else {
            Some(Box::new(self.parse_expr_or_assign_stmt(false)?))
        };
        self.expect(&WgslTokenKind::Semicolon)?;

        let cond = if matches!(self.peek_kind(), WgslTokenKind::Semicolon) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(&WgslTokenKind::Semicolon)?;

        let update = if matches!(self.peek_kind(), WgslTokenKind::RParen) {
            None
        } else {
            Some(Box::new(self.parse_expr_or_assign_stmt(false)?))
        };
        self.expect(&WgslTokenKind::RParen)?;

        let (body, end) = self.parse_block()?;
        self.leave_recursion();
        Ok(WgslStmt::For {
            init,
            cond,
            update,
            body,
            span: start.merge(end),
        })
    }

    fn parse_while_stmt(&mut self) -> Result<WgslStmt, WgslError> {
        let start = self.expect(&WgslTokenKind::KwWhile)?.span;
        self.enter_recursion(start)?;
        let cond = self.parse_expr()?;
        let (body, end) = self.parse_block()?;
        self.leave_recursion();
        Ok(WgslStmt::While {
            cond,
            body,
            span: start.merge(end),
        })
    }

    // ---- Expressions with exact WGSL operator precedence ----

    fn parse_expr(&mut self) -> Result<WgslExpr, WgslError> {
        let span = self.peek().span;
        self.enter_recursion(span)?;
        let res = self.parse_logical_or();
        self.leave_recursion();
        res
    }

    fn parse_logical_or(&mut self) -> Result<WgslExpr, WgslError> {
        let depth = self.depth;
        let out = self.parse_logical_or_chain();
        self.depth = depth;
        out
    }

    fn parse_logical_or_chain(&mut self) -> Result<WgslExpr, WgslError> {
        let mut lhs = self.parse_logical_and()?;
        while self.eat(&WgslTokenKind::PipePipe).is_some() {
            let rhs = self.parse_logical_and()?;
            let span = lhs.span.merge(rhs.span);
            lhs = WgslExpr::new(
                WgslExprKind::Binary {
                    op: BinaryOp::LogOr,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
            // `a + b + c` nests one level per operator; later passes recurse that deep.
            self.enter_recursion(span)?;
        }
        Ok(lhs)
    }

    fn parse_logical_and(&mut self) -> Result<WgslExpr, WgslError> {
        let depth = self.depth;
        let out = self.parse_logical_and_chain();
        self.depth = depth;
        out
    }

    fn parse_logical_and_chain(&mut self) -> Result<WgslExpr, WgslError> {
        let mut lhs = self.parse_bitwise_or()?;
        while self.eat(&WgslTokenKind::AmpAmp).is_some() {
            let rhs = self.parse_bitwise_or()?;
            let span = lhs.span.merge(rhs.span);
            lhs = WgslExpr::new(
                WgslExprKind::Binary {
                    op: BinaryOp::LogAnd,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
            // `a + b + c` nests one level per operator; later passes recurse that deep.
            self.enter_recursion(span)?;
        }
        Ok(lhs)
    }

    fn parse_bitwise_or(&mut self) -> Result<WgslExpr, WgslError> {
        let depth = self.depth;
        let out = self.parse_bitwise_or_chain();
        self.depth = depth;
        out
    }

    fn parse_bitwise_or_chain(&mut self) -> Result<WgslExpr, WgslError> {
        let mut lhs = self.parse_bitwise_xor()?;
        while self.eat(&WgslTokenKind::Pipe).is_some() {
            let rhs = self.parse_bitwise_xor()?;
            let span = lhs.span.merge(rhs.span);
            lhs = WgslExpr::new(
                WgslExprKind::Binary {
                    op: BinaryOp::BitOr,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
            // `a + b + c` nests one level per operator; later passes recurse that deep.
            self.enter_recursion(span)?;
        }
        Ok(lhs)
    }

    fn parse_bitwise_xor(&mut self) -> Result<WgslExpr, WgslError> {
        let depth = self.depth;
        let out = self.parse_bitwise_xor_chain();
        self.depth = depth;
        out
    }

    fn parse_bitwise_xor_chain(&mut self) -> Result<WgslExpr, WgslError> {
        let mut lhs = self.parse_bitwise_and()?;
        while self.eat(&WgslTokenKind::Caret).is_some() {
            let rhs = self.parse_bitwise_and()?;
            let span = lhs.span.merge(rhs.span);
            lhs = WgslExpr::new(
                WgslExprKind::Binary {
                    op: BinaryOp::BitXor,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
            // `a + b + c` nests one level per operator; later passes recurse that deep.
            self.enter_recursion(span)?;
        }
        Ok(lhs)
    }

    fn parse_bitwise_and(&mut self) -> Result<WgslExpr, WgslError> {
        let depth = self.depth;
        let out = self.parse_bitwise_and_chain();
        self.depth = depth;
        out
    }

    fn parse_bitwise_and_chain(&mut self) -> Result<WgslExpr, WgslError> {
        let mut lhs = self.parse_relational()?;
        while self.eat(&WgslTokenKind::Amp).is_some() {
            let rhs = self.parse_relational()?;
            let span = lhs.span.merge(rhs.span);
            lhs = WgslExpr::new(
                WgslExprKind::Binary {
                    op: BinaryOp::BitAnd,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
            // `a + b + c` nests one level per operator; later passes recurse that deep.
            self.enter_recursion(span)?;
        }
        Ok(lhs)
    }

    fn parse_relational(&mut self) -> Result<WgslExpr, WgslError> {
        let lhs = self.parse_shift()?;
        let op = match self.peek_kind() {
            WgslTokenKind::EqualEqual => BinaryOp::Eq,
            WgslTokenKind::BangEqual => BinaryOp::Ne,
            WgslTokenKind::Less => BinaryOp::Lt,
            WgslTokenKind::LessEqual => BinaryOp::Le,
            WgslTokenKind::Greater => BinaryOp::Gt,
            WgslTokenKind::GreaterEqual => BinaryOp::Ge,
            _ => return Ok(lhs),
        };
        self.advance();
        let rhs = self.parse_shift()?;
        let span = lhs.span.merge(rhs.span);
        Ok(WgslExpr::new(
            WgslExprKind::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            span,
        ))
    }

    fn parse_shift(&mut self) -> Result<WgslExpr, WgslError> {
        let depth = self.depth;
        let out = self.parse_shift_chain();
        self.depth = depth;
        out
    }

    fn parse_shift_chain(&mut self) -> Result<WgslExpr, WgslError> {
        let mut lhs = self.parse_additive()?;
        loop {
            let op = match self.peek_kind() {
                WgslTokenKind::ShiftLeft => BinaryOp::Shl,
                WgslTokenKind::ShiftRight => BinaryOp::Shr,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_additive()?;
            let span = lhs.span.merge(rhs.span);
            lhs = WgslExpr::new(
                WgslExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
            // `a + b + c` nests one level per operator; later passes recurse that deep.
            self.enter_recursion(span)?;
        }
        Ok(lhs)
    }

    fn parse_additive(&mut self) -> Result<WgslExpr, WgslError> {
        let depth = self.depth;
        let out = self.parse_additive_chain();
        self.depth = depth;
        out
    }

    fn parse_additive_chain(&mut self) -> Result<WgslExpr, WgslError> {
        let mut lhs = self.parse_multiplicative()?;
        loop {
            let op = match self.peek_kind() {
                WgslTokenKind::Plus => BinaryOp::Add,
                WgslTokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_multiplicative()?;
            let span = lhs.span.merge(rhs.span);
            lhs = WgslExpr::new(
                WgslExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
            // `a + b + c` nests one level per operator; later passes recurse that deep.
            self.enter_recursion(span)?;
        }
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> Result<WgslExpr, WgslError> {
        let depth = self.depth;
        let out = self.parse_multiplicative_chain();
        self.depth = depth;
        out
    }

    fn parse_multiplicative_chain(&mut self) -> Result<WgslExpr, WgslError> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek_kind() {
                WgslTokenKind::Star => BinaryOp::Mul,
                WgslTokenKind::Slash => BinaryOp::Div,
                WgslTokenKind::Percent => BinaryOp::Rem,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_unary()?;
            let span = lhs.span.merge(rhs.span);
            lhs = WgslExpr::new(
                WgslExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            );
            // `a + b + c` nests one level per operator; later passes recurse that deep.
            self.enter_recursion(span)?;
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<WgslExpr, WgslError> {
        let op = match self.peek_kind() {
            WgslTokenKind::Minus => Some(UnaryOp::Neg),
            WgslTokenKind::Bang => Some(UnaryOp::Not),
            WgslTokenKind::Tilde => Some(UnaryOp::BitNot),
            WgslTokenKind::Star => Some(UnaryOp::Deref),
            WgslTokenKind::Amp => Some(UnaryOp::AddrOf),
            _ => None,
        };
        if let Some(op) = op {
            let start = self.advance().span;
            let expr = self.parse_unary()?;
            let span = start.merge(expr.span);
            return Ok(WgslExpr::new(
                WgslExprKind::Unary {
                    op,
                    expr: Box::new(expr),
                },
                span,
            ));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<WgslExpr, WgslError> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.eat(&WgslTokenKind::Dot).is_some() {
                let (member, mspan) = self.expect_ident()?;
                let span = expr.span.merge(mspan);
                expr = WgslExpr::new(
                    WgslExprKind::Member {
                        base: Box::new(expr),
                        member,
                    },
                    span,
                );
            } else if self.eat(&WgslTokenKind::LBracket).is_some() {
                let index = self.parse_expr()?;
                let end = self.expect(&WgslTokenKind::RBracket)?.span;
                let span = expr.span.merge(end);
                expr = WgslExpr::new(
                    WgslExprKind::Index {
                        base: Box::new(expr),
                        index: Box::new(index),
                    },
                    span,
                );
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<WgslExpr, WgslError> {
        let tok = self.peek().clone();
        match tok.kind {
            WgslTokenKind::IntLiteral(v, suffix) => {
                self.advance();
                Ok(WgslExpr::new(WgslExprKind::IntLit(v, suffix), tok.span))
            }
            WgslTokenKind::FloatLiteral(v, suffix) => {
                self.advance();
                Ok(WgslExpr::new(WgslExprKind::FloatLit(v, suffix), tok.span))
            }
            WgslTokenKind::KwTrue => {
                self.advance();
                Ok(WgslExpr::new(WgslExprKind::BoolLit(true), tok.span))
            }
            WgslTokenKind::KwFalse => {
                self.advance();
                Ok(WgslExpr::new(WgslExprKind::BoolLit(false), tok.span))
            }
            WgslTokenKind::LParen => {
                let start = self.advance().span;
                let inner = self.parse_expr()?;
                let end = self.expect(&WgslTokenKind::RParen)?.span;
                Ok(WgslExpr::new(
                    WgslExprKind::Paren(Box::new(inner)),
                    start.merge(end),
                ))
            }
            WgslTokenKind::Ident(name) => {
                self.advance();
                // Special case: `bitcast<T>(expr)`
                if name == "bitcast"
                    && matches!(self.peek_kind(), WgslTokenKind::TemplateArgsStart)
                {
                    self.advance();
                    let target_ty = self.parse_type_expr()?;
                    self.expect(&WgslTokenKind::TemplateArgsEnd)?;
                    self.expect(&WgslTokenKind::LParen)?;
                    let inner = self.parse_expr()?;
                    let end = self.expect(&WgslTokenKind::RParen)?.span;
                    return Ok(WgslExpr::new(
                        WgslExprKind::Bitcast {
                            target_ty,
                            expr: Box::new(inner),
                        },
                        tok.span.merge(end),
                    ));
                }

                // Template arguments on call/constructor: `vec4<f32>(...)` or `array<u32, 4>(...)`
                let template_args = if self.eat(&WgslTokenKind::TemplateArgsStart).is_some() {
                    let args = self.parse_template_args(&name)?;
                    self.expect(&WgslTokenKind::TemplateArgsEnd)?;
                    args
                } else {
                    Vec::new()
                };

                if self.eat(&WgslTokenKind::LParen).is_some() {
                    let mut args = Vec::new();
                    while !matches!(self.peek_kind(), WgslTokenKind::RParen | WgslTokenKind::Eof) {
                        args.push(self.parse_expr()?);
                        if self.eat(&WgslTokenKind::Comma).is_none() {
                            break;
                        }
                    }
                    let end = self.expect(&WgslTokenKind::RParen)?.span;
                    return Ok(WgslExpr::new(
                        WgslExprKind::Call {
                            callee: name,
                            template_args,
                            args,
                        },
                        tok.span.merge(end),
                    ));
                }

                if !template_args.is_empty() {
                    return Err(WgslError::error(
                        DiagnosticPhase::Parser,
                        tok.span,
                        format!("template type `{name}<...>` in expression position must be followed by `(...)`"),
                    ));
                }

                Ok(WgslExpr::new(WgslExprKind::Ident(name), tok.span))
            }
            _ => Err(WgslError::error(
                DiagnosticPhase::Parser,
                tok.span,
                format!("expected expression, found {}", tok.kind.describe()),
            )),
        }
    }
}

// ============================================================================
// SECTION 5: TYPE SYSTEM, LAYOUT CALCULATOR & CONST EVALUATOR
// ============================================================================

/// Texture dimensionality in WGSL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureDim {
    D1,
    D2,
    D3,
    Cube,
}

/// Texture sampling kind in WGSL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureKind {
    SampledFloat,
    SampledSint,
    SampledUint,
    Depth,
    Storage(TexelFormat, AccessMode),
}

/// Resolved semantic WGSL type.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WgslType {
    Void,
    Bool,
    I32,
    U32,
    F32,
    F16,
    AbstractInt,
    AbstractFloat,
    Vec(u8, Box<WgslType>),
    Mat(u8, u8, Box<WgslType>),
    Array {
        elem: Box<WgslType>,
        count: Option<u32>,
        stride: u32,
    },
    Struct(String),
    Ptr(AddressSpace, Box<WgslType>, AccessMode),
    Atomic(Box<WgslType>),
    Sampler,
    SamplerComparison,
    Texture {
        dim: TextureDim,
        kind: TextureKind,
        multisampled: bool,
        arrayed: bool,
    },
}

impl WgslType {
    /// Returns true if this is an abstract numeric type (or vector of abstract numerics).
    pub fn is_abstract(&self) -> bool {
        match self {
            Self::AbstractInt | Self::AbstractFloat => true,
            Self::Vec(_, inner) | Self::Mat(_, _, inner) => inner.is_abstract(),
            _ => false,
        }
    }

    /// Concretizes abstract numeric types to their WGSL defaults (`AbstractInt -> i32`, `AbstractFloat -> f32`).
    pub fn concretize(&self) -> Self {
        match self {
            Self::AbstractInt => Self::I32,
            Self::AbstractFloat => Self::F32,
            Self::Vec(n, inner) => Self::Vec(*n, Box::new(inner.concretize())),
            Self::Mat(c, r, inner) => Self::Mat(*c, *r, Box::new(inner.concretize())),
            Self::Array {
                elem,
                count,
                stride,
            } => Self::Array {
                elem: Box::new(elem.concretize()),
                count: *count,
                stride: *stride,
            },
            other => other.clone(),
        }
    }

    /// Returns true if `self` can implicitly convert to `target` (abstract concretization).
    pub fn is_assignable_to(&self, target: &Self) -> bool {
        if self == target {
            return true;
        }
        match (self, target) {
            (Self::AbstractInt, Self::I32 | Self::U32 | Self::F32 | Self::F16 | Self::AbstractFloat) => true,
            (Self::AbstractFloat, Self::F32 | Self::F16) => true,
            (Self::Vec(n1, e1), Self::Vec(n2, e2)) if n1 == n2 => e1.is_assignable_to(e2),
            (Self::Mat(c1, r1, e1), Self::Mat(c2, r2, e2)) if c1 == c2 && r1 == r2 => {
                e1.is_assignable_to(e2)
            }
            (
                Self::Array {
                    elem: e1,
                    count: c1,
                    ..
                },
                Self::Array {
                    elem: e2,
                    count: c2,
                    ..
                },
            ) if c1 == c2 => e1.is_assignable_to(e2),
            _ => false,
        }
    }

    /// Returns the scalar element type if scalar, vector, or matrix.
    pub fn scalar_type(&self) -> Option<&Self> {
        match self {
            Self::Bool
            | Self::I32
            | Self::U32
            | Self::F32
            | Self::F16
            | Self::AbstractInt
            | Self::AbstractFloat => Some(self),
            Self::Vec(_, e) | Self::Mat(_, _, e) => Some(e),
            _ => None,
        }
    }

    pub fn is_scalar(&self) -> bool {
        matches!(
            self,
            Self::Bool
                | Self::I32
                | Self::U32
                | Self::F32
                | Self::F16
                | Self::AbstractInt
                | Self::AbstractFloat
        )
    }

    pub fn is_integer_scalar(&self) -> bool {
        matches!(self, Self::I32 | Self::U32 | Self::AbstractInt)
    }

    pub fn is_float_scalar(&self) -> bool {
        matches!(self, Self::F32 | Self::F16 | Self::AbstractFloat)
    }

    pub fn is_numeric_scalar(&self) -> bool {
        self.is_integer_scalar() || self.is_float_scalar()
    }

    pub fn is_integer_or_int_vec(&self) -> bool {
        match self {
            Self::I32 | Self::U32 | Self::AbstractInt => true,
            Self::Vec(_, e) => e.is_integer_scalar(),
            _ => false,
        }
    }

    pub fn is_float_or_float_vec(&self) -> bool {
        match self {
            Self::F32 | Self::F16 | Self::AbstractFloat => true,
            Self::Vec(_, e) => e.is_float_scalar(),
            _ => false,
        }
    }

    pub fn is_numeric_or_vec(&self) -> bool {
        self.is_integer_or_int_vec() || self.is_float_or_float_vec()
    }

    pub fn is_bool_or_bool_vec(&self) -> bool {
        match self {
            Self::Bool => true,
            Self::Vec(_, e) => matches!(e.as_ref(), Self::Bool),
            _ => false,
        }
    }

    /// Returns true if this type is a handle type (sampler or texture).
    pub fn is_handle(&self) -> bool {
        matches!(
            self,
            Self::Sampler | Self::SamplerComparison | Self::Texture { .. }
        )
    }

    /// Returns true if this type contains a runtime-sized array.
    pub fn is_runtime_sized(&self, structs: &HashMap<String, StructInfo>) -> bool {
        match self {
            Self::Array { count: None, .. } => true,
            Self::Array { elem, .. } => elem.is_runtime_sized(structs),
            Self::Struct(name) => structs.get(name).is_some_and(|s| {
                s.members
                    .last()
                    .is_some_and(|m| m.ty.is_runtime_sized(structs))
            }),
            _ => false,
        }
    }
}

impl fmt::Display for WgslType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Void => write!(f, "void"),
            Self::Bool => write!(f, "bool"),
            Self::I32 => write!(f, "i32"),
            Self::U32 => write!(f, "u32"),
            Self::F32 => write!(f, "f32"),
            Self::F16 => write!(f, "f16"),
            Self::AbstractInt => write!(f, "abstract-int"),
            Self::AbstractFloat => write!(f, "abstract-float"),
            Self::Vec(n, e) => write!(f, "vec{n}<{e}>"),
            Self::Mat(c, r, e) => write!(f, "mat{c}x{r}<{e}>"),
            Self::Array {
                elem,
                count: Some(n),
                ..
            } => write!(f, "array<{elem}, {n}>"),
            Self::Array {
                elem, count: None, ..
            } => write!(f, "array<{elem}>"),
            Self::Struct(name) => write!(f, "{name}"),
            Self::Ptr(sp, inner, mode) => write!(f, "ptr<{sp}, {inner}, {mode}>"),
            Self::Atomic(inner) => write!(f, "atomic<{inner}>"),
            Self::Sampler => write!(f, "sampler"),
            Self::SamplerComparison => write!(f, "sampler_comparison"),
            Self::Texture {
                dim,
                kind,
                multisampled,
                arrayed,
            } => write!(
                f,
                "texture({dim:?}, {kind:?}, ms={multisampled}, arr={arrayed})"
            ),
        }
    }
}

/// Computed layout for a single struct member (WGSL Spec Section 14.4.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberLayout {
    pub name: String,
    pub offset: u32,
    pub size: u32,
    pub align: u32,
}

/// Computed host-shareable layout for a WGSL `struct`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructLayout {
    pub name: String,
    pub align: u32,
    pub size: u32,
    pub members: Vec<MemberLayout>,
    pub has_runtime_array: bool,
}

impl StructLayout {
    /// Looks up a member's layout by name.
    pub fn member(&self, name: &str) -> Option<&MemberLayout> {
        self.members.iter().find(|m| m.name == name)
    }
}

/// Resolved struct metadata stored in `ValidatedModule`.
#[derive(Clone, Debug)]
pub struct StructInfo {
    pub name: String,
    pub members: Vec<ResolvedStructMember>,
    pub layout: StructLayout,
}

/// Resolved struct member with type and IO/layout attributes.
#[derive(Clone, Debug)]
pub struct ResolvedStructMember {
    pub name: String,
    pub ty: WgslType,
    pub location: Option<u32>,
    pub builtin: Option<BuiltinValue>,
    pub interpolate: Option<(InterpolationType, Option<InterpolationSampling>)>,
    pub invariant: bool,
    pub explicit_align: Option<u32>,
    pub explicit_size: Option<u32>,
    pub span: Span,
}

/// Rounds `value` up to the next multiple of `align` (must be power of two >= 1).
pub const fn round_up(align: u32, value: u32) -> u32 {
    if align <= 1 {
        return value;
    }
    let mask = align - 1;
    value.saturating_add(mask) & !mask
}

/// Computes host-shareable alignment and size according to WGSL Spec Section 14.4.2.
pub fn type_align_and_size(
    ty: &WgslType,
    structs: &HashMap<String, StructInfo>,
) -> Option<(u32, u32)> {
    match ty {
        WgslType::I32 | WgslType::U32 | WgslType::F32 => Some((4, 4)),
        WgslType::F16 => Some((2, 2)),
        WgslType::Atomic(inner) => type_align_and_size(inner, structs),
        WgslType::Vec(n, elem) => {
            let (_, elem_size) = type_align_and_size(elem, structs)?;
            let align = match n {
                2 => 2 * elem_size,
                3 | 4 => 4 * elem_size,
                _ => return None,
            };
            let size = (*n as u32) * elem_size;
            Some((align, size))
        }
        WgslType::Mat(cols, rows, elem) => {
            let col_vec = WgslType::Vec(*rows, elem.clone());
            let (col_align, col_size) = type_align_and_size(&col_vec, structs)?;
            let col_stride = round_up(col_align, col_size);
            Some((col_align, (*cols as u32) * col_stride))
        }
        WgslType::Array { elem, count, .. } => {
            let (elem_align, elem_size) = type_align_and_size(elem, structs)?;
            let stride = round_up(elem_align, elem_size);
            let total = match count {
                Some(n) => (*n).saturating_mul(stride),
                None => 0, // Runtime-sized array contributes 0 fixed bytes (validated separately)
            };
            Some((elem_align, total))
        }
        WgslType::Struct(name) => {
            let info = structs.get(name)?;
            Some((info.layout.align, info.layout.size))
        }
        // `bool`, handles, pointers, and void are not host-shareable
        _ => None,
    }
}

/// Validates WGSL `uniform` address space layout constraints (WGSL Spec Section 14.4.4).
pub fn validate_uniform_layout(
    ty: &WgslType,
    structs: &HashMap<String, StructInfo>,
    span: Span,
    errors: &mut Vec<WgslError>,
) {
    match ty {
        WgslType::Array { elem, count, .. } => {
            if count.is_none() {
                errors.push(WgslError::error(
                    DiagnosticPhase::Layout,
                    span,
                    "runtime-sized arrays are not allowed in `uniform` address space",
                ));
                return;
            }
            if let Some((e_align, e_size)) = type_align_and_size(elem, structs) {
                let stride = round_up(e_align, e_size);
                if !stride.is_multiple_of(16) {
                    errors.push(
                        WgslError::error(
                            DiagnosticPhase::Layout,
                            span,
                            format!(
                                "array in `uniform` address space has element stride {stride}, which must be a multiple of 16 bytes"
                            ),
                        )
                        .with_note("use a 16-byte aligned element type or `storage` address space"),
                    );
                }
            }
            validate_uniform_layout(elem, structs, span, errors);
        }
        WgslType::Struct(name) => {
            if let Some(info) = structs.get(name) {
                if info.layout.has_runtime_array {
                    errors.push(WgslError::error(
                        DiagnosticPhase::Layout,
                        span,
                        format!(
                            "struct `{name}` contains a runtime-sized array and cannot be used in `uniform` address space"
                        ),
                    ));
                }
                for (idx, member) in info.members.iter().enumerate() {
                    validate_uniform_layout(&member.ty, structs, member.span, errors);
                    // WGSL 14.4.4: If a member is a struct, its size must be rounded up to a
                    // multiple of 16 bytes before the next member starts.
                    if matches!(member.ty, WgslType::Struct(_)) {
                        let m_layout = &info.layout.members[idx];
                        if !m_layout.offset.is_multiple_of(16) {
                            errors.push(WgslError::error(
                                DiagnosticPhase::Layout,
                                member.span,
                                format!(
                                    "struct member `{}` in `uniform` buffer has offset {}, which must be a multiple of 16",
                                    member.name, m_layout.offset
                                ),
                            ));
                        }
                        if idx + 1 < info.layout.members.len() {
                            let next_off = info.layout.members[idx + 1].offset;
                            let min_next = m_layout.offset + round_up(16, m_layout.size);
                            if next_off < min_next {
                                errors.push(WgslError::error(
                                    DiagnosticPhase::Layout,
                                    info.members[idx + 1].span,
                                    format!(
                                        "member `{}` following struct `{}` in `uniform` buffer must start at offset >= {min_next} (found {next_off})",
                                        info.members[idx + 1].name, member.name
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
        }
        WgslType::Atomic(_) => {
            errors.push(WgslError::error(
                DiagnosticPhase::Layout,
                span,
                "atomic types are not allowed in `uniform` address space",
            ));
        }
        _ => {}
    }
}

/// Compile-time constant value produced by `ConstEvaluator`.
#[derive(Clone, Debug, PartialEq)]
pub enum ConstValue {
    Bool(bool),
    Int(i128),
    Float(f64),
    Vec(Vec<ConstValue>),
    Array(Vec<ConstValue>),
}

impl ConstValue {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => i64::try_from(*v).ok(),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match self {
            Self::Int(v) => u32::try_from(*v).ok(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(v) => Some(*v),
            Self::Int(v) => Some(*v as f64),
            _ => None,
        }
    }

    pub fn inferred_type(&self) -> WgslType {
        match self {
            Self::Bool(_) => WgslType::Bool,
            Self::Int(_) => WgslType::AbstractInt,
            Self::Float(_) => WgslType::AbstractFloat,
            Self::Vec(elems) => {
                let elem_ty = elems
                    .first()
                    .map_or(WgslType::F32, |e| e.inferred_type());
                WgslType::Vec(elems.len() as u8, Box::new(elem_ty))
            }
            Self::Array(elems) => {
                let elem_ty = elems
                    .first()
                    .map_or(WgslType::F32, |e| e.inferred_type());
                WgslType::Array {
                    elem: Box::new(elem_ty),
                    count: Some(elems.len() as u32),
                    stride: 4,
                }
            }
        }
    }
}

/// Compile-time WGSL constant expression evaluator.
pub struct ConstEvaluator<'a> {
    consts: &'a HashMap<String, ConstValue>,
}

impl<'a> ConstEvaluator<'a> {
    pub fn new(consts: &'a HashMap<String, ConstValue>) -> Self {
        Self { consts }
    }

    /// Evaluates `expr` as a compile-time constant expression.
    pub fn eval(&self, expr: &WgslExpr) -> Result<ConstValue, WgslError> {
        match &expr.kind {
            WgslExprKind::BoolLit(b) => Ok(ConstValue::Bool(*b)),
            WgslExprKind::IntLit(v, _) => Ok(ConstValue::Int(*v)),
            WgslExprKind::FloatLit(v, _) => Ok(ConstValue::Float(*v)),
            WgslExprKind::Paren(inner) => self.eval(inner),
            WgslExprKind::Ident(name) => self.consts.get(name).cloned().ok_or_else(|| {
                WgslError::error(
                    DiagnosticPhase::ConstEval,
                    expr.span,
                    format!("`{name}` is not a compile-time constant"),
                )
            }),
            WgslExprKind::Unary { op, expr: inner } => {
                let val = self.eval(inner)?;
                self.eval_unary(*op, val, expr.span)
            }
            WgslExprKind::Binary { op, lhs, rhs } => {
                let lval = self.eval(lhs)?;
                let rval = self.eval(rhs)?;
                self.eval_binary(*op, lval, rval, expr.span)
            }
            WgslExprKind::Call {
                callee,
                template_args: _,
                args,
            } => {
                let mut eval_args = Vec::with_capacity(args.len());
                for a in args {
                    eval_args.push(self.eval(a)?);
                }
                self.eval_call(callee, &eval_args, expr.span)
            }
            WgslExprKind::Member { base, member } => {
                let bval = self.eval(base)?;
                self.eval_swizzle(bval, member, expr.span)
            }
            WgslExprKind::Index { base, index } => {
                let bval = self.eval(base)?;
                let ival = self.eval(index)?;
                let idx = ival.as_u32().ok_or_else(|| {
                    WgslError::error(
                        DiagnosticPhase::ConstEval,
                        index.span,
                        "constant index must be a non-negative integer",
                    )
                })? as usize;
                match bval {
                    ConstValue::Vec(elems) | ConstValue::Array(elems) => {
                        elems.get(idx).cloned().ok_or_else(|| {
                            WgslError::error(
                                DiagnosticPhase::ConstEval,
                                expr.span,
                                format!("constant index {idx} out of bounds (len {})", elems.len()),
                            )
                        })
                    }
                    _ => Err(WgslError::error(
                        DiagnosticPhase::ConstEval,
                        expr.span,
                        "cannot index non-composite constant value",
                    )),
                }
            }
            WgslExprKind::Bitcast { target_ty, expr: inner } => {
                let val = self.eval(inner)?;
                self.eval_bitcast(&target_ty.name, val, expr.span)
            }
        }
    }

    fn eval_unary(&self, op: UnaryOp, val: ConstValue, span: Span) -> Result<ConstValue, WgslError> {
        match (op, val) {
            (UnaryOp::Neg, ConstValue::Int(v)) => Ok(ConstValue::Int(v.wrapping_neg())),
            (UnaryOp::Neg, ConstValue::Float(v)) => Ok(ConstValue::Float(-v)),
            (UnaryOp::Neg, ConstValue::Vec(elems)) => {
                let mapped: Result<Vec<_>, _> = elems
                    .into_iter()
                    .map(|e| self.eval_unary(UnaryOp::Neg, e, span))
                    .collect();
                Ok(ConstValue::Vec(mapped?))
            }
            (UnaryOp::Not, ConstValue::Bool(b)) => Ok(ConstValue::Bool(!b)),
            (UnaryOp::Not, ConstValue::Vec(elems)) => {
                let mapped: Result<Vec<_>, _> = elems
                    .into_iter()
                    .map(|e| self.eval_unary(UnaryOp::Not, e, span))
                    .collect();
                Ok(ConstValue::Vec(mapped?))
            }
            (UnaryOp::BitNot, ConstValue::Int(v)) => Ok(ConstValue::Int(!v)),
            (UnaryOp::BitNot, ConstValue::Vec(elems)) => {
                let mapped: Result<Vec<_>, _> = elems
                    .into_iter()
                    .map(|e| self.eval_unary(UnaryOp::BitNot, e, span))
                    .collect();
                Ok(ConstValue::Vec(mapped?))
            }
            _ => Err(WgslError::error(
                DiagnosticPhase::ConstEval,
                span,
                format!("unsupported unary operator `{op:?}` in constant expression"),
            )),
        }
    }

    fn eval_binary(
        &self,
        op: BinaryOp,
        lhs: ConstValue,
        rhs: ConstValue,
        span: Span,
    ) -> Result<ConstValue, WgslError> {
        // Component-wise vector operations and vector-scalar broadcast
        match (&lhs, &rhs) {
            (ConstValue::Vec(l), ConstValue::Vec(r)) if l.len() == r.len() => {
                let mut out = Vec::with_capacity(l.len());
                for (le, re) in l.iter().zip(r.iter()) {
                    out.push(self.eval_binary(op, le.clone(), re.clone(), span)?);
                }
                return Ok(ConstValue::Vec(out));
            }
            (ConstValue::Vec(l), r) if matches!(r, ConstValue::Int(_) | ConstValue::Float(_)) => {
                let mut out = Vec::with_capacity(l.len());
                for le in l {
                    out.push(self.eval_binary(op, le.clone(), r.clone(), span)?);
                }
                return Ok(ConstValue::Vec(out));
            }
            (l, ConstValue::Vec(r)) if matches!(l, ConstValue::Int(_) | ConstValue::Float(_)) => {
                let mut out = Vec::with_capacity(r.len());
                for re in r {
                    out.push(self.eval_binary(op, l.clone(), re.clone(), span)?);
                }
                return Ok(ConstValue::Vec(out));
            }
            _ => {}
        }

        match (op, lhs, rhs) {
            // Integer arithmetic & bitwise
            (BinaryOp::Add, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Int(a + b)),
            (BinaryOp::Sub, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Int(a - b)),
            (BinaryOp::Mul, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Int(a * b)),
            (BinaryOp::Div, ConstValue::Int(a), ConstValue::Int(b)) => {
                if b == 0 {
                    return Err(WgslError::error(
                        DiagnosticPhase::ConstEval,
                        span,
                        "division by zero in constant expression",
                    ));
                }
                Ok(ConstValue::Int(a / b))
            }
            (BinaryOp::Rem, ConstValue::Int(a), ConstValue::Int(b)) => {
                if b == 0 {
                    return Err(WgslError::error(
                        DiagnosticPhase::ConstEval,
                        span,
                        "modulo by zero in constant expression",
                    ));
                }
                Ok(ConstValue::Int(a % b))
            }
            (BinaryOp::BitAnd, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Int(a & b)),
            (BinaryOp::BitOr, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Int(a | b)),
            (BinaryOp::BitXor, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Int(a ^ b)),
            (BinaryOp::Shl, ConstValue::Int(a), ConstValue::Int(b)) => {
                let sh = u32::try_from(b).map_err(|_| {
                    WgslError::error(DiagnosticPhase::ConstEval, span, "negative shift amount")
                })?;
                if sh >= 64 {
                    return Err(WgslError::error(
                        DiagnosticPhase::ConstEval,
                        span,
                        format!("shift amount {sh} exceeds bit width"),
                    ));
                }
                Ok(ConstValue::Int(a.wrapping_shl(sh)))
            }
            (BinaryOp::Shr, ConstValue::Int(a), ConstValue::Int(b)) => {
                let sh = u32::try_from(b).map_err(|_| {
                    WgslError::error(DiagnosticPhase::ConstEval, span, "negative shift amount")
                })?;
                if sh >= 64 {
                    return Err(WgslError::error(
                        DiagnosticPhase::ConstEval,
                        span,
                        format!("shift amount {sh} exceeds bit width"),
                    ));
                }
                Ok(ConstValue::Int(a.wrapping_shr(sh)))
            }
            // Float (and mixed Int/Float abstract) arithmetic
            (BinaryOp::Add, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                Ok(ConstValue::Float(l.as_f64().unwrap() + r.as_f64().unwrap()))
            }
            (BinaryOp::Sub, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                Ok(ConstValue::Float(l.as_f64().unwrap() - r.as_f64().unwrap()))
            }
            (BinaryOp::Mul, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                Ok(ConstValue::Float(l.as_f64().unwrap() * r.as_f64().unwrap()))
            }
            (BinaryOp::Div, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                let rv = r.as_f64().unwrap();
                if rv == 0.0 {
                    return Err(WgslError::error(
                        DiagnosticPhase::ConstEval,
                        span,
                        "floating-point division by zero in constant expression",
                    ));
                }
                Ok(ConstValue::Float(l.as_f64().unwrap() / rv))
            }
            (BinaryOp::Rem, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                let rv = r.as_f64().unwrap();
                if rv == 0.0 {
                    return Err(WgslError::error(
                        DiagnosticPhase::ConstEval,
                        span,
                        "floating-point remainder by zero in constant expression",
                    ));
                }
                Ok(ConstValue::Float(l.as_f64().unwrap() % rv))
            }
            // Boolean logic
            (BinaryOp::LogAnd, ConstValue::Bool(a), ConstValue::Bool(b)) => Ok(ConstValue::Bool(a && b)),
            (BinaryOp::LogOr, ConstValue::Bool(a), ConstValue::Bool(b)) => Ok(ConstValue::Bool(a || b)),
            // Comparisons
            (BinaryOp::Eq, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Bool(a == b)),
            (BinaryOp::Ne, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Bool(a != b)),
            (BinaryOp::Lt, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Bool(a < b)),
            (BinaryOp::Le, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Bool(a <= b)),
            (BinaryOp::Gt, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Bool(a > b)),
            (BinaryOp::Ge, ConstValue::Int(a), ConstValue::Int(b)) => Ok(ConstValue::Bool(a >= b)),
            (BinaryOp::Eq, ConstValue::Bool(a), ConstValue::Bool(b)) => Ok(ConstValue::Bool(a == b)),
            (BinaryOp::Ne, ConstValue::Bool(a), ConstValue::Bool(b)) => Ok(ConstValue::Bool(a != b)),
            (BinaryOp::Eq, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                Ok(ConstValue::Bool(l.as_f64().unwrap() == r.as_f64().unwrap()))
            }
            (BinaryOp::Ne, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                Ok(ConstValue::Bool(l.as_f64().unwrap() != r.as_f64().unwrap()))
            }
            (BinaryOp::Lt, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                Ok(ConstValue::Bool(l.as_f64().unwrap() < r.as_f64().unwrap()))
            }
            (BinaryOp::Le, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                Ok(ConstValue::Bool(l.as_f64().unwrap() <= r.as_f64().unwrap()))
            }
            (BinaryOp::Gt, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                Ok(ConstValue::Bool(l.as_f64().unwrap() > r.as_f64().unwrap()))
            }
            (BinaryOp::Ge, l, r) if l.as_f64().is_some() && r.as_f64().is_some() => {
                Ok(ConstValue::Bool(l.as_f64().unwrap() >= r.as_f64().unwrap()))
            }
            _ => Err(WgslError::error(
                DiagnosticPhase::ConstEval,
                span,
                format!("invalid operands for `{op:?}` in constant expression"),
            )),
        }
    }

    fn eval_swizzle(&self, base: ConstValue, member: &str, span: Span) -> Result<ConstValue, WgslError> {
        let ConstValue::Vec(elems) = base else {
            return Err(WgslError::error(
                DiagnosticPhase::ConstEval,
                span,
                format!("cannot apply swizzle `.{member}` to non-vector constant"),
            ));
        };
        let indices = parse_swizzle_indices(member, elems.len() as u8).ok_or_else(|| {
            WgslError::error(
                DiagnosticPhase::ConstEval,
                span,
                format!("invalid swizzle `.{member}` for vec{}", elems.len()),
            )
        })?;
        if indices.len() == 1 {
            Ok(elems[indices[0] as usize].clone())
        } else {
            Ok(ConstValue::Vec(
                indices.into_iter().map(|i| elems[i as usize].clone()).collect(),
            ))
        }
    }

    fn eval_bitcast(&self, target: &str, val: ConstValue, span: Span) -> Result<ConstValue, WgslError> {
        match (target, val) {
            ("u32", ConstValue::Int(v)) => Ok(ConstValue::Int((v as u32) as i128)),
            ("i32", ConstValue::Int(v)) => Ok(ConstValue::Int((v as i32) as i128)),
            ("u32", ConstValue::Float(v)) => Ok(ConstValue::Int((v as f32).to_bits() as i128)),
            ("i32", ConstValue::Float(v)) => Ok(ConstValue::Int(((v as f32).to_bits() as i32) as i128)),
            ("f32", ConstValue::Int(v)) => Ok(ConstValue::Float(f32::from_bits(v as u32) as f64)),
            ("f32", ConstValue::Float(v)) => Ok(ConstValue::Float(v)),
            _ => Err(WgslError::error(
                DiagnosticPhase::ConstEval,
                span,
                format!("cannot constant-evaluate `bitcast<{target}>`"),
            )),
        }
    }

    fn eval_call(&self, callee: &str, args: &[ConstValue], span: Span) -> Result<ConstValue, WgslError> {
        // Scalar conversion constructors
        match callee {
            "i32" => {
                let v = args.first().map_or(0, |a| match a {
                    ConstValue::Int(n) => (*n as i32) as i128,
                    ConstValue::Float(f) => (*f as i32) as i128,
                    ConstValue::Bool(b) => i128::from(*b),
                    _ => 0,
                });
                return Ok(ConstValue::Int(v));
            }
            "u32" => {
                let v = args.first().map_or(0, |a| match a {
                    ConstValue::Int(n) => (*n as u32) as i128,
                    ConstValue::Float(f) => (*f as u32) as i128,
                    ConstValue::Bool(b) => i128::from(*b),
                    _ => 0,
                });
                return Ok(ConstValue::Int(v));
            }
            "f32" | "f16" => {
                let v = args.first().map_or(0.0, |a| match a {
                    ConstValue::Int(n) => *n as f64,
                    ConstValue::Float(f) => *f,
                    ConstValue::Bool(true) => 1.0,
                    ConstValue::Bool(false) => 0.0,
                    _ => 0.0,
                });
                return Ok(ConstValue::Float(v));
            }
            "bool" => {
                let v = args.first().is_some_and(|a| match a {
                    ConstValue::Bool(b) => *b,
                    ConstValue::Int(n) => *n != 0,
                    ConstValue::Float(f) => *f != 0.0,
                    _ => false,
                });
                return Ok(ConstValue::Bool(v));
            }
            "vec2" | "vec2f" | "vec2i" | "vec2u" | "vec2h" => {
                return build_const_vec(2, args, span);
            }
            "vec3" | "vec3f" | "vec3i" | "vec3u" | "vec3h" => {
                return build_const_vec(3, args, span);
            }
            "vec4" | "vec4f" | "vec4i" | "vec4u" | "vec4h" => {
                return build_const_vec(4, args, span);
            }
            "array" => {
                return Ok(ConstValue::Array(args.to_vec()));
            }
            _ => {}
        }

        // Built-in constant math functions
        match (callee, args) {
            ("abs", [ConstValue::Int(a)]) => Ok(ConstValue::Int(a.abs())),
            ("abs", [ConstValue::Float(a)]) => Ok(ConstValue::Float(a.abs())),
            ("min", [ConstValue::Int(a), ConstValue::Int(b)]) => Ok(ConstValue::Int(*a.min(b))),
            ("min", [a, b]) if a.as_f64().is_some() && b.as_f64().is_some() => {
                Ok(ConstValue::Float(a.as_f64().unwrap().min(b.as_f64().unwrap())))
            }
            ("max", [ConstValue::Int(a), ConstValue::Int(b)]) => Ok(ConstValue::Int(*a.max(b))),
            ("max", [a, b]) if a.as_f64().is_some() && b.as_f64().is_some() => {
                Ok(ConstValue::Float(a.as_f64().unwrap().max(b.as_f64().unwrap())))
            }
            ("clamp", [ConstValue::Int(x), ConstValue::Int(lo), ConstValue::Int(hi)]) => {
                Ok(ConstValue::Int((*x).max(*lo).min(*hi)))
            }
            ("clamp", [x, lo, hi])
                if x.as_f64().is_some() && lo.as_f64().is_some() && hi.as_f64().is_some() =>
            {
                Ok(ConstValue::Float(
                    x.as_f64()
                        .unwrap()
                        .max(lo.as_f64().unwrap())
                        .min(hi.as_f64().unwrap()),
                ))
            }
            ("floor", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().floor())),
            ("ceil", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().ceil())),
            ("round", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().round())),
            ("trunc", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().trunc())),
            ("fract", [a]) if a.as_f64().is_some() => {
                let v = a.as_f64().unwrap();
                Ok(ConstValue::Float(v - v.floor()))
            }
            ("sqrt", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().sqrt())),
            ("sin", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().sin())),
            ("cos", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().cos())),
            ("tan", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().tan())),
            ("exp", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().exp())),
            ("exp2", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().exp2())),
            ("log", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().ln())),
            ("log2", [a]) if a.as_f64().is_some() => Ok(ConstValue::Float(a.as_f64().unwrap().log2())),
            ("pow", [a, b]) if a.as_f64().is_some() && b.as_f64().is_some() => {
                Ok(ConstValue::Float(a.as_f64().unwrap().powf(b.as_f64().unwrap())))
            }
            ("mix", [a, b, t])
                if a.as_f64().is_some() && b.as_f64().is_some() && t.as_f64().is_some() =>
            {
                let av = a.as_f64().unwrap();
                let bv = b.as_f64().unwrap();
                let tv = t.as_f64().unwrap();
                Ok(ConstValue::Float(av * (1.0 - tv) + bv * tv))
            }
            ("dot", [ConstValue::Vec(a), ConstValue::Vec(b)]) if a.len() == b.len() => {
                let mut sum = 0.0_f64;
                for (ae, be) in a.iter().zip(b.iter()) {
                    sum += ae.as_f64().unwrap_or(0.0) * be.as_f64().unwrap_or(0.0);
                }
                Ok(ConstValue::Float(sum))
            }
            ("length", [ConstValue::Vec(a)]) => {
                let mut sum = 0.0_f64;
                for ae in a {
                    let v = ae.as_f64().unwrap_or(0.0);
                    sum += v * v;
                }
                Ok(ConstValue::Float(sum.sqrt()))
            }
            ("cross", [ConstValue::Vec(a), ConstValue::Vec(b)]) if a.len() == 3 && b.len() == 3 => {
                let ax = a[0].as_f64().unwrap_or(0.0);
                let ay = a[1].as_f64().unwrap_or(0.0);
                let az = a[2].as_f64().unwrap_or(0.0);
                let bx = b[0].as_f64().unwrap_or(0.0);
                let by = b[1].as_f64().unwrap_or(0.0);
                let bz = b[2].as_f64().unwrap_or(0.0);
                Ok(ConstValue::Vec(vec![
                    ConstValue::Float(ay * bz - az * by),
                    ConstValue::Float(az * bx - ax * bz),
                    ConstValue::Float(ax * by - ay * bx),
                ]))
            }
            ("select", [f_val, t_val, ConstValue::Bool(cond)]) => {
                Ok(if *cond { t_val.clone() } else { f_val.clone() })
            }
            _ => Err(WgslError::error(
                DiagnosticPhase::ConstEval,
                span,
                format!("function `{callee}` cannot be evaluated at compile time with these arguments"),
            )),
        }
    }
}

fn build_const_vec(dim: usize, args: &[ConstValue], span: Span) -> Result<ConstValue, WgslError> {
    if args.is_empty() {
        return Ok(ConstValue::Vec(vec![ConstValue::Float(0.0); dim]));
    }
    if args.len() == 1 && !matches!(args[0], ConstValue::Vec(_)) {
        return Ok(ConstValue::Vec(vec![args[0].clone(); dim]));
    }
    let mut flat = Vec::with_capacity(dim);
    for arg in args {
        match arg {
            ConstValue::Vec(elems) => flat.extend(elems.iter().cloned()),
            other => flat.push(other.clone()),
        }
    }
    if flat.len() != dim {
        return Err(WgslError::error(
            DiagnosticPhase::ConstEval,
            span,
            format!("vec{dim} constructor expects {dim} scalar components, got {}", flat.len()),
        ));
    }
    Ok(ConstValue::Vec(flat))
}

/// Parses a WGSL vector swizzle string (`.xyzw` or `.rgba`, never mixed) into 0..=3 indices.
pub fn parse_swizzle_indices(swizzle: &str, vec_len: u8) -> Option<Vec<u32>> {
    if swizzle.is_empty() || swizzle.len() > 4 {
        return None;
    }
    let mut use_xyzw = false;
    let mut use_rgba = false;
    let mut out = Vec::with_capacity(swizzle.len());
    for b in swizzle.bytes() {
        let idx = match b {
            b'x' => {
                use_xyzw = true;
                0
            }
            b'y' => {
                use_xyzw = true;
                1
            }
            b'z' => {
                use_xyzw = true;
                2
            }
            b'w' => {
                use_xyzw = true;
                3
            }
            b'r' => {
                use_rgba = true;
                0
            }
            b'g' => {
                use_rgba = true;
                1
            }
            b'b' => {
                use_rgba = true;
                2
            }
            b'a' => {
                use_rgba = true;
                3
            }
            _ => return None,
        };
        if idx >= vec_len as u32 {
            return None;
        }
        out.push(idx);
    }
    if use_xyzw && use_rgba {
        return None;
    }
    Some(out)
}

// ============================================================================
// SECTION 6: STATIC TYPE CHECKER & UNIFORMITY ANALYZER
// ============================================================================

/// Resolved global variable metadata.
#[derive(Clone, Debug)]
pub struct GlobalVarInfo {
    pub name: String,
    pub ty: WgslType,
    pub address_space: AddressSpace,
    pub access_mode: AccessMode,
    pub group: Option<u32>,
    pub binding: Option<u32>,
    pub has_init: bool,
    pub span: Span,
}

/// Resolved pipeline-overridable constant metadata.
#[derive(Clone, Debug)]
pub struct OverrideInfo {
    pub name: String,
    pub ty: WgslType,
    pub id: Option<u32>,
    pub default_value: Option<ConstValue>,
    pub span: Span,
}

/// Resolved entry-point metadata.
#[derive(Clone, Debug)]
pub struct EntryPointInfo {
    pub name: String,
    pub stage: ShaderStage,
    pub workgroup_size: Option<[u32; 3]>,
    pub span: Span,
}

/// Resolved function signature metadata.
#[derive(Clone, Debug)]
pub struct FunctionInfo {
    pub name: String,
    pub params: Vec<(String, WgslType)>,
    pub return_ty: WgslType,
    pub entry_point: Option<EntryPointInfo>,
    pub span: Span,
}

/// Fully type-checked, layout-computed, constant-folded, and uniformity-verified WGSL module.
#[derive(Clone, Debug)]
pub struct ValidatedModule {
    pub ast: WgslModule,
    pub structs: HashMap<String, StructInfo>,
    pub type_aliases: HashMap<String, WgslType>,
    pub consts: HashMap<String, (WgslType, ConstValue)>,
    pub overrides: HashMap<String, OverrideInfo>,
    pub globals: HashMap<String, GlobalVarInfo>,
    pub functions: HashMap<String, FunctionInfo>,
    pub entry_points: Vec<EntryPointInfo>,
    pub expr_types: HashMap<(usize, usize), WgslType>,
}

/// Uniformity state for WGSL control-flow and value uniformity analysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uniformity {
    Uniform,
    NonUniform,
}

impl Uniformity {
    pub fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Uniform, Self::Uniform) => Self::Uniform,
            _ => Self::NonUniform,
        }
    }
}

/// Static WGSL type checker, layout validator, const evaluator, and uniformity analyzer.
pub struct WgslValidator<'a> {
    module: &'a WgslModule,
    structs: HashMap<String, StructInfo>,
    raw_structs: HashMap<String, &'a StructDecl>,
    raw_aliases: HashMap<String, &'a TypeAliasDecl>,
    type_aliases: HashMap<String, WgslType>,
    consts: HashMap<String, (WgslType, ConstValue)>,
    const_values: HashMap<String, ConstValue>,
    overrides: HashMap<String, OverrideInfo>,
    globals: HashMap<String, GlobalVarInfo>,
    functions: HashMap<String, FunctionInfo>,
    entry_points: Vec<EntryPointInfo>,
    expr_types: HashMap<(usize, usize), WgslType>,
    errors: Vec<WgslError>,
    resolving_types: HashSet<String>,
}

impl<'a> WgslValidator<'a> {
    pub fn new(module: &'a WgslModule) -> Self {
        Self {
            module,
            structs: HashMap::new(),
            raw_structs: HashMap::new(),
            raw_aliases: HashMap::new(),
            type_aliases: HashMap::new(),
            consts: HashMap::new(),
            const_values: HashMap::new(),
            overrides: HashMap::new(),
            globals: HashMap::new(),
            functions: HashMap::new(),
            entry_points: Vec::new(),
            expr_types: HashMap::new(),
            errors: Vec::new(),
            resolving_types: HashSet::new(),
        }
    }

    /// Runs full static validation: type resolution, layout calculation, const folding,
    /// function body type-checking, entry-point IO validation, and uniformity analysis.
    pub fn validate(mut self) -> Result<ValidatedModule, Vec<WgslError>> {
        // Pass 1: Index top-level structs and type aliases, detecting duplicate names
        let mut seen_top_names: HashSet<String> = HashSet::new();
        for decl in &self.module.decls {
            let (name, span) = match decl {
                WgslDecl::Struct(s) => {
                    self.raw_structs.insert(s.name.clone(), s);
                    (&s.name, s.span)
                }
                WgslDecl::TypeAlias(a) => {
                    self.raw_aliases.insert(a.name.clone(), a);
                    (&a.name, a.span)
                }
                WgslDecl::GlobalVar(v) => (&v.name, v.span),
                WgslDecl::GlobalConst(c) => (&c.name, c.span),
                WgslDecl::Override(o) => (&o.name, o.span),
                WgslDecl::Function(f) => (&f.name, f.span),
                WgslDecl::ConstAssert(_) => continue,
            };
            if !seen_top_names.insert(name.clone()) {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    span,
                    format!("duplicate module-scope declaration `{name}`"),
                ));
            }
        }

        // Pass 2: Evaluate global `const` declarations (multi-pass for out-of-order consts)
        let mut pending_consts: Vec<&GlobalConstDecl> = self
            .module
            .decls
            .iter()
            .filter_map(|d| match d {
                WgslDecl::GlobalConst(c) => Some(c),
                _ => None,
            })
            .collect();
        for _ in 0..=pending_consts.len() {
            if pending_consts.is_empty() {
                break;
            }
            let mut still_pending = Vec::new();
            let mut progressed = false;
            for c in pending_consts {
                let eval = ConstEvaluator::new(&self.const_values);
                match eval.eval(&c.init) {
                    Ok(val) => {
                        let ty = if let Some(ty_expr) = &c.ty {
                            self.resolve_type_expr(ty_expr)
                                .unwrap_or_else(|_| val.inferred_type())
                        } else {
                            val.inferred_type()
                        };
                        self.const_values.insert(c.name.clone(), val.clone());
                        self.consts.insert(c.name.clone(), (ty, val));
                        progressed = true;
                    }
                    Err(_) => still_pending.push(c),
                }
            }
            pending_consts = still_pending;
            if !progressed {
                break;
            }
        }
        for c in pending_consts {
            let eval = ConstEvaluator::new(&self.const_values);
            if let Err(err) = eval.eval(&c.init) {
                self.errors.push(err);
            }
        }

        // Pass 3: Resolve all type aliases and struct layouts
        let alias_names: Vec<String> = self.raw_aliases.keys().cloned().collect();
        for name in alias_names {
            if let Some(alias_decl) = self.raw_aliases.get(&name).copied() {
                match self.resolve_type_expr(&alias_decl.ty) {
                    Ok(ty) => {
                        self.type_aliases.insert(name, ty);
                    }
                    Err(e) => self.errors.push(e),
                }
            }
        }

        let struct_names: Vec<String> = self.raw_structs.keys().cloned().collect();
        for name in struct_names {
            if !self.structs.contains_key(&name)
                && let Err(e) = self.resolve_struct(&name)
            {
                self.errors.push(e);
            }
        }

        // Pass 4: Evaluate module-scope `const_assert`
        let global_consts = self.const_values.clone();
        for decl in &self.module.decls {
            if let WgslDecl::ConstAssert(ca) = decl {
                self.check_const_assert(ca, &global_consts);
            }
        }

        // Pass 5: Resolve overrides and global variables (with @group/@binding uniqueness & uniform layout check)
        let mut used_bindings: HashSet<(u32, u32)> = HashSet::new();
        for decl in &self.module.decls {
            match decl {
                WgslDecl::Override(o) => self.check_override(o),
                WgslDecl::GlobalVar(v) => self.check_global_var(v, &mut used_bindings),
                _ => {}
            }
        }

        // Pass 6: Resolve function signatures and entry points
        for decl in &self.module.decls {
            if let WgslDecl::Function(f) = decl {
                self.register_function_signature(f);
            }
        }

        // Pass 7: Type-check function bodies
        for decl in &self.module.decls {
            if let WgslDecl::Function(f) = decl {
                self.check_function_body(f);
            }
        }

        // Pass 8: Uniformity analysis on all entry points & helper functions
        if self.errors.is_empty() {
            let mut analyzer = UniformityAnalyzer::new(
                self.module,
                &self.globals,
                &self.functions,
                &self.structs,
            );
            analyzer.analyze(&mut self.errors);
        }

        if !self.errors.is_empty() {
            return Err(self.errors);
        }

        Ok(ValidatedModule {
            ast: self.module.clone(),
            structs: self.structs,
            type_aliases: self.type_aliases,
            consts: self.consts,
            overrides: self.overrides,
            globals: self.globals,
            functions: self.functions,
            entry_points: self.entry_points,
            expr_types: self.expr_types,
        })
    }

    fn eval_const_u32(&self, expr: &WgslExpr, context: &str) -> Result<u32, WgslError> {
        let eval = ConstEvaluator::new(&self.const_values);
        let val = eval.eval(expr)?;
        val.as_u32().ok_or_else(|| {
            WgslError::error(
                DiagnosticPhase::ConstEval,
                expr.span,
                format!("{context} must be a non-negative constant integer"),
            )
        })
    }

    fn check_const_assert(&mut self, ca: &ConstAssertDecl, consts: &HashMap<String, ConstValue>) {
        let eval = ConstEvaluator::new(consts);
        match eval.eval(&ca.expr) {
            Ok(ConstValue::Bool(true)) => {}
            Ok(ConstValue::Bool(false)) => {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::ConstEval,
                    ca.span,
                    "const_assert failed: condition evaluated to `false`",
                ));
            }
            Ok(_) => {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    ca.expr.span,
                    "const_assert condition must evaluate to a `bool`",
                ));
            }
            Err(e) => self.errors.push(e),
        }
    }

    fn resolve_struct(&mut self, name: &str) -> Result<StructInfo, WgslError> {
        if let Some(info) = self.structs.get(name) {
            return Ok(info.clone());
        }
        let decl = *self.raw_structs.get(name).ok_or_else(|| {
            WgslError::error(
                DiagnosticPhase::TypeChecker,
                Span::default(),
                format!("unknown struct `{name}`"),
            )
        })?;
        if !self.resolving_types.insert(name.to_owned()) {
            return Err(WgslError::error(
                DiagnosticPhase::TypeChecker,
                decl.span,
                format!("recursive struct definition involving `{name}`"),
            ));
        }

        if decl.members.is_empty() {
            self.resolving_types.remove(name);
            return Err(WgslError::error(
                DiagnosticPhase::TypeChecker,
                decl.span,
                format!("struct `{name}` must have at least one member"),
            ));
        }

        let mut members = Vec::with_capacity(decl.members.len());
        let mut seen_member_names = HashSet::new();
        let mut member_layouts = Vec::with_capacity(decl.members.len());
        let mut current_offset: u32 = 0;
        let mut max_align: u32 = 1;
        let mut has_runtime_array = false;

        for (idx, m) in decl.members.iter().enumerate() {
            if !seen_member_names.insert(m.name.clone()) {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    m.span,
                    format!("duplicate member `{}` in struct `{name}`", m.name),
                ));
            }
            let ty = self.resolve_type_expr(&m.ty)?;
            let is_last = idx + 1 == decl.members.len();
            if ty.is_runtime_sized(&self.structs) {
                has_runtime_array = true;
                if !is_last {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::Layout,
                        m.span,
                        format!(
                            "runtime-sized array member `{}` must be the last member of struct `{name}`",
                            m.name
                        ),
                    ));
                }
            }

            let mut location = None;
            let mut builtin = None;
            let mut interpolate = None;
            let mut invariant = false;
            let mut explicit_align = None;
            let mut explicit_size = None;

            for attr in &m.attrs {
                match &attr.kind {
                    WgslAttrKind::Location(e) => {
                        location = Some(self.eval_const_u32(e, "@location")?);
                    }
                    WgslAttrKind::Builtin(b) => {
                        builtin = Some(*b);
                    }
                    WgslAttrKind::Interpolate { kind, sampling } => {
                        interpolate = Some((*kind, *sampling));
                    }
                    WgslAttrKind::Invariant => invariant = true,
                    WgslAttrKind::Align(e) => {
                        let a = self.eval_const_u32(e, "@align")?;
                        if a == 0 || !a.is_power_of_two() {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::Layout,
                                attr.span,
                                format!("@align({a}) must be a positive power of two"),
                            ));
                        } else {
                            explicit_align = Some(a);
                        }
                    }
                    WgslAttrKind::Size(e) => {
                        explicit_size = Some(self.eval_const_u32(e, "@size")?);
                    }
                    _ => {}
                }
            }

            let (base_align, base_size) = type_align_and_size(&ty, &self.structs).unwrap_or((4, 4));
            let member_align = if let Some(a) = explicit_align {
                if a < base_align {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::Layout,
                        m.span,
                        format!(
                            "@align({a}) on member `{}` is smaller than required alignment {base_align}",
                            m.name
                        ),
                    ));
                }
                a.max(base_align)
            } else {
                base_align
            };
            let member_size = if let Some(s) = explicit_size {
                if s < base_size {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::Layout,
                        m.span,
                        format!(
                            "@size({s}) on member `{}` is smaller than required size {base_size}",
                            m.name
                        ),
                    ));
                }
                s.max(base_size)
            } else {
                base_size
            };

            let offset = round_up(member_align, current_offset);
            max_align = max_align.max(member_align);
            current_offset = offset.saturating_add(member_size);

            member_layouts.push(MemberLayout {
                name: m.name.clone(),
                offset,
                size: member_size,
                align: member_align,
            });
            members.push(ResolvedStructMember {
                name: m.name.clone(),
                ty,
                location,
                builtin,
                interpolate,
                invariant,
                explicit_align,
                explicit_size,
                span: m.span,
            });
        }

        let total_size = round_up(max_align, current_offset);
        let info = StructInfo {
            name: name.to_owned(),
            members,
            layout: StructLayout {
                name: name.to_owned(),
                align: max_align,
                size: total_size,
                members: member_layouts,
                has_runtime_array,
            },
        };
        self.resolving_types.remove(name);
        self.structs.insert(name.to_owned(), info.clone());
        Ok(info)
    }

    fn resolve_type_expr(&mut self, te: &WgslTypeExpr) -> Result<WgslType, WgslError> {
        let name = te.name.as_str();
        // Built-in scalar types and shorthand vector/matrix aliases
        match name {
            "bool" => return Ok(WgslType::Bool),
            "i32" => return Ok(WgslType::I32),
            "u32" => return Ok(WgslType::U32),
            "f32" => return Ok(WgslType::F32),
            "f16" => return Ok(WgslType::F16),
            "sampler" => return Ok(WgslType::Sampler),
            "sampler_comparison" => return Ok(WgslType::SamplerComparison),
            // Shorthand vector aliases (WGSL Spec 6.2.7)
            "vec2i" => return Ok(WgslType::Vec(2, Box::new(WgslType::I32))),
            "vec3i" => return Ok(WgslType::Vec(3, Box::new(WgslType::I32))),
            "vec4i" => return Ok(WgslType::Vec(4, Box::new(WgslType::I32))),
            "vec2u" => return Ok(WgslType::Vec(2, Box::new(WgslType::U32))),
            "vec3u" => return Ok(WgslType::Vec(3, Box::new(WgslType::U32))),
            "vec4u" => return Ok(WgslType::Vec(4, Box::new(WgslType::U32))),
            "vec2f" => return Ok(WgslType::Vec(2, Box::new(WgslType::F32))),
            "vec3f" => return Ok(WgslType::Vec(3, Box::new(WgslType::F32))),
            "vec4f" => return Ok(WgslType::Vec(4, Box::new(WgslType::F32))),
            "vec2h" => return Ok(WgslType::Vec(2, Box::new(WgslType::F16))),
            "vec3h" => return Ok(WgslType::Vec(3, Box::new(WgslType::F16))),
            "vec4h" => return Ok(WgslType::Vec(4, Box::new(WgslType::F16))),
            // Shorthand matrix aliases
            "mat2x2f" => return Ok(WgslType::Mat(2, 2, Box::new(WgslType::F32))),
            "mat2x3f" => return Ok(WgslType::Mat(2, 3, Box::new(WgslType::F32))),
            "mat2x4f" => return Ok(WgslType::Mat(2, 4, Box::new(WgslType::F32))),
            "mat3x2f" => return Ok(WgslType::Mat(3, 2, Box::new(WgslType::F32))),
            "mat3x3f" => return Ok(WgslType::Mat(3, 3, Box::new(WgslType::F32))),
            "mat3x4f" => return Ok(WgslType::Mat(3, 4, Box::new(WgslType::F32))),
            "mat4x2f" => return Ok(WgslType::Mat(4, 2, Box::new(WgslType::F32))),
            "mat4x3f" => return Ok(WgslType::Mat(4, 3, Box::new(WgslType::F32))),
            "mat4x4f" => return Ok(WgslType::Mat(4, 4, Box::new(WgslType::F32))),
            "mat2x2h" => return Ok(WgslType::Mat(2, 2, Box::new(WgslType::F16))),
            "mat3x3h" => return Ok(WgslType::Mat(3, 3, Box::new(WgslType::F16))),
            "mat4x4h" => return Ok(WgslType::Mat(4, 4, Box::new(WgslType::F16))),
            // Parameterized vectors
            "vec2" | "vec3" | "vec4" => {
                let n = match name {
                    "vec2" => 2,
                    "vec3" => 3,
                    _ => 4,
                };
                let elem = match te.template_args.first() {
                    Some(WgslTemplateArg::Type(t)) => self.resolve_type_expr(t)?,
                    _ => {
                        return Err(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            te.span,
                            format!("`{name}` requires a scalar element type argument"),
                        ));
                    }
                };
                if !matches!(
                    elem,
                    WgslType::Bool | WgslType::I32 | WgslType::U32 | WgslType::F32 | WgslType::F16
                ) {
                    return Err(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        te.span,
                        format!("vector element type must be a concrete scalar, found `{elem}`"),
                    ));
                }
                return Ok(WgslType::Vec(n, Box::new(elem)));
            }
            // Parameterized matrices
            "mat2x2" | "mat2x3" | "mat2x4" | "mat3x2" | "mat3x3" | "mat3x4" | "mat4x2"
            | "mat4x3" | "mat4x4" => {
                let bytes = name.as_bytes();
                let cols = bytes[3] - b'0';
                let rows = bytes[5] - b'0';
                let elem = match te.template_args.first() {
                    Some(WgslTemplateArg::Type(t)) => self.resolve_type_expr(t)?,
                    _ => {
                        return Err(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            te.span,
                            format!("`{name}` requires a floating-point element type argument"),
                        ));
                    }
                };
                if !matches!(elem, WgslType::F32 | WgslType::F16) {
                    return Err(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        te.span,
                        format!("matrix element type must be `f32` or `f16`, found `{elem}`"),
                    ));
                }
                return Ok(WgslType::Mat(cols, rows, Box::new(elem)));
            }
            "array" => {
                let elem = match te.template_args.first() {
                    Some(WgslTemplateArg::Type(t)) => self.resolve_type_expr(t)?,
                    _ => {
                        return Err(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            te.span,
                            "`array` requires an element type argument",
                        ));
                    }
                };
                let count = match te.template_args.get(1) {
                    Some(WgslTemplateArg::Expr(e)) => {
                        let c = self.eval_const_u32(e, "array element count")?;
                        if c == 0 {
                            return Err(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                e.span,
                                "array element count must be greater than 0",
                            ));
                        }
                        Some(c)
                    }
                    Some(WgslTemplateArg::Type(t)) => {
                        // A constant identifier parsed as a type expr
                        let expr = WgslExpr::new(WgslExprKind::Ident(t.name.clone()), t.span);
                        let c = self.eval_const_u32(&expr, "array element count")?;
                        if c == 0 {
                            return Err(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                t.span,
                                "array element count must be greater than 0",
                            ));
                        }
                        Some(c)
                    }
                    None => None,
                    _ => {
                        return Err(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            te.span,
                            "invalid array count template argument",
                        ));
                    }
                };
                let (ea, es) = type_align_and_size(&elem, &self.structs).unwrap_or((4, 4));
                let stride = round_up(ea, es);
                return Ok(WgslType::Array {
                    elem: Box::new(elem),
                    count,
                    stride,
                });
            }
            "atomic" => {
                let elem = match te.template_args.first() {
                    Some(WgslTemplateArg::Type(t)) => self.resolve_type_expr(t)?,
                    _ => {
                        return Err(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            te.span,
                            "`atomic` requires `i32` or `u32` type argument",
                        ));
                    }
                };
                if !matches!(elem, WgslType::I32 | WgslType::U32) {
                    return Err(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        te.span,
                        format!("`atomic` only supports `i32` or `u32`, found `{elem}`"),
                    ));
                }
                return Ok(WgslType::Atomic(Box::new(elem)));
            }
            "ptr" => {
                let space = match te.template_args.first() {
                    Some(WgslTemplateArg::AddressSpace(s)) => *s,
                    _ => {
                        return Err(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            te.span,
                            "`ptr` requires an address space as its first template argument",
                        ));
                    }
                };
                let inner = match te.template_args.get(1) {
                    Some(WgslTemplateArg::Type(t)) => self.resolve_type_expr(t)?,
                    _ => {
                        return Err(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            te.span,
                            "`ptr` requires a store type as its second template argument",
                        ));
                    }
                };
                let access = match te.template_args.get(2) {
                    Some(WgslTemplateArg::AccessMode(m)) => *m,
                    _ => space.default_access_mode(),
                };
                return Ok(WgslType::Ptr(space, Box::new(inner), access));
            }
            // Textures
            "texture_1d" | "texture_2d" | "texture_2d_array" | "texture_3d" | "texture_cube"
            | "texture_cube_array" | "texture_multisampled_2d" => {
                let sampled = match te.template_args.first() {
                    Some(WgslTemplateArg::Type(t)) => self.resolve_type_expr(t)?,
                    _ => WgslType::F32,
                };
                let kind = match sampled {
                    WgslType::F32 => TextureKind::SampledFloat,
                    WgslType::I32 => TextureKind::SampledSint,
                    WgslType::U32 => TextureKind::SampledUint,
                    _ => {
                        return Err(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            te.span,
                            format!("invalid sampled texture type `{sampled}`"),
                        ));
                    }
                };
                let (dim, arrayed, multisampled) = match name {
                    "texture_1d" => (TextureDim::D1, false, false),
                    "texture_2d" => (TextureDim::D2, false, false),
                    "texture_2d_array" => (TextureDim::D2, true, false),
                    "texture_3d" => (TextureDim::D3, false, false),
                    "texture_cube" => (TextureDim::Cube, false, false),
                    "texture_cube_array" => (TextureDim::Cube, true, false),
                    _ => (TextureDim::D2, false, true),
                };
                return Ok(WgslType::Texture {
                    dim,
                    kind,
                    multisampled,
                    arrayed,
                });
            }
            "texture_depth_2d"
            | "texture_depth_2d_array"
            | "texture_depth_cube"
            | "texture_depth_cube_array"
            | "texture_depth_multisampled_2d" => {
                let (dim, arrayed, multisampled) = match name {
                    "texture_depth_2d" => (TextureDim::D2, false, false),
                    "texture_depth_2d_array" => (TextureDim::D2, true, false),
                    "texture_depth_cube" => (TextureDim::Cube, false, false),
                    "texture_depth_cube_array" => (TextureDim::Cube, true, false),
                    _ => (TextureDim::D2, false, true),
                };
                return Ok(WgslType::Texture {
                    dim,
                    kind: TextureKind::Depth,
                    multisampled,
                    arrayed,
                });
            }
            "texture_storage_1d"
            | "texture_storage_2d"
            | "texture_storage_2d_array"
            | "texture_storage_3d" => {
                let fmt = match te.template_args.first() {
                    Some(WgslTemplateArg::TexelFormat(f)) => *f,
                    _ => {
                        return Err(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            te.span,
                            "storage texture requires a texel format",
                        ));
                    }
                };
                let access = match te.template_args.get(1) {
                    Some(WgslTemplateArg::AccessMode(m)) => *m,
                    _ => AccessMode::Write,
                };
                let (dim, arrayed) = match name {
                    "texture_storage_1d" => (TextureDim::D1, false),
                    "texture_storage_2d" => (TextureDim::D2, false),
                    "texture_storage_2d_array" => (TextureDim::D2, true),
                    _ => (TextureDim::D3, false),
                };
                return Ok(WgslType::Texture {
                    dim,
                    kind: TextureKind::Storage(fmt, access),
                    multisampled: false,
                    arrayed,
                });
            }
            _ => {}
        }

        // User-defined type alias
        if let Some(ty) = self.type_aliases.get(name) {
            return Ok(ty.clone());
        }
        if let Some(alias_decl) = self.raw_aliases.get(name).copied() {
            if !self.resolving_types.insert(name.to_owned()) {
                return Err(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    te.span,
                    format!("cyclic type alias `{name}`"),
                ));
            }
            let resolved = self.resolve_type_expr(&alias_decl.ty);
            self.resolving_types.remove(name);
            let ty = resolved?;
            self.type_aliases.insert(name.to_owned(), ty.clone());
            return Ok(ty);
        }

        // User-defined struct
        if self.raw_structs.contains_key(name) {
            self.resolve_struct(name)?;
            return Ok(WgslType::Struct(name.to_owned()));
        }

        Err(WgslError::error(
            DiagnosticPhase::TypeChecker,
            te.span,
            format!("unknown type `{name}`"),
        ))
    }

    fn check_override(&mut self, o: &OverrideDecl) {
        let mut id = None;
        for attr in &o.attrs {
            if let WgslAttrKind::Id(e) = &attr.kind {
                match self.eval_const_u32(e, "@id") {
                    Ok(v) => id = Some(v),
                    Err(err) => self.errors.push(err),
                }
            }
        }
        let default_value = o.init.as_ref().and_then(|e| {
            let eval = ConstEvaluator::new(&self.const_values);
            eval.eval(e).ok()
        });
        let ty = if let Some(te) = &o.ty {
            match self.resolve_type_expr(te) {
                Ok(t) => t,
                Err(e) => {
                    self.errors.push(e);
                    return;
                }
            }
        } else if let Some(val) = &default_value {
            val.inferred_type().concretize()
        } else {
            self.errors.push(WgslError::error(
                DiagnosticPhase::TypeChecker,
                o.span,
                format!("override `{}` requires either a type annotation or initializer", o.name),
            ));
            return;
        };
        if !matches!(ty, WgslType::Bool | WgslType::I32 | WgslType::U32 | WgslType::F32 | WgslType::F16) {
            self.errors.push(WgslError::error(
                DiagnosticPhase::TypeChecker,
                o.span,
                format!("override `{}` must have a scalar type, found `{ty}`", o.name),
            ));
        }
        if let Some(val) = &default_value {
            self.const_values.insert(o.name.clone(), val.clone());
        }
        self.overrides.insert(
            o.name.clone(),
            OverrideInfo {
                name: o.name.clone(),
                ty,
                id,
                default_value,
                span: o.span,
            },
        );
    }

    fn check_global_var(&mut self, v: &GlobalVarDecl, used_bindings: &mut HashSet<(u32, u32)>) {
        let ty = if let Some(te) = &v.ty {
            match self.resolve_type_expr(te) {
                Ok(t) => t,
                Err(e) => {
                    self.errors.push(e);
                    return;
                }
            }
        } else if let Some(init) = &v.init {
            let eval = ConstEvaluator::new(&self.const_values);
            match eval.eval(init) {
                Ok(val) => val.inferred_type().concretize(),
                Err(_) => WgslType::F32,
            }
        } else {
            self.errors.push(WgslError::error(
                DiagnosticPhase::TypeChecker,
                v.span,
                format!("global variable `{}` requires a type annotation", v.name),
            ));
            return;
        };

        let address_space = match v.address_space {
            Some(s) => s,
            None => {
                if ty.is_handle() {
                    AddressSpace::Handle
                } else {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        v.span,
                        format!(
                            "module-scope non-handle variable `{}` must specify an address space (e.g. `var<uniform>`, `var<storage>`, `var<private>`, `var<workgroup>`)",
                            v.name
                        ),
                    ));
                    AddressSpace::Private
                }
            }
        };
        let access_mode = v
            .access_mode
            .unwrap_or_else(|| address_space.default_access_mode());

        let mut group = None;
        let mut binding = None;
        for attr in &v.attrs {
            match &attr.kind {
                WgslAttrKind::Group(e) => match self.eval_const_u32(e, "@group") {
                    Ok(g) => group = Some(g),
                    Err(err) => self.errors.push(err),
                },
                WgslAttrKind::Binding(e) => match self.eval_const_u32(e, "@binding") {
                    Ok(b) => binding = Some(b),
                    Err(err) => self.errors.push(err),
                },
                _ => {}
            }
        }

        match address_space {
            AddressSpace::Uniform | AddressSpace::Storage | AddressSpace::Handle => {
                match (group, binding) {
                    (Some(g), Some(b)) => {
                        if !used_bindings.insert((g, b)) {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                v.span,
                                format!("duplicate resource binding `@group({g}) @binding({b})` on `{}`", v.name),
                            ));
                        }
                    }
                    _ => {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            v.span,
                            format!(
                                "resource variable `{}` in `{address_space}` address space requires both `@group` and `@binding`",
                                v.name
                            ),
                        ));
                    }
                }
            }
            AddressSpace::Function => {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    v.span,
                    format!("module-scope variable `{}` cannot use `function` address space", v.name),
                ));
            }
            AddressSpace::Private | AddressSpace::Workgroup => {
                if group.is_some() || binding.is_some() {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        v.span,
                        format!(
                            "`{address_space}` variable `{}` cannot have `@group` or `@binding`",
                            v.name
                        ),
                    ));
                }
            }
        }

        if address_space == AddressSpace::Uniform {
            validate_uniform_layout(&ty, &self.structs, v.span, &mut self.errors);
        }

        if address_space == AddressSpace::Uniform && access_mode != AccessMode::Read {
            self.errors.push(WgslError::error(
                DiagnosticPhase::TypeChecker,
                v.span,
                "`uniform` variables only support `read` access mode",
            ));
        }

        self.globals.insert(
            v.name.clone(),
            GlobalVarInfo {
                name: v.name.clone(),
                ty,
                address_space,
                access_mode,
                group,
                binding,
                has_init: v.init.is_some(),
                span: v.span,
            },
        );
    }

    fn register_function_signature(&mut self, f: &FunctionDecl) {
        let mut stage: Option<ShaderStage> = None;
        let mut workgroup_size: Option<[u32; 3]> = None;

        for attr in &f.attrs {
            match &attr.kind {
                WgslAttrKind::Vertex => {
                    if stage.is_some() {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            attr.span,
                            "function cannot have multiple shader stage attributes",
                        ));
                    }
                    stage = Some(ShaderStage::Vertex);
                }
                WgslAttrKind::Fragment => {
                    if stage.is_some() {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            attr.span,
                            "function cannot have multiple shader stage attributes",
                        ));
                    }
                    stage = Some(ShaderStage::Fragment);
                }
                WgslAttrKind::Compute => {
                    if stage.is_some() {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            attr.span,
                            "function cannot have multiple shader stage attributes",
                        ));
                    }
                    stage = Some(ShaderStage::Compute);
                }
                WgslAttrKind::WorkgroupSize { x, y, z } => {
                    let xv = self.eval_const_u32(x, "@workgroup_size x").unwrap_or(0);
                    let yv = y
                        .as_ref()
                        .map_or(1, |e| self.eval_const_u32(e, "@workgroup_size y").unwrap_or(0));
                    let zv = z
                        .as_ref()
                        .map_or(1, |e| self.eval_const_u32(e, "@workgroup_size z").unwrap_or(0));
                    if xv == 0 || yv == 0 || zv == 0 || xv > 65535 || yv > 65535 || zv > 65535 {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            attr.span,
                            format!(
                                "@workgroup_size({xv}, {yv}, {zv}) dimensions must be in 1..=65535"
                            ),
                        ));
                    }
                    workgroup_size = Some([xv.max(1), yv.max(1), zv.max(1)]);
                }
                _ => {}
            }
        }

        let mut params = Vec::with_capacity(f.params.len());
        let mut seen_params = HashSet::new();
        for p in &f.params {
            if !seen_params.insert(p.name.clone()) {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    p.span,
                    format!("duplicate parameter `{}` in function `{}`", p.name, f.name),
                ));
            }
            match self.resolve_type_expr(&p.ty) {
                Ok(ty) => params.push((p.name.clone(), ty)),
                Err(e) => {
                    self.errors.push(e);
                    params.push((p.name.clone(), WgslType::F32));
                }
            }
        }

        let return_ty = match &f.return_ty {
            Some(rt) => match self.resolve_type_expr(rt) {
                Ok(t) => t,
                Err(e) => {
                    self.errors.push(e);
                    WgslType::Void
                }
            },
            None => WgslType::Void,
        };

        let entry_point = stage.map(|st| {
            let ep = EntryPointInfo {
                name: f.name.clone(),
                stage: st,
                workgroup_size,
                span: f.span,
            };
            self.validate_entry_point_io(f, &params, &return_ty, &ep);
            self.entry_points.push(ep.clone());
            ep
        });

        self.functions.insert(
            f.name.clone(),
            FunctionInfo {
                name: f.name.clone(),
                params,
                return_ty,
                entry_point,
                span: f.span,
            },
        );
    }

    fn validate_entry_point_io(
        &mut self,
        f: &FunctionDecl,
        params: &[(String, WgslType)],
        return_ty: &WgslType,
        ep: &EntryPointInfo,
    ) {
        if ep.stage == ShaderStage::Compute && ep.workgroup_size.is_none() {
            self.errors.push(WgslError::error(
                DiagnosticPhase::TypeChecker,
                f.span,
                format!("`@compute` entry point `{}` requires `@workgroup_size(...)`", f.name),
            ));
        }

        let mut in_locations = HashSet::new();
        let mut in_builtins = HashSet::new();

        for (p, (_, pty)) in f.params.iter().zip(params.iter()) {
            if let WgslType::Struct(sname) = pty {
                if let Some(sinfo) = self.structs.get(sname).cloned() {
                    for m in &sinfo.members {
                        self.validate_io_item(
                            ep.stage,
                            true,
                            m.location,
                            m.builtin,
                            &m.ty,
                            &mut in_locations,
                            &mut in_builtins,
                            m.span,
                        );
                    }
                }
            } else {
                let (loc, bi) = self.extract_io_attrs(&p.attrs);
                self.validate_io_item(
                    ep.stage,
                    true,
                    loc,
                    bi,
                    pty,
                    &mut in_locations,
                    &mut in_builtins,
                    p.span,
                );
            }
        }

        let mut out_locations = HashSet::new();
        let mut out_builtins = HashSet::new();

        if *return_ty != WgslType::Void {
            if ep.stage == ShaderStage::Compute {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    f.span,
                    format!("`@compute` entry point `{}` must not have a return value", f.name),
                ));
            } else if let WgslType::Struct(sname) = return_ty {
                if let Some(sinfo) = self.structs.get(sname).cloned() {
                    for m in &sinfo.members {
                        self.validate_io_item(
                            ep.stage,
                            false,
                            m.location,
                            m.builtin,
                            &m.ty,
                            &mut out_locations,
                            &mut out_builtins,
                            m.span,
                        );
                    }
                }
            } else {
                let (loc, bi) = self.extract_io_attrs(&f.return_attrs);
                self.validate_io_item(
                    ep.stage,
                    false,
                    loc,
                    bi,
                    return_ty,
                    &mut out_locations,
                    &mut out_builtins,
                    f.span,
                );
            }
        }

        if ep.stage == ShaderStage::Vertex && !out_builtins.contains(&BuiltinValue::Position) {
            self.errors.push(WgslError::error(
                DiagnosticPhase::TypeChecker,
                f.span,
                format!(
                    "`@vertex` entry point `{}` must output `@builtin(position)`",
                    f.name
                ),
            ));
        }
    }

    fn extract_io_attrs(&mut self, attrs: &[WgslAttribute]) -> (Option<u32>, Option<BuiltinValue>) {
        let mut loc = None;
        let mut bi = None;
        for a in attrs {
            match &a.kind {
                WgslAttrKind::Location(e) => match self.eval_const_u32(e, "@location") {
                    Ok(v) => loc = Some(v),
                    Err(err) => self.errors.push(err),
                },
                WgslAttrKind::Builtin(b) => bi = Some(*b),
                _ => {}
            }
        }
        (loc, bi)
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_io_item(
        &mut self,
        stage: ShaderStage,
        is_input: bool,
        location: Option<u32>,
        builtin: Option<BuiltinValue>,
        ty: &WgslType,
        used_locations: &mut HashSet<u32>,
        used_builtins: &mut HashSet<BuiltinValue>,
        span: Span,
    ) {
        match (location, builtin) {
            (Some(_), Some(_)) => {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    span,
                    "entry-point IO item cannot have both `@location` and `@builtin`",
                ));
            }
            (None, None) => {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    span,
                    "entry-point IO item must specify `@location(...)` or `@builtin(...)`",
                ));
            }
            (Some(loc), None) => {
                if stage == ShaderStage::Compute {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        "`@compute` entry points cannot use `@location` attributes",
                    ));
                }
                if !used_locations.insert(loc) {
                    let dir = if is_input { "input" } else { "output" };
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("duplicate `@location({loc})` on entry-point {dir}"),
                    ));
                }
            }
            (None, Some(bi)) => {
                if !used_builtins.insert(bi) {
                    let dir = if is_input { "input" } else { "output" };
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("duplicate `@builtin({bi:?})` on entry-point {dir}"),
                    ));
                }
                let expected = bi.expected_type();
                if *ty != expected {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("`@builtin({bi:?})` requires type `{expected}`, found `{ty}`"),
                    ));
                }
            }
        }
    }

    fn check_function_body(&mut self, f: &FunctionDecl) {
        let info = match self.functions.get(&f.name) {
            Some(i) => i.clone(),
            None => return,
        };
        let mut scopes: Vec<HashMap<String, (WgslType, bool)>> = vec![HashMap::new()];
        for (pname, pty) in &info.params {
            scopes[0].insert(pname.clone(), (pty.clone(), false));
        }
        let mut local_consts = self.const_values.clone();
        let stage = info.entry_point.as_ref().map(|e| e.stage);
        for stmt in &f.body {
            self.check_stmt(stmt, &mut scopes, &mut local_consts, &info.return_ty, stage, 0);
        }
    }

    fn check_stmt(
        &mut self,
        stmt: &WgslStmt,
        scopes: &mut Vec<HashMap<String, (WgslType, bool)>>,
        local_consts: &mut HashMap<String, ConstValue>,
        return_ty: &WgslType,
        stage: Option<ShaderStage>,
        loop_depth: u32,
    ) {
        match stmt {
            WgslStmt::Empty(_) => {}
            WgslStmt::Block(stmts, _) => {
                scopes.push(HashMap::new());
                for s in stmts {
                    self.check_stmt(s, scopes, local_consts, return_ty, stage, loop_depth);
                }
                scopes.pop();
            }
            WgslStmt::Var {
                name,
                ty,
                init,
                span,
                ..
            } => {
                let decl_ty = ty.as_ref().and_then(|te| match self.resolve_type_expr(te) {
                    Ok(t) => Some(t),
                    Err(e) => {
                        self.errors.push(e);
                        None
                    }
                });
                let init_ty = init
                    .as_ref()
                    .map(|e| self.infer_expr(e, scopes, local_consts));
                let final_ty = match (decl_ty, init_ty) {
                    (Some(dt), Some(it)) => {
                        if !it.is_assignable_to(&dt) {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                *span,
                                format!("cannot initialize `var {name}: {dt}` with value of type `{it}`"),
                            ));
                        }
                        dt
                    }
                    (Some(dt), None) => dt,
                    (None, Some(it)) => it.concretize(),
                    (None, None) => {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            *span,
                            format!("`var {name}` requires either a type annotation or initializer"),
                        ));
                        WgslType::F32
                    }
                };
                if let Some(scope) = scopes.last_mut() {
                    scope.insert(name.clone(), (final_ty, true));
                }
            }
            WgslStmt::Let {
                name,
                ty,
                init,
                span,
            } => {
                let it = self.infer_expr(init, scopes, local_consts);
                let final_ty = if let Some(te) = ty {
                    match self.resolve_type_expr(te) {
                        Ok(dt) => {
                            if !it.is_assignable_to(&dt) {
                                self.errors.push(WgslError::error(
                                    DiagnosticPhase::TypeChecker,
                                    *span,
                                    format!("cannot initialize `let {name}: {dt}` with value of type `{it}`"),
                                ));
                            }
                            dt
                        }
                        Err(e) => {
                            self.errors.push(e);
                            it.concretize()
                        }
                    }
                } else {
                    it.concretize()
                };
                if let Some(scope) = scopes.last_mut() {
                    scope.insert(name.clone(), (final_ty, false));
                }
            }
            WgslStmt::Const {
                name,
                ty,
                init,
                span,
            } => {
                let eval = ConstEvaluator::new(local_consts);
                let val = match eval.eval(init) {
                    Ok(v) => v,
                    Err(e) => {
                        self.errors.push(e);
                        return;
                    }
                };
                let it = self.infer_expr(init, scopes, local_consts);
                let final_ty = if let Some(te) = ty {
                    match self.resolve_type_expr(te) {
                        Ok(dt) => {
                            if !it.is_assignable_to(&dt) {
                                self.errors.push(WgslError::error(
                                    DiagnosticPhase::TypeChecker,
                                    *span,
                                    format!("cannot initialize `const {name}: {dt}` with `{it}`"),
                                ));
                            }
                            dt
                        }
                        Err(e) => {
                            self.errors.push(e);
                            it
                        }
                    }
                } else {
                    it
                };
                local_consts.insert(name.clone(), val);
                if let Some(scope) = scopes.last_mut() {
                    scope.insert(name.clone(), (final_ty, false));
                }
            }
            WgslStmt::Assign { lhs, rhs, span } => {
                let lt = self.infer_expr(lhs, scopes, local_consts);
                let rt = self.infer_expr(rhs, scopes, local_consts);
                self.check_assignable_lhs(lhs, scopes);
                if !rt.is_assignable_to(&lt) {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        *span,
                        format!("cannot assign `{rt}` to `{lt}`"),
                    ));
                }
            }
            WgslStmt::CompoundAssign { lhs, op, rhs, span } => {
                let lt = self.infer_expr(lhs, scopes, local_consts);
                let rt = self.infer_expr(rhs, scopes, local_consts);
                self.check_assignable_lhs(lhs, scopes);
                let res = self.check_binary_op(op.to_binary_op(), &lt, &rt, *span);
                if !res.is_assignable_to(&lt) {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        *span,
                        format!("compound assignment result `{res}` is not assignable to `{lt}`"),
                    ));
                }
            }
            WgslStmt::Increment { target, span } | WgslStmt::Decrement { target, span } => {
                self.check_assignable_lhs(target, scopes);
                let t = self.infer_expr(target, scopes, local_consts);
                if !matches!(t, WgslType::I32 | WgslType::U32) {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        *span,
                        format!("increment/decrement requires `i32` or `u32`, found `{t}`"),
                    ));
                }
            }
            WgslStmt::PhonyAssign { rhs, .. } => {
                let _ = self.infer_expr(rhs, scopes, local_consts);
            }
            WgslStmt::If {
                cond,
                then_body,
                else_branch,
                ..
            } => {
                let ct = self.infer_expr(cond, scopes, local_consts);
                if ct != WgslType::Bool {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        cond.span,
                        format!("`if` condition must be `bool`, found `{ct}`"),
                    ));
                }
                scopes.push(HashMap::new());
                for s in then_body {
                    self.check_stmt(s, scopes, local_consts, return_ty, stage, loop_depth);
                }
                scopes.pop();
                if let Some(eb) = else_branch {
                    self.check_stmt(eb, scopes, local_consts, return_ty, stage, loop_depth);
                }
            }
            WgslStmt::Switch {
                selector, cases, ..
            } => {
                let st = self.infer_expr(selector, scopes, local_consts);
                if !st.is_integer_scalar() {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        selector.span,
                        format!("`switch` selector must be `i32` or `u32`, found `{st}`"),
                    ));
                }
                let mut has_default = false;
                for c in cases {
                    for sel in &c.selectors {
                        match sel {
                            None => {
                                if has_default {
                                    self.errors.push(WgslError::error(
                                        DiagnosticPhase::TypeChecker,
                                        c.span,
                                        "duplicate `default` clause in `switch` statement",
                                    ));
                                }
                                has_default = true;
                            }
                            Some(e) => {
                                let ct = self.infer_expr(e, scopes, local_consts);
                                if !ct.is_integer_scalar() {
                                    self.errors.push(WgslError::error(
                                        DiagnosticPhase::TypeChecker,
                                        e.span,
                                        format!("`case` selector must be integer, found `{ct}`"),
                                    ));
                                }
                            }
                        }
                    }
                    scopes.push(HashMap::new());
                    for s in &c.body {
                        self.check_stmt(s, scopes, local_consts, return_ty, stage, loop_depth + 1);
                    }
                    scopes.pop();
                }
            }
            WgslStmt::Loop {
                body, continuing, ..
            } => {
                scopes.push(HashMap::new());
                for s in body {
                    self.check_stmt(s, scopes, local_consts, return_ty, stage, loop_depth + 1);
                }
                if let Some(cont) = continuing {
                    for s in &cont.body {
                        self.check_stmt(s, scopes, local_consts, return_ty, stage, loop_depth + 1);
                    }
                    if let Some(bi) = &cont.break_if {
                        let bt = self.infer_expr(bi, scopes, local_consts);
                        if bt != WgslType::Bool {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                bi.span,
                                format!("`break if` condition must be `bool`, found `{bt}`"),
                            ));
                        }
                    }
                }
                scopes.pop();
            }
            WgslStmt::For {
                init,
                cond,
                update,
                body,
                ..
            } => {
                scopes.push(HashMap::new());
                if let Some(i) = init {
                    self.check_stmt(i, scopes, local_consts, return_ty, stage, loop_depth);
                }
                if let Some(c) = cond {
                    let ct = self.infer_expr(c, scopes, local_consts);
                    if ct != WgslType::Bool {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            c.span,
                            format!("`for` condition must be `bool`, found `{ct}`"),
                        ));
                    }
                }
                if let Some(u) = update {
                    self.check_stmt(u, scopes, local_consts, return_ty, stage, loop_depth + 1);
                }
                for s in body {
                    self.check_stmt(s, scopes, local_consts, return_ty, stage, loop_depth + 1);
                }
                scopes.pop();
            }
            WgslStmt::While { cond, body, .. } => {
                let ct = self.infer_expr(cond, scopes, local_consts);
                if ct != WgslType::Bool {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        cond.span,
                        format!("`while` condition must be `bool`, found `{ct}`"),
                    ));
                }
                scopes.push(HashMap::new());
                for s in body {
                    self.check_stmt(s, scopes, local_consts, return_ty, stage, loop_depth + 1);
                }
                scopes.pop();
            }
            WgslStmt::Break(span) => {
                if loop_depth == 0 {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        *span,
                        "`break` statement outside of loop or switch",
                    ));
                }
            }
            WgslStmt::Continue(span) => {
                if loop_depth == 0 {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        *span,
                        "`continue` statement outside of loop",
                    ));
                }
            }
            WgslStmt::Discard(span) => {
                if stage.is_some() && stage != Some(ShaderStage::Fragment) {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        *span,
                        "`discard` is only valid in fragment shaders",
                    ));
                }
            }
            WgslStmt::Return { value, span } => match (value, return_ty) {
                (None, WgslType::Void) => {}
                (Some(e), WgslType::Void) => {
                    let _ = self.infer_expr(e, scopes, local_consts);
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        *span,
                        "cannot return a value from a void function",
                    ));
                }
                (None, expected) => {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        *span,
                        format!("expected return value of type `{expected}`"),
                    ));
                }
                (Some(e), expected) => {
                    let actual = self.infer_expr(e, scopes, local_consts);
                    if !actual.is_assignable_to(expected) {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            e.span,
                            format!("return type mismatch: expected `{expected}`, found `{actual}`"),
                        ));
                    }
                }
            },
            WgslStmt::Call { expr, .. } => {
                let _ = self.infer_expr(expr, scopes, local_consts);
            }
            WgslStmt::ConstAssert(ca) => {
                self.check_const_assert(ca, local_consts);
            }
        }
    }

    fn check_assignable_lhs(
        &mut self,
        lhs: &WgslExpr,
        scopes: &[HashMap<String, (WgslType, bool)>],
    ) {
        match &lhs.kind {
            WgslExprKind::Ident(name) => {
                for scope in scopes.iter().rev() {
                    if let Some((_, is_mut)) = scope.get(name) {
                        if !is_mut {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                lhs.span,
                                format!("cannot assign to immutable binding `{name}`"),
                            ));
                        }
                        return;
                    }
                }
                if let Some(g) = self.globals.get(name) {
                    if g.access_mode == AccessMode::Read {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            lhs.span,
                            format!(
                                "cannot write to read-only `{}` variable `{name}`",
                                g.address_space
                            ),
                        ));
                    }
                    return;
                }
                if self.consts.contains_key(name) || self.overrides.contains_key(name) {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        lhs.span,
                        format!("cannot assign to constant `{name}`"),
                    ));
                }
            }
            WgslExprKind::Member { base, member } => {
                self.check_assignable_lhs(base, scopes);
                // If base is a vector, check no duplicate swizzle components on write!
                if let Some(WgslType::Vec(n, _)) = self.expr_types.get(&(base.span.start, base.span.end))
                    && let Some(indices) = parse_swizzle_indices(member, *n)
                {
                    let mut seen = [false; 4];
                    for idx in indices {
                        if seen[idx as usize] {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                lhs.span,
                                format!("cannot assign to swizzle `.{member}` with repeated component"),
                            ));
                            break;
                        }
                        seen[idx as usize] = true;
                    }
                }
            }
            WgslExprKind::Index { base, .. } => {
                self.check_assignable_lhs(base, scopes);
            }
            WgslExprKind::Unary {
                op: UnaryOp::Deref, ..
            } => {}
            WgslExprKind::Paren(inner) => self.check_assignable_lhs(inner, scopes),
            _ => {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    lhs.span,
                    "expression is not assignable",
                ));
            }
        }
    }

    fn lookup_var_type(
        &self,
        name: &str,
        scopes: &[HashMap<String, (WgslType, bool)>],
    ) -> Option<WgslType> {
        for scope in scopes.iter().rev() {
            if let Some((ty, _)) = scope.get(name) {
                return Some(ty.clone());
            }
        }
        if let Some(g) = self.globals.get(name) {
            return Some(g.ty.clone());
        }
        if let Some((ty, _)) = self.consts.get(name) {
            return Some(ty.clone());
        }
        if let Some(o) = self.overrides.get(name) {
            return Some(o.ty.clone());
        }
        None
    }

    fn infer_expr(
        &mut self,
        expr: &WgslExpr,
        scopes: &[HashMap<String, (WgslType, bool)>],
        local_consts: &HashMap<String, ConstValue>,
    ) -> WgslType {
        let ty = match &expr.kind {
            WgslExprKind::BoolLit(_) => WgslType::Bool,
            WgslExprKind::IntLit(_, suffix) => match suffix {
                IntSuffix::Abstract => WgslType::AbstractInt,
                IntSuffix::I32 => WgslType::I32,
                IntSuffix::U32 => WgslType::U32,
            },
            WgslExprKind::FloatLit(_, suffix) => match suffix {
                FloatSuffix::Abstract => WgslType::AbstractFloat,
                FloatSuffix::F32 => WgslType::F32,
                FloatSuffix::F16 => WgslType::F16,
            },
            WgslExprKind::Paren(inner) => self.infer_expr(inner, scopes, local_consts),
            WgslExprKind::Ident(name) => {
                if let Some(t) = self.lookup_var_type(name, scopes) {
                    t
                } else {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        expr.span,
                        format!("undeclared identifier `{name}`"),
                    ));
                    WgslType::F32
                }
            }
            WgslExprKind::Unary { op, expr: inner } => {
                let it = self.infer_expr(inner, scopes, local_consts);
                match op {
                    UnaryOp::Neg => {
                        if it.is_numeric_or_vec() && !matches!(it.scalar_type(), Some(WgslType::U32)) {
                            it
                        } else {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                expr.span,
                                format!("cannot negate value of type `{it}`"),
                            ));
                            it
                        }
                    }
                    UnaryOp::Not => {
                        if it.is_bool_or_bool_vec() {
                            it
                        } else {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                expr.span,
                                format!("logical `!` requires `bool` or `vecN<bool>`, found `{it}`"),
                            ));
                            WgslType::Bool
                        }
                    }
                    UnaryOp::BitNot => {
                        if it.is_integer_or_int_vec() {
                            it
                        } else {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                expr.span,
                                format!("bitwise `~` requires integer or integer vector, found `{it}`"),
                            ));
                            it
                        }
                    }
                    UnaryOp::Deref => match it {
                        WgslType::Ptr(_, inner_ty, _) => *inner_ty,
                        _ => {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                expr.span,
                                format!("cannot dereference non-pointer type `{it}`"),
                            ));
                            it
                        }
                    },
                    UnaryOp::AddrOf => {
                        let space = self.infer_address_space(inner);
                        let access = space.default_access_mode();
                        WgslType::Ptr(space, Box::new(it), access)
                    }
                }
            }
            WgslExprKind::Binary { op, lhs, rhs } => {
                let lt = self.infer_expr(lhs, scopes, local_consts);
                let rt = self.infer_expr(rhs, scopes, local_consts);
                self.check_binary_op(*op, &lt, &rt, expr.span)
            }
            WgslExprKind::Member { base, member } => {
                let bt = self.infer_expr(base, scopes, local_consts);
                let deref_bt = match bt {
                    WgslType::Ptr(_, inner, _) => *inner,
                    other => other,
                };
                match deref_bt {
                    WgslType::Vec(n, elem) => {
                        if let Some(indices) = parse_swizzle_indices(member, n) {
                            if indices.len() == 1 {
                                *elem
                            } else {
                                WgslType::Vec(indices.len() as u8, elem)
                            }
                        } else {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                expr.span,
                                format!("invalid vector swizzle `.{member}` on `vec{n}<{elem}>`"),
                            ));
                            *elem
                        }
                    }
                    WgslType::Struct(sname) => {
                        if let Some(sinfo) = self.structs.get(&sname) {
                            if let Some(m) = sinfo.members.iter().find(|m| m.name == *member) {
                                m.ty.clone()
                            } else {
                                self.errors.push(WgslError::error(
                                    DiagnosticPhase::TypeChecker,
                                    expr.span,
                                    format!("struct `{sname}` has no member `{member}`"),
                                ));
                                WgslType::F32
                            }
                        } else {
                            WgslType::F32
                        }
                    }
                    other => {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            expr.span,
                            format!("cannot access member `.{member}` on type `{other}`"),
                        ));
                        WgslType::F32
                    }
                }
            }
            WgslExprKind::Index { base, index } => {
                let bt = self.infer_expr(base, scopes, local_consts);
                let it = self.infer_expr(index, scopes, local_consts);
                if !it.is_integer_scalar() {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        index.span,
                        format!("index expression must be integer, found `{it}`"),
                    ));
                }
                let deref_bt = match bt {
                    WgslType::Ptr(_, inner, _) => *inner,
                    other => other,
                };
                match deref_bt {
                    WgslType::Array { elem, count, .. } => {
                        if let Some(max_len) = count
                            && let Ok(ConstValue::Int(idx)) = ConstEvaluator::new(local_consts).eval(index)
                            && (idx < 0 || idx >= max_len as i128)
                        {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                index.span,
                                format!("array index {idx} out of bounds for length {max_len}"),
                            ));
                        }
                        *elem
                    }
                    WgslType::Vec(_, elem) => *elem,
                    WgslType::Mat(_, rows, elem) => WgslType::Vec(rows, elem),
                    other => {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            expr.span,
                            format!("cannot index into type `{other}`"),
                        ));
                        WgslType::F32
                    }
                }
            }
            WgslExprKind::Bitcast {
                target_ty,
                expr: inner,
            } => {
                let _ = self.infer_expr(inner, scopes, local_consts);
                match self.resolve_type_expr(target_ty) {
                    Ok(t) => t,
                    Err(e) => {
                        self.errors.push(e);
                        WgslType::U32
                    }
                }
            }
            WgslExprKind::Call {
                callee,
                template_args,
                args,
            } => {
                let arg_tys: Vec<WgslType> = args
                    .iter()
                    .map(|a| self.infer_expr(a, scopes, local_consts))
                    .collect();
                self.check_call(callee, template_args, &arg_tys, expr.span)
            }
        };

        self.expr_types
            .insert((expr.span.start, expr.span.end), ty.clone());
        ty
    }

    fn infer_address_space(&self, expr: &WgslExpr) -> AddressSpace {
        match &expr.kind {
            WgslExprKind::Ident(name) => self
                .globals
                .get(name)
                .map_or(AddressSpace::Function, |g| g.address_space),
            WgslExprKind::Member { base, .. } | WgslExprKind::Index { base, .. } => {
                self.infer_address_space(base)
            }
            _ => AddressSpace::Function,
        }
    }

    fn check_binary_op(
        &mut self,
        op: BinaryOp,
        lhs: &WgslType,
        rhs: &WgslType,
        span: Span,
    ) -> WgslType {
        match op {
            BinaryOp::LogAnd | BinaryOp::LogOr => {
                if *lhs != WgslType::Bool || *rhs != WgslType::Bool {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("logical `{op:?}` requires `bool` operands, found `{lhs}` and `{rhs}`"),
                    ));
                }
                WgslType::Bool
            }
            BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                match (lhs, rhs) {
                    (WgslType::Vec(n1, _), WgslType::Vec(n2, _)) if n1 == n2 => {
                        WgslType::Vec(*n1, Box::new(WgslType::Bool))
                    }
                    _ => {
                        if !lhs.is_assignable_to(rhs) && !rhs.is_assignable_to(lhs) {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                span,
                                format!("incompatible operands for comparison: `{lhs}` and `{rhs}`"),
                            ));
                        }
                        WgslType::Bool
                    }
                }
            }
            BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::Shl | BinaryOp::Shr => {
                if !lhs.is_integer_or_int_vec() || !rhs.is_integer_or_int_vec() {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("bitwise/shift `{op:?}` requires integer operands, found `{lhs}` and `{rhs}`"),
                    ));
                }
                common_numeric_type(lhs, rhs).unwrap_or_else(|| lhs.clone())
            }
            BinaryOp::Mul => {
                // Matrix * Vector, Vector * Matrix, Matrix * Matrix, Matrix * Scalar, Vector * Scalar
                match (lhs, rhs) {
                    (WgslType::Mat(c, r, e), WgslType::Vec(n, _)) if c == n => {
                        WgslType::Vec(*r, e.clone())
                    }
                    (WgslType::Vec(n, _), WgslType::Mat(c, r, e)) if r == n => {
                        WgslType::Vec(*c, e.clone())
                    }
                    (WgslType::Mat(c1, r1, e), WgslType::Mat(c2, r2, _)) if c1 == r2 => {
                        WgslType::Mat(*c2, *r1, e.clone())
                    }
                    (WgslType::Mat(c, r, e), s) | (s, WgslType::Mat(c, r, e)) if s.is_numeric_scalar() => {
                        WgslType::Mat(*c, *r, e.clone())
                    }
                    (WgslType::Vec(n, e), s) | (s, WgslType::Vec(n, e)) if s.is_numeric_scalar() => {
                        let se = common_numeric_type(e, s).unwrap_or_else(|| (**e).clone());
                        WgslType::Vec(*n, Box::new(se))
                    }
                    _ => {
                        if let Some(common) = common_numeric_type(lhs, rhs) {
                            common
                        } else {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                span,
                                format!("incompatible operands for `*`: `{lhs}` and `{rhs}`"),
                            ));
                            lhs.clone()
                        }
                    }
                }
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Div | BinaryOp::Rem => {
                match (lhs, rhs) {
                    (WgslType::Vec(n, e), s) | (s, WgslType::Vec(n, e)) if s.is_numeric_scalar() => {
                        let se = common_numeric_type(e, s).unwrap_or_else(|| (**e).clone());
                        WgslType::Vec(*n, Box::new(se))
                    }
                    (WgslType::Mat(c1, r1, e), WgslType::Mat(c2, r2, _))
                        if c1 == c2 && r1 == r2 && matches!(op, BinaryOp::Add | BinaryOp::Sub) =>
                    {
                        WgslType::Mat(*c1, *r1, e.clone())
                    }
                    _ => {
                        if let Some(common) = common_numeric_type(lhs, rhs) {
                            common
                        } else {
                            self.errors.push(WgslError::error(
                                DiagnosticPhase::TypeChecker,
                                span,
                                format!("incompatible operands for `{op:?}`: `{lhs}` and `{rhs}`"),
                            ));
                            lhs.clone()
                        }
                    }
                }
            }
        }
    }

    fn check_call(
        &mut self,
        callee: &str,
        template_args: &[WgslTemplateArg],
        arg_tys: &[WgslType],
        span: Span,
    ) -> WgslType {
        // 1. User-defined function call
        if let Some(finfo) = self.functions.get(callee).cloned() {
            if finfo.params.len() != arg_tys.len() {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    span,
                    format!(
                        "function `{callee}` expects {} argument(s), got {}",
                        finfo.params.len(),
                        arg_tys.len()
                    ),
                ));
            } else {
                for ((pname, pty), aty) in finfo.params.iter().zip(arg_tys.iter()) {
                    if !aty.is_assignable_to(pty) {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            span,
                            format!(
                                "argument `{pname}` of `{callee}` expects `{pty}`, found `{aty}`"
                            ),
                        ));
                    }
                }
            }
            return finfo.return_ty;
        }

        // 2. Struct constructor
        if let Some(sinfo) = self.structs.get(callee).cloned() {
            if !arg_tys.is_empty() && arg_tys.len() != sinfo.members.len() {
                self.errors.push(WgslError::error(
                    DiagnosticPhase::TypeChecker,
                    span,
                    format!(
                        "struct constructor `{callee}` expects 0 or {} argument(s), got {}",
                        sinfo.members.len(),
                        arg_tys.len()
                    ),
                ));
            } else {
                for (m, aty) in sinfo.members.iter().zip(arg_tys.iter()) {
                    if !aty.is_assignable_to(&m.ty) {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            span,
                            format!(
                                "struct `{callee}` member `{}` expects `{}`, found `{aty}`",
                                m.name, m.ty
                            ),
                        ));
                    }
                }
            }
            return WgslType::Struct(callee.to_owned());
        }

        // 3. Type constructors (scalars, vecN, matCxR, array, type aliases)
        if let Some(ctor_ty) = self.try_type_constructor(callee, template_args, arg_tys, span) {
            return ctor_ty;
        }

        // 4. WGSL Built-in functions (50+ functions)
        if let Some(ret) = self.check_builtin_call(callee, arg_tys, span) {
            return ret;
        }

        self.errors.push(WgslError::error(
            DiagnosticPhase::TypeChecker,
            span,
            format!("unknown function or type constructor `{callee}`"),
        ));
        WgslType::F32
    }

    fn try_type_constructor(
        &mut self,
        callee: &str,
        template_args: &[WgslTemplateArg],
        arg_tys: &[WgslType],
        span: Span,
    ) -> Option<WgslType> {
        let ty = self.type_constructor_target(callee, template_args, arg_tys, span)?;
        let via_alias = self.type_aliases.contains_key(callee);
        match &ty {
            WgslType::Mat(cols, rows, _) => {
                self.check_matrix_constructor_args(callee, *cols, *rows, arg_tys, span);
            }
            WgslType::Vec(n, _) if via_alias && arg_tys.len() > 1 => {
                let count: u32 = arg_tys
                    .iter()
                    .map(|t| match t {
                        WgslType::Vec(k, _) => u32::from(*k),
                        _ => 1,
                    })
                    .sum();
                if count != u32::from(*n) {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("`{callee}` constructor expects {n} components, got {count}"),
                    ));
                }
            }
            _ => {}
        }
        Some(ty)
    }

    /// A matrix constructor takes nothing (zero value), one matrix of the same shape,
    /// `cols` column vectors of `rows` components, or `cols * rows` scalars.
    fn check_matrix_constructor_args(
        &mut self,
        callee: &str,
        cols: u8,
        rows: u8,
        arg_tys: &[WgslType],
        span: Span,
    ) {
        let ok = match arg_tys {
            [] => true,
            [WgslType::Mat(c, r, _)] => *c == cols && *r == rows,
            _ if arg_tys.len() == usize::from(cols) => arg_tys
                .iter()
                .all(|t| matches!(t, WgslType::Vec(k, _) if *k == rows)),
            _ if arg_tys.len() == usize::from(cols) * usize::from(rows) => {
                arg_tys.iter().all(WgslType::is_scalar)
            }
            _ => false,
        };
        if !ok {
            self.errors.push(WgslError::error(
                DiagnosticPhase::TypeChecker,
                span,
                format!(
                    "`{callee}` constructor expects {cols} column vectors of {rows} components \
                     or {} scalars",
                    usize::from(cols) * usize::from(rows)
                ),
            ));
        }
    }

    fn type_constructor_target(
        &mut self,
        callee: &str,
        template_args: &[WgslTemplateArg],
        arg_tys: &[WgslType],
        span: Span,
    ) -> Option<WgslType> {
        match callee {
            "bool" => Some(WgslType::Bool),
            "i32" => Some(WgslType::I32),
            "u32" => Some(WgslType::U32),
            "f32" => Some(WgslType::F32),
            "f16" => Some(WgslType::F16),
            "vec2f" => Some(WgslType::Vec(2, Box::new(WgslType::F32))),
            "vec3f" => Some(WgslType::Vec(3, Box::new(WgslType::F32))),
            "vec4f" => Some(WgslType::Vec(4, Box::new(WgslType::F32))),
            "vec2i" => Some(WgslType::Vec(2, Box::new(WgslType::I32))),
            "vec3i" => Some(WgslType::Vec(3, Box::new(WgslType::I32))),
            "vec4i" => Some(WgslType::Vec(4, Box::new(WgslType::I32))),
            "vec2u" => Some(WgslType::Vec(2, Box::new(WgslType::U32))),
            "vec3u" => Some(WgslType::Vec(3, Box::new(WgslType::U32))),
            "vec4u" => Some(WgslType::Vec(4, Box::new(WgslType::U32))),
            "vec2h" => Some(WgslType::Vec(2, Box::new(WgslType::F16))),
            "vec3h" => Some(WgslType::Vec(3, Box::new(WgslType::F16))),
            "vec4h" => Some(WgslType::Vec(4, Box::new(WgslType::F16))),
            "mat2x2f" => Some(WgslType::Mat(2, 2, Box::new(WgslType::F32))),
            "mat3x3f" => Some(WgslType::Mat(3, 3, Box::new(WgslType::F32))),
            "mat4x4f" => Some(WgslType::Mat(4, 4, Box::new(WgslType::F32))),
            "vec2" | "vec3" | "vec4" => {
                let n = match callee {
                    "vec2" => 2,
                    "vec3" => 3,
                    _ => 4,
                };
                let elem = if let Some(WgslTemplateArg::Type(t)) = template_args.first() {
                    self.resolve_type_expr(t).unwrap_or(WgslType::F32)
                } else {
                    arg_tys
                        .first()
                        .and_then(|a| a.scalar_type())
                        .cloned()
                        .unwrap_or(WgslType::F32)
                        .concretize()
                };
                // Validate component count (0 for zero-init, 1 for splat, or sum == n)
                if arg_tys.len() > 1 {
                    let count: u8 = arg_tys
                        .iter()
                        .map(|t| match t {
                            WgslType::Vec(k, _) => *k,
                            _ => 1,
                        })
                        .sum();
                    if count != n {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            span,
                            format!("`{callee}` constructor expects {n} components, got {count}"),
                        ));
                    }
                }
                Some(WgslType::Vec(n, Box::new(elem)))
            }
            "mat2x2" | "mat2x3" | "mat2x4" | "mat3x2" | "mat3x3" | "mat3x4" | "mat4x2"
            | "mat4x3" | "mat4x4" => {
                let bytes = callee.as_bytes();
                let cols = bytes[3] - b'0';
                let rows = bytes[5] - b'0';
                let elem = if let Some(WgslTemplateArg::Type(t)) = template_args.first() {
                    self.resolve_type_expr(t).unwrap_or(WgslType::F32)
                } else {
                    WgslType::F32
                };
                Some(WgslType::Mat(cols, rows, Box::new(elem)))
            }
            "array" => {
                if !template_args.is_empty() {
                    let te = WgslTypeExpr {
                        name: callee.to_owned(),
                        template_args: template_args.to_vec(),
                        span,
                    };
                    Some(self.resolve_type_expr(&te).unwrap_or(WgslType::F32))
                } else {
                    let elem = arg_tys.first().cloned().unwrap_or(WgslType::F32).concretize();
                    let (ea, es) = type_align_and_size(&elem, &self.structs).unwrap_or((4, 4));
                    Some(WgslType::Array {
                        elem: Box::new(elem),
                        count: Some(arg_tys.len() as u32),
                        stride: round_up(ea, es),
                    })
                }
            }
            _ => self.type_aliases.get(callee).cloned(),
        }
    }

    fn check_builtin_call(
        &mut self,
        name: &str,
        args: &[WgslType],
        span: Span,
    ) -> Option<WgslType> {
        match name {
            // Unary float/numeric math builtins: T -> T
            "abs" | "acos" | "asin" | "atan" | "ceil" | "cos" | "cosh" | "degrees" | "exp"
            | "exp2" | "floor" | "fract" | "inverseSqrt" | "log" | "log2" | "radians" | "round"
            | "saturate" | "sign" | "sin" | "sinh" | "sqrt" | "tan" | "tanh" | "trunc" => {
                if args.len() != 1 || !args[0].is_numeric_or_vec() {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("builtin `{name}` expects 1 numeric scalar or vector argument"),
                    ));
                }
                Some(args.first().cloned().unwrap_or(WgslType::F32).concretize())
            }
            // Binary math builtins: (T, T) -> T
            "min" | "max" | "pow" | "atan2" | "step" | "reflect" => {
                if args.len() != 2 {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("builtin `{name}` expects 2 arguments, got {}", args.len()),
                    ));
                }
                Some(args.first().cloned().unwrap_or(WgslType::F32).concretize())
            }
            // Ternary math builtins: (T, T, T) -> T (or mix(vec, vec, scalar))
            "clamp" | "mix" | "fma" | "smoothstep" | "faceForward" | "refract" => {
                if args.len() != 3 {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("builtin `{name}` expects 3 arguments, got {}", args.len()),
                    ));
                }
                Some(args.first().cloned().unwrap_or(WgslType::F32).concretize())
            }
            // Vector geometric builtins
            "dot" => {
                if args.len() != 2 {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        "`dot` expects 2 vector arguments",
                    ));
                    return Some(WgslType::F32);
                }
                match (&args[0], &args[1]) {
                    (WgslType::Vec(n1, e1), WgslType::Vec(n2, _)) if n1 == n2 => {
                        Some(e1.concretize())
                    }
                    _ => {
                        self.errors.push(WgslError::error(
                            DiagnosticPhase::TypeChecker,
                            span,
                            format!("`dot` requires matching vectors, found `{}` and `{}`", args[0], args[1]),
                        ));
                        Some(WgslType::F32)
                    }
                }
            }
            "cross" => {
                if args.len() != 2
                    || !matches!(&args[0], WgslType::Vec(3, _))
                    || !matches!(&args[1], WgslType::Vec(3, _))
                {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        "`cross` expects two `vec3` arguments",
                    ));
                }
                Some(args.first().cloned().unwrap_or(WgslType::Vec(3, Box::new(WgslType::F32))).concretize())
            }
            "length" => {
                if args.len() != 1 || !args[0].is_float_or_float_vec() {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        "`length` expects 1 float or float vector argument",
                    ));
                }
                Some(
                    args.first()
                        .and_then(|a| a.scalar_type())
                        .cloned()
                        .unwrap_or(WgslType::F32)
                        .concretize(),
                )
            }
            "distance" => {
                if args.len() != 2 {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        "`distance` expects 2 arguments",
                    ));
                }
                Some(
                    args.first()
                        .and_then(|a| a.scalar_type())
                        .cloned()
                        .unwrap_or(WgslType::F32)
                        .concretize(),
                )
            }
            "normalize" => {
                if args.len() != 1 || !matches!(&args[0], WgslType::Vec(_, _)) {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        "`normalize` expects 1 float vector argument",
                    ));
                }
                Some(args.first().cloned().unwrap_or(WgslType::Vec(3, Box::new(WgslType::F32))).concretize())
            }
            // Matrix builtins
            "transpose" => match args.first() {
                Some(WgslType::Mat(c, r, e)) => Some(WgslType::Mat(*r, *c, e.clone())),
                _ => {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        "`transpose` expects a matrix argument",
                    ));
                    Some(WgslType::Mat(4, 4, Box::new(WgslType::F32)))
                }
            },
            "determinant" => match args.first() {
                Some(WgslType::Mat(c, r, e)) if c == r => Some((**e).clone()),
                _ => {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        "`determinant` expects a square matrix argument",
                    ));
                    Some(WgslType::F32)
                }
            },
            // Logical & select builtins
            "all" | "any" => {
                if args.len() != 1 || !args[0].is_bool_or_bool_vec() {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("`{name}` expects a `bool` or `vecN<bool>` argument"),
                    ));
                }
                Some(WgslType::Bool)
            }
            "select" => {
                if args.len() != 3 || !args[2].is_bool_or_bool_vec() {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        "`select(f, t, cond)` expects 3 arguments with boolean `cond`",
                    ));
                }
                Some(args.first().cloned().unwrap_or(WgslType::F32).concretize())
            }
            // Bit manipulation & packing builtins
            "countLeadingZeros" | "countOneBits" | "countTrailingZeros" | "reverseBits" => {
                Some(args.first().cloned().unwrap_or(WgslType::U32).concretize())
            }
            "extractBits" | "insertBits" => {
                Some(args.first().cloned().unwrap_or(WgslType::U32).concretize())
            }
            "pack4x8snorm" | "pack4x8unorm" | "pack2x16float" => Some(WgslType::U32),
            "unpack4x8snorm" | "unpack4x8unorm" => Some(WgslType::Vec(4, Box::new(WgslType::F32))),
            "unpack2x16float" => Some(WgslType::Vec(2, Box::new(WgslType::F32))),
            // Derivatives
            "dpdx" | "dpdy" | "fwidth" | "dpdxCoarse" | "dpdyCoarse" | "fwidthCoarse"
            | "dpdxFine" | "dpdyFine" | "fwidthFine" => {
                if args.len() != 1 || !args[0].is_float_or_float_vec() {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("derivative builtin `{name}` expects 1 float/vec argument"),
                    ));
                }
                Some(args.first().cloned().unwrap_or(WgslType::F32).concretize())
            }
            // Texture builtins
            "textureSample" | "textureSampleLevel" | "textureSampleBias" => {
                if args.len() < 3 {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("`{name}` expects at least 3 arguments (texture, sampler, coords)"),
                    ));
                }
                Some(WgslType::Vec(4, Box::new(WgslType::F32)))
            }
            "textureSampleCompare" => Some(WgslType::F32),
            "textureLoad" => {
                let elem = match args.first() {
                    Some(WgslType::Texture {
                        kind: TextureKind::SampledSint,
                        ..
                    }) => WgslType::I32,
                    Some(WgslType::Texture {
                        kind: TextureKind::SampledUint,
                        ..
                    }) => WgslType::U32,
                    Some(WgslType::Texture {
                        kind: TextureKind::Storage(fmt, _),
                        ..
                    }) => fmt.channel_type(),
                    _ => WgslType::F32,
                };
                Some(WgslType::Vec(4, Box::new(elem)))
            }
            "textureStore" => Some(WgslType::Void),
            "textureDimensions" => match args.first() {
                Some(WgslType::Texture { dim, .. }) => match dim {
                    TextureDim::D1 => Some(WgslType::U32),
                    TextureDim::D2 | TextureDim::Cube => Some(WgslType::Vec(2, Box::new(WgslType::U32))),
                    TextureDim::D3 => Some(WgslType::Vec(3, Box::new(WgslType::U32))),
                },
                _ => Some(WgslType::Vec(2, Box::new(WgslType::U32))),
            },
            "arrayLength" => Some(WgslType::U32),
            // Synchronization / barriers
            "workgroupBarrier" | "storageBarrier" | "textureBarrier" => {
                if !args.is_empty() {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        format!("`{name}` takes 0 arguments"),
                    ));
                }
                Some(WgslType::Void)
            }
            "workgroupUniformLoad" => match args.first() {
                Some(WgslType::Ptr(AddressSpace::Workgroup, inner, _)) => Some((**inner).clone()),
                _ => {
                    self.errors.push(WgslError::error(
                        DiagnosticPhase::TypeChecker,
                        span,
                        "`workgroupUniformLoad` expects a `ptr<workgroup, T>` argument",
                    ));
                    Some(WgslType::U32)
                }
            },
            // Atomics
            "atomicLoad" => match args.first() {
                Some(WgslType::Ptr(_, inner, _)) => match inner.as_ref() {
                    WgslType::Atomic(scalar) => Some((**scalar).clone()),
                    _ => Some(WgslType::U32),
                },
                _ => Some(WgslType::U32),
            },
            "atomicStore" => Some(WgslType::Void),
            "atomicAdd" | "atomicSub" | "atomicMax" | "atomicMin" | "atomicAnd" | "atomicOr"
            | "atomicXor" | "atomicExchange" => match args.first() {
                Some(WgslType::Ptr(_, inner, _)) => match inner.as_ref() {
                    WgslType::Atomic(scalar) => Some((**scalar).clone()),
                    _ => Some(WgslType::U32),
                },
                _ => Some(WgslType::U32),
            },
            _ => None,
        }
    }
}

fn common_numeric_type(a: &WgslType, b: &WgslType) -> Option<WgslType> {
    if a == b {
        return Some(a.clone());
    }
    if a.is_assignable_to(b) {
        return Some(b.clone());
    }
    if b.is_assignable_to(a) {
        return Some(a.clone());
    }
    match (a, b) {
        (WgslType::Vec(n1, e1), WgslType::Vec(n2, e2)) if n1 == n2 => {
            common_numeric_type(e1, e2).map(|e| WgslType::Vec(*n1, Box::new(e)))
        }
        _ => None,
    }
}

/// WGSL Control-Flow & Value Uniformity Analyzer.
///
/// Tracks whether each variable, expression, and control-flow path is uniform across
/// invocations in a workgroup/quad, and rejects non-uniform calls to barriers
/// (`workgroupBarrier`, `storageBarrier`, `textureBarrier`, `workgroupUniformLoad`)
/// and implicit-derivative operations (`textureSample`, `textureSampleBias`,
/// `textureSampleCompare`, `dpdx`, `dpdy`, `fwidth`).
pub struct UniformityAnalyzer<'a> {
    module: &'a WgslModule,
    globals: &'a HashMap<String, GlobalVarInfo>,
    functions: &'a HashMap<String, FunctionInfo>,
    structs: &'a HashMap<String, StructInfo>,
    /// Functions that transitively require uniform control flow (contain barriers/derivatives).
    fn_requires_uniform_cf: HashSet<String>,
}

impl<'a> UniformityAnalyzer<'a> {
    pub fn new(
        module: &'a WgslModule,
        globals: &'a HashMap<String, GlobalVarInfo>,
        functions: &'a HashMap<String, FunctionInfo>,
        structs: &'a HashMap<String, StructInfo>,
    ) -> Self {
        Self {
            module,
            globals,
            functions,
            structs,
            fn_requires_uniform_cf: HashSet::new(),
        }
    }

    /// Runs uniformity analysis over all functions in the module.
    pub fn analyze(&mut self, errors: &mut Vec<WgslError>) {
        // Compute transitive set of functions requiring uniform control flow.
        let mut changed = true;
        while changed {
            changed = false;
            for decl in &self.module.decls {
                if let WgslDecl::Function(f) = decl
                    && !self.fn_requires_uniform_cf.contains(&f.name)
                    && self.stmts_call_collective(&f.body)
                {
                    self.fn_requires_uniform_cf.insert(f.name.clone());
                    changed = true;
                }
            }
        }

        // Analyze each function body.
        for decl in &self.module.decls {
            if let WgslDecl::Function(f) = decl {
                let mut var_uniformity: HashMap<String, Uniformity> = HashMap::new();
                let is_entry = self
                    .functions
                    .get(&f.name)
                    .is_some_and(|fi| fi.entry_point.is_some());

                for p in &f.params {
                    let u = if is_entry {
                        self.param_entry_uniformity(p)
                    } else {
                        // Helper function parameters conservatively assumed uniform unless tainted
                        Uniformity::Uniform
                    };
                    var_uniformity.insert(p.name.clone(), u);
                }

                let mut cf = Uniformity::Uniform;
                for stmt in &f.body {
                    let (taints_after, _) =
                        self.check_stmt(stmt, &mut var_uniformity, cf, errors);
                    if taints_after {
                        cf = Uniformity::NonUniform;
                    }
                }
            }
        }
    }

    fn param_entry_uniformity(&self, p: &FunctionParam) -> Uniformity {
        for attr in &p.attrs {
            if let WgslAttrKind::Builtin(b) = attr.kind {
                return if b.is_uniform() {
                    Uniformity::Uniform
                } else {
                    Uniformity::NonUniform
                };
            }
            if matches!(attr.kind, WgslAttrKind::Location(_)) {
                return Uniformity::NonUniform;
            }
        }
        // Struct parameter: check if all members are uniform builtins
        if let Some(sinfo) = self.structs.get(&p.ty.name) {
            let all_uniform = sinfo
                .members
                .iter()
                .all(|m| m.builtin.is_some_and(BuiltinValue::is_uniform));
            return if all_uniform {
                Uniformity::Uniform
            } else {
                Uniformity::NonUniform
            };
        }
        Uniformity::NonUniform
    }

    fn stmts_call_collective(&self, stmts: &[WgslStmt]) -> bool {
        for stmt in stmts {
            match stmt {
                WgslStmt::Block(s, _) => {
                    if self.stmts_call_collective(s) {
                        return true;
                    }
                }
                WgslStmt::Var { init: Some(e), .. }
                | WgslStmt::Let { init: e, .. }
                | WgslStmt::PhonyAssign { rhs: e, .. }
                | WgslStmt::Call { expr: e, .. }
                | WgslStmt::Return { value: Some(e), .. } => {
                    if self.expr_calls_collective(e) {
                        return true;
                    }
                }
                WgslStmt::Assign { lhs, rhs, .. } | WgslStmt::CompoundAssign { lhs, rhs, .. } => {
                    if self.expr_calls_collective(lhs) || self.expr_calls_collective(rhs) {
                        return true;
                    }
                }
                WgslStmt::If {
                    cond,
                    then_body,
                    else_branch,
                    ..
                } => {
                    if self.expr_calls_collective(cond)
                        || self.stmts_call_collective(then_body)
                        || else_branch
                            .as_deref()
                            .is_some_and(|eb| self.stmts_call_collective(std::slice::from_ref(eb)))
                    {
                        return true;
                    }
                }
                WgslStmt::Switch {
                    selector, cases, ..
                } => {
                    if self.expr_calls_collective(selector)
                        || cases.iter().any(|c| self.stmts_call_collective(&c.body))
                    {
                        return true;
                    }
                }
                WgslStmt::Loop {
                    body, continuing, ..
                } => {
                    if self.stmts_call_collective(body)
                        || continuing
                            .as_ref()
                            .is_some_and(|c| self.stmts_call_collective(&c.body))
                    {
                        return true;
                    }
                }
                WgslStmt::For {
                    init,
                    cond,
                    update,
                    body,
                    ..
                } => {
                    if init
                        .as_deref()
                        .is_some_and(|s| self.stmts_call_collective(std::slice::from_ref(s)))
                        || cond.as_ref().is_some_and(|e| self.expr_calls_collective(e))
                        || update
                            .as_deref()
                            .is_some_and(|s| self.stmts_call_collective(std::slice::from_ref(s)))
                        || self.stmts_call_collective(body)
                    {
                        return true;
                    }
                }
                WgslStmt::While { cond, body, .. }
                    if self.expr_calls_collective(cond) || self.stmts_call_collective(body) =>
                {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    fn expr_calls_collective(&self, expr: &WgslExpr) -> bool {
        match &expr.kind {
            WgslExprKind::Call { callee, args, .. } => {
                if is_collective_builtin(callee) || self.fn_requires_uniform_cf.contains(callee) {
                    return true;
                }
                args.iter().any(|a| self.expr_calls_collective(a))
            }
            WgslExprKind::Binary { lhs, rhs, .. } => {
                self.expr_calls_collective(lhs) || self.expr_calls_collective(rhs)
            }
            WgslExprKind::Unary { expr: inner, .. }
            | WgslExprKind::Paren(inner)
            | WgslExprKind::Member { base: inner, .. }
            | WgslExprKind::Bitcast { expr: inner, .. } => self.expr_calls_collective(inner),
            WgslExprKind::Index { base, index } => {
                self.expr_calls_collective(base) || self.expr_calls_collective(index)
            }
            _ => false,
        }
    }

    /// Returns `(taints_subsequent_cf, diverges)`.
    fn check_stmt(
        &self,
        stmt: &WgslStmt,
        vars: &mut HashMap<String, Uniformity>,
        cf: Uniformity,
        errors: &mut Vec<WgslError>,
    ) -> (bool, bool) {
        match stmt {
            WgslStmt::Block(stmts, _) => {
                let mut local_cf = cf;
                let mut taints = false;
                for s in stmts {
                    let (t, _) = self.check_stmt(s, vars, local_cf, errors);
                    if t {
                        local_cf = Uniformity::NonUniform;
                        taints = true;
                    }
                }
                (taints, false)
            }
            WgslStmt::Var { name, init, .. } => {
                let u = init
                    .as_ref()
                    .map_or(cf, |e| self.eval_expr(e, vars, cf, errors).join(cf));
                vars.insert(name.clone(), u);
                (false, false)
            }
            WgslStmt::Let { name, init, .. } => {
                let u = self.eval_expr(init, vars, cf, errors).join(cf);
                vars.insert(name.clone(), u);
                (false, false)
            }
            WgslStmt::Const { name, .. } => {
                vars.insert(name.clone(), Uniformity::Uniform);
                (false, false)
            }
            WgslStmt::Assign { lhs, rhs, .. } | WgslStmt::CompoundAssign { lhs, rhs, .. } => {
                let ru = self.eval_expr(rhs, vars, cf, errors).join(cf);
                if let Some(root) = lhs_root_ident(lhs) {
                    let prev = vars.get(root).copied().unwrap_or(Uniformity::Uniform);
                    vars.insert(root.to_owned(), prev.join(ru));
                }
                (false, false)
            }
            WgslStmt::Increment { target, .. } | WgslStmt::Decrement { target, .. } => {
                if let Some(root) = lhs_root_ident(target) {
                    let prev = vars.get(root).copied().unwrap_or(Uniformity::Uniform);
                    vars.insert(root.to_owned(), prev.join(cf));
                }
                (false, false)
            }
            WgslStmt::PhonyAssign { rhs, .. } | WgslStmt::Call { expr: rhs, .. } => {
                let _ = self.eval_expr(rhs, vars, cf, errors);
                (false, false)
            }
            WgslStmt::Return { value, .. } => {
                if let Some(v) = value {
                    let _ = self.eval_expr(v, vars, cf, errors);
                }
                (cf == Uniformity::NonUniform, true)
            }
            WgslStmt::Break(_) | WgslStmt::Continue(_) => (cf == Uniformity::NonUniform, true),
            WgslStmt::Discard(_) => (true, false),
            WgslStmt::If {
                cond,
                then_body,
                else_branch,
                ..
            } => {
                let cu = self.eval_expr(cond, vars, cf, errors);
                let branch_cf = cf.join(cu);
                let mut then_vars = vars.clone();
                let mut then_taints = false;
                let mut cur_cf = branch_cf;
                for s in then_body {
                    let (t, _) = self.check_stmt(s, &mut then_vars, cur_cf, errors);
                    if t {
                        cur_cf = Uniformity::NonUniform;
                        then_taints = true;
                    }
                }
                let mut else_vars = vars.clone();
                let mut else_taints = false;
                if let Some(eb) = else_branch {
                    let (t, _) = self.check_stmt(eb, &mut else_vars, branch_cf, errors);
                    else_taints = t;
                }
                // Join variable uniformity from both branches
                for (k, v) in then_vars {
                    let ev = else_vars.get(&k).copied().unwrap_or(Uniformity::Uniform);
                    vars.insert(k, v.join(ev));
                }
                for (k, v) in else_vars {
                    vars.entry(k).and_modify(|e| *e = e.join(v)).or_insert(v);
                }
                (then_taints || else_taints, false)
            }
            WgslStmt::Switch {
                selector, cases, ..
            } => {
                let su = self.eval_expr(selector, vars, cf, errors);
                let case_cf = cf.join(su);
                let mut any_taints = false;
                for c in cases {
                    let mut c_cf = case_cf;
                    for s in &c.body {
                        let (t, _) = self.check_stmt(s, vars, c_cf, errors);
                        if t {
                            c_cf = Uniformity::NonUniform;
                            any_taints = true;
                        }
                    }
                }
                (any_taints, false)
            }
            WgslStmt::While { cond, body, .. } => {
                let cu = self.eval_expr(cond, vars, cf, errors);
                let loop_cf = cf.join(cu);
                let mut cur_cf = loop_cf;
                for s in body {
                    let (t, _) = self.check_stmt(s, vars, cur_cf, errors);
                    if t {
                        cur_cf = Uniformity::NonUniform;
                    }
                }
                (cu == Uniformity::NonUniform, false)
            }
            WgslStmt::For {
                init,
                cond,
                update,
                body,
                ..
            } => {
                if let Some(i) = init {
                    self.check_stmt(i, vars, cf, errors);
                }
                let cu = cond
                    .as_ref()
                    .map_or(Uniformity::Uniform, |c| self.eval_expr(c, vars, cf, errors));
                let loop_cf = cf.join(cu);
                let mut cur_cf = loop_cf;
                for s in body {
                    let (t, _) = self.check_stmt(s, vars, cur_cf, errors);
                    if t {
                        cur_cf = Uniformity::NonUniform;
                    }
                }
                if let Some(u) = update {
                    self.check_stmt(u, vars, cur_cf, errors);
                }
                (cu == Uniformity::NonUniform, false)
            }
            WgslStmt::Loop {
                body, continuing, ..
            } => {
                let mut cur_cf = cf;
                for s in body {
                    let (t, _) = self.check_stmt(s, vars, cur_cf, errors);
                    if t {
                        cur_cf = Uniformity::NonUniform;
                    }
                }
                if let Some(cont) = continuing {
                    for s in &cont.body {
                        self.check_stmt(s, vars, cur_cf, errors);
                    }
                    if let Some(bi) = &cont.break_if {
                        let bu = self.eval_expr(bi, vars, cur_cf, errors);
                        if bu == Uniformity::NonUniform {
                            return (true, false);
                        }
                    }
                }
                (cur_cf == Uniformity::NonUniform, false)
            }
            WgslStmt::ConstAssert(_) | WgslStmt::Empty(_) => (false, false),
        }
    }

    fn eval_expr(
        &self,
        expr: &WgslExpr,
        vars: &HashMap<String, Uniformity>,
        cf: Uniformity,
        errors: &mut Vec<WgslError>,
    ) -> Uniformity {
        match &expr.kind {
            WgslExprKind::IntLit(_, _)
            | WgslExprKind::FloatLit(_, _)
            | WgslExprKind::BoolLit(_) => Uniformity::Uniform,
            WgslExprKind::Paren(inner)
            | WgslExprKind::Unary { expr: inner, .. }
            | WgslExprKind::Bitcast { expr: inner, .. } => self.eval_expr(inner, vars, cf, errors),
            WgslExprKind::Ident(name) => {
                if let Some(&u) = vars.get(name) {
                    return u;
                }
                if let Some(g) = self.globals.get(name) {
                    return match g.address_space {
                        AddressSpace::Uniform | AddressSpace::Handle => Uniformity::Uniform,
                        AddressSpace::Storage => {
                            if g.access_mode == AccessMode::Read {
                                Uniformity::Uniform
                            } else {
                                Uniformity::NonUniform
                            }
                        }
                        AddressSpace::Private | AddressSpace::Workgroup | AddressSpace::Function => {
                            Uniformity::NonUniform
                        }
                    };
                }
                Uniformity::Uniform
            }
            WgslExprKind::Member { base, .. } => self.eval_expr(base, vars, cf, errors),
            WgslExprKind::Index { base, index } => {
                let bu = self.eval_expr(base, vars, cf, errors);
                let iu = self.eval_expr(index, vars, cf, errors);
                bu.join(iu)
            }
            WgslExprKind::Binary { lhs, rhs, .. } => {
                let lu = self.eval_expr(lhs, vars, cf, errors);
                let ru = self.eval_expr(rhs, vars, cf, errors);
                lu.join(ru)
            }
            WgslExprKind::Call { callee, args, .. } => {
                let mut args_u = Uniformity::Uniform;
                for a in args {
                    args_u = args_u.join(self.eval_expr(a, vars, cf, errors));
                }
                if (is_collective_builtin(callee) || self.fn_requires_uniform_cf.contains(callee))
                    && cf != Uniformity::Uniform
                {
                    errors.push(
                        WgslError::error(
                            DiagnosticPhase::Uniformity,
                            expr.span,
                            format!(
                                "`{callee}` must only be called from uniform control flow, but current control flow is non-uniform"
                            ),
                        )
                        .with_note("control flow depends on a non-uniform value such as invocation ID, fragment input, or mutable storage"),
                    );
                }
                if callee == "workgroupUniformLoad" {
                    return Uniformity::Uniform;
                }
                if callee.starts_with("atomic") {
                    return Uniformity::NonUniform;
                }
                args_u
            }
        }
    }
}

fn is_collective_builtin(name: &str) -> bool {
    matches!(
        name,
        "workgroupBarrier"
            | "storageBarrier"
            | "textureBarrier"
            | "workgroupUniformLoad"
            | "textureSample"
            | "textureSampleBias"
            | "textureSampleCompare"
            | "dpdx"
            | "dpdy"
            | "fwidth"
            | "dpdxCoarse"
            | "dpdyCoarse"
            | "fwidthCoarse"
            | "dpdxFine"
            | "dpdyFine"
            | "fwidthFine"
    )
}

fn lhs_root_ident(expr: &WgslExpr) -> Option<&str> {
    match &expr.kind {
        WgslExprKind::Ident(n) => Some(n.as_str()),
        WgslExprKind::Member { base, .. }
        | WgslExprKind::Index { base, .. }
        | WgslExprKind::Paren(base)
        | WgslExprKind::Unary { expr: base, .. } => lhs_root_ident(base),
        _ => None,
    }
}

// ============================================================================
// SECTION 7: SPIR-V 1.5 BINARY EMITTER
// ============================================================================

/// SPIR-V magic number (`0x07230203`).
pub const SPIRV_MAGIC: u32 = 0x0723_0203;
/// SPIR-V 1.5 version word (`0x00010500`).
pub const SPIRV_VERSION_1_5: u32 = 0x0001_0500;
/// Nirvana WGSL compiler generator magic word.
pub const NIRVANA_GENERATOR_ID: u32 = 0x4E52_0001;

// SPIR-V Opcodes (SPIR-V 1.5 Specification)
const OP_NAME: u16 = 5;
const OP_MEMBER_NAME: u16 = 6;
const OP_EXT_INST_IMPORT: u16 = 11;
const OP_EXT_INST: u16 = 12;
const OP_MEMORY_MODEL: u16 = 14;
const OP_ENTRY_POINT: u16 = 15;
const OP_EXECUTION_MODE: u16 = 16;
const OP_CAPABILITY: u16 = 17;
const OP_TYPE_VOID: u16 = 19;
const OP_TYPE_BOOL: u16 = 20;
const OP_TYPE_INT: u16 = 21;
const OP_TYPE_FLOAT: u16 = 22;
const OP_TYPE_VECTOR: u16 = 23;
const OP_TYPE_MATRIX: u16 = 24;
const OP_TYPE_IMAGE: u16 = 25;
const OP_TYPE_SAMPLER: u16 = 26;
const OP_TYPE_SAMPLED_IMAGE: u16 = 27;
const OP_TYPE_ARRAY: u16 = 28;
const OP_TYPE_RUNTIME_ARRAY: u16 = 29;
const OP_TYPE_STRUCT: u16 = 30;
const OP_TYPE_POINTER: u16 = 32;
const OP_TYPE_FUNCTION: u16 = 33;
const OP_CONSTANT_TRUE: u16 = 41;
const OP_CONSTANT_FALSE: u16 = 42;
const OP_CONSTANT: u16 = 43;
const OP_CONSTANT_COMPOSITE: u16 = 44;
const OP_CONSTANT_NULL: u16 = 46;
const OP_FUNCTION: u16 = 54;
const OP_FUNCTION_PARAMETER: u16 = 55;
const OP_FUNCTION_END: u16 = 56;
const OP_FUNCTION_CALL: u16 = 57;
const OP_VARIABLE: u16 = 59;
const OP_LOAD: u16 = 61;
const OP_STORE: u16 = 62;
const OP_ACCESS_CHAIN: u16 = 65;
const OP_DECORATE: u16 = 71;
const OP_MEMBER_DECORATE: u16 = 72;
const OP_VECTOR_SHUFFLE: u16 = 79;
const OP_COMPOSITE_CONSTRUCT: u16 = 80;
const OP_COMPOSITE_EXTRACT: u16 = 81;
const OP_COMPOSITE_INSERT: u16 = 82;
const OP_TRANSPOSE: u16 = 84;
const OP_SAMPLED_IMAGE: u16 = 86;
const OP_IMAGE_SAMPLE_IMPLICIT_LOD: u16 = 87;
const OP_IMAGE_SAMPLE_EXPLICIT_LOD: u16 = 88;
const OP_IMAGE_FETCH: u16 = 95;
const OP_IMAGE_WRITE: u16 = 99;
const OP_IMAGE_QUERY_SIZE_LOD: u16 = 103;
const OP_CONVERT_F_TO_U: u16 = 109;
const OP_CONVERT_F_TO_S: u16 = 110;
const OP_CONVERT_S_TO_F: u16 = 111;
const OP_CONVERT_U_TO_F: u16 = 112;
const OP_BITCAST: u16 = 124;
const OP_S_NEGATE: u16 = 126;
const OP_F_NEGATE: u16 = 127;
const OP_I_ADD: u16 = 128;
const OP_F_ADD: u16 = 129;
const OP_I_SUB: u16 = 130;
const OP_F_SUB: u16 = 131;
const OP_I_MUL: u16 = 132;
const OP_F_MUL: u16 = 133;
const OP_U_DIV: u16 = 134;
const OP_S_DIV: u16 = 135;
const OP_F_DIV: u16 = 136;
const OP_U_MOD: u16 = 137;
const OP_S_REM: u16 = 138;
const OP_F_REM: u16 = 140;
const OP_VECTOR_TIMES_SCALAR: u16 = 142;
const OP_MATRIX_TIMES_SCALAR: u16 = 143;
const OP_VECTOR_TIMES_MATRIX: u16 = 144;
const OP_MATRIX_TIMES_VECTOR: u16 = 145;
const OP_MATRIX_TIMES_MATRIX: u16 = 146;
const OP_DOT: u16 = 148;
const OP_ANY: u16 = 154;
const OP_ALL: u16 = 155;
const OP_LOGICAL_EQUAL: u16 = 164;
const OP_LOGICAL_NOT_EQUAL: u16 = 165;
const OP_LOGICAL_OR: u16 = 166;
const OP_LOGICAL_AND: u16 = 167;
const OP_LOGICAL_NOT: u16 = 168;
const OP_SELECT: u16 = 169;
const OP_I_EQUAL: u16 = 170;
const OP_I_NOT_EQUAL: u16 = 171;
const OP_U_GREATER_THAN: u16 = 172;
const OP_S_GREATER_THAN: u16 = 173;
const OP_U_GREATER_THAN_EQUAL: u16 = 174;
const OP_S_GREATER_THAN_EQUAL: u16 = 175;
const OP_U_LESS_THAN: u16 = 176;
const OP_S_LESS_THAN: u16 = 177;
const OP_U_LESS_THAN_EQUAL: u16 = 178;
const OP_S_LESS_THAN_EQUAL: u16 = 179;
const OP_F_ORD_EQUAL: u16 = 180;
const OP_F_ORD_NOT_EQUAL: u16 = 182;
const OP_F_ORD_LESS_THAN: u16 = 184;
const OP_F_ORD_GREATER_THAN: u16 = 186;
const OP_F_ORD_LESS_THAN_EQUAL: u16 = 188;
const OP_F_ORD_GREATER_THAN_EQUAL: u16 = 190;
const OP_SHIFT_RIGHT_LOGICAL: u16 = 194;
const OP_SHIFT_RIGHT_ARITHMETIC: u16 = 195;
const OP_SHIFT_LEFT_LOGICAL: u16 = 196;
const OP_BITWISE_OR: u16 = 197;
const OP_BITWISE_XOR: u16 = 198;
const OP_BITWISE_AND: u16 = 199;
const OP_NOT: u16 = 200;
const OP_BIT_REVERSE: u16 = 204;
const OP_BIT_COUNT: u16 = 205;
const OP_D_PDX: u16 = 207;
const OP_D_PDY: u16 = 208;
const OP_FWIDTH: u16 = 209;
const OP_CONTROL_BARRIER: u16 = 224;
const OP_ATOMIC_LOAD: u16 = 227;
const OP_ATOMIC_STORE: u16 = 228;
const OP_ATOMIC_EXCHANGE: u16 = 229;
const OP_ATOMIC_I_ADD: u16 = 234;
const OP_ATOMIC_I_SUB: u16 = 235;
const OP_ATOMIC_S_MIN: u16 = 236;
const OP_ATOMIC_U_MIN: u16 = 237;
const OP_ATOMIC_S_MAX: u16 = 238;
const OP_ATOMIC_U_MAX: u16 = 239;
const OP_ATOMIC_AND: u16 = 240;
const OP_ATOMIC_OR: u16 = 241;
const OP_ATOMIC_XOR: u16 = 242;
const OP_LOOP_MERGE: u16 = 246;
const OP_SELECTION_MERGE: u16 = 247;
const OP_LABEL: u16 = 248;
const OP_BRANCH: u16 = 249;
const OP_BRANCH_CONDITIONAL: u16 = 250;
const OP_SWITCH: u16 = 251;
const OP_KILL: u16 = 252;
const OP_RETURN: u16 = 253;
const OP_RETURN_VALUE: u16 = 254;
const OP_UNREACHABLE: u16 = 255;
const OP_ARRAY_LENGTH: u16 = 268;

// SPIR-V Capabilities
const CAP_SHADER: u32 = 1;
const CAP_FLOAT16: u32 = 9;

// SPIR-V Addressing & Memory Models
const ADDR_MODEL_LOGICAL: u32 = 0;
const MEM_MODEL_GLSL450: u32 = 1;

// SPIR-V Execution Models
const EXEC_MODEL_VERTEX: u32 = 0;
const EXEC_MODEL_FRAGMENT: u32 = 4;
const EXEC_MODEL_GL_COMPUTE: u32 = 5;

// SPIR-V Execution Modes
const EXEC_MODE_ORIGIN_UPPER_LEFT: u32 = 7;
const EXEC_MODE_LOCAL_SIZE: u32 = 17;

// SPIR-V Storage Classes
const SC_UNIFORM_CONSTANT: u32 = 0;
const SC_INPUT: u32 = 1;
const SC_UNIFORM: u32 = 2;
const SC_OUTPUT: u32 = 3;
const SC_WORKGROUP: u32 = 4;
const SC_PRIVATE: u32 = 6;
const SC_FUNCTION: u32 = 7;
const SC_STORAGE_BUFFER: u32 = 12;

// SPIR-V Decorations
const DEC_BLOCK: u32 = 2;
const DEC_COL_MAJOR: u32 = 5;
const DEC_ARRAY_STRIDE: u32 = 6;
const DEC_MATRIX_STRIDE: u32 = 7;
const DEC_BUILTIN: u32 = 11;
const DEC_NO_PERSPECTIVE: u32 = 13;
const DEC_FLAT: u32 = 14;
const DEC_NON_WRITABLE: u32 = 24;
const DEC_NON_READABLE: u32 = 25;
const DEC_LOCATION: u32 = 30;
const DEC_BINDING: u32 = 33;
const DEC_DESCRIPTOR_SET: u32 = 34;
const DEC_OFFSET: u32 = 35;

// SPIR-V BuiltIns
const BUILTIN_POSITION: u32 = 0;
const BUILTIN_CLIP_DISTANCE: u32 = 3;
const BUILTIN_FRONT_FACING: u32 = 17;
const BUILTIN_SAMPLE_ID: u32 = 18;
const BUILTIN_SAMPLE_MASK: u32 = 20;
const BUILTIN_FRAG_DEPTH: u32 = 22;
const BUILTIN_NUM_WORKGROUPS: u32 = 24;
const BUILTIN_WORKGROUP_ID: u32 = 26;
const BUILTIN_LOCAL_INVOCATION_ID: u32 = 27;
const BUILTIN_GLOBAL_INVOCATION_ID: u32 = 28;
const BUILTIN_LOCAL_INVOCATION_INDEX: u32 = 29;
const BUILTIN_SUBGROUP_SIZE: u32 = 36;
const BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID: u32 = 41;
const BUILTIN_VERTEX_INDEX: u32 = 42;
const BUILTIN_INSTANCE_INDEX: u32 = 43;

// GLSL.std.450 Extended Instruction Numbers
const GLSL_ROUND: u32 = 1;
const GLSL_TRUNC: u32 = 3;
const GLSL_FABS: u32 = 4;
const GLSL_SABS: u32 = 5;
const GLSL_FSIGN: u32 = 6;
const GLSL_SSIGN: u32 = 7;
const GLSL_FLOOR: u32 = 8;
const GLSL_CEIL: u32 = 9;
const GLSL_FRACT: u32 = 10;
const GLSL_RADIANS: u32 = 11;
const GLSL_DEGREES: u32 = 12;
const GLSL_SIN: u32 = 13;
const GLSL_COS: u32 = 14;
const GLSL_TAN: u32 = 15;
const GLSL_ASIN: u32 = 16;
const GLSL_ACOS: u32 = 17;
const GLSL_ATAN: u32 = 18;
const GLSL_SINH: u32 = 19;
const GLSL_COSH: u32 = 20;
const GLSL_TANH: u32 = 21;
const GLSL_ATAN2: u32 = 25;
const GLSL_POW: u32 = 26;
const GLSL_EXP: u32 = 27;
const GLSL_LOG: u32 = 28;
const GLSL_EXP2: u32 = 29;
const GLSL_LOG2: u32 = 30;
const GLSL_SQRT: u32 = 31;
const GLSL_INVERSE_SQRT: u32 = 32;
const GLSL_DETERMINANT: u32 = 33;
const GLSL_FMIN: u32 = 37;
const GLSL_UMIN: u32 = 38;
const GLSL_SMIN: u32 = 39;
const GLSL_FMAX: u32 = 40;
const GLSL_UMAX: u32 = 41;
const GLSL_SMAX: u32 = 42;
const GLSL_FCLAMP: u32 = 43;
const GLSL_UCLAMP: u32 = 44;
const GLSL_SCLAMP: u32 = 45;
const GLSL_FMIX: u32 = 46;
const GLSL_STEP: u32 = 48;
const GLSL_SMOOTHSTEP: u32 = 49;
const GLSL_FMA: u32 = 50;
const GLSL_PACK_SNORM_4X8: u32 = 54;
const GLSL_PACK_UNORM_4X8: u32 = 55;
const GLSL_PACK_HALF_2X16: u32 = 58;
const GLSL_UNPACK_SNORM_4X8: u32 = 63;
const GLSL_UNPACK_UNORM_4X8: u32 = 64;
const GLSL_UNPACK_HALF_2X16: u32 = 62;
const GLSL_LENGTH: u32 = 66;
const GLSL_DISTANCE: u32 = 67;
const GLSL_CROSS: u32 = 68;
const GLSL_NORMALIZE: u32 = 69;
const GLSL_FACE_FORWARD: u32 = 70;
const GLSL_REFLECT: u32 = 71;
const GLSL_REFRACT: u32 = 72;

/// Entry point summary embedded in a compiled `SpirvBinary`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpirvEntryPointInfo {
    pub name: String,
    pub stage: ShaderStage,
    pub function_id: u32,
    pub workgroup_size: Option<[u32; 3]>,
}

/// Compiled SPIR-V 1.5 binary word stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpirvBinary {
    pub words: Vec<u32>,
    pub bound: u32,
    pub entry_points: Vec<SpirvEntryPointInfo>,
}

impl SpirvBinary {
    /// Serializes the SPIR-V word stream into little-endian `.spv` bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.words.len() * 4);
        for &w in &self.words {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }

    /// Number of 32-bit words in the binary.
    pub fn word_count(&self) -> usize {
        self.words.len()
    }
}

/// Deduplication key for SPIR-V types.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SpirvTypeKey {
    Void,
    Bool,
    Int(u32, bool), // width, signed
    Float(u32),
    Vector(u32, u8), // elem_type_id, count
    Matrix(u32, u8), // col_vec_type_id, cols
    Array(u32, u32, u32), // elem_type_id, count, stride
    RuntimeArray(u32, u32), // elem_type_id, stride
    Struct(String),
    BlockWrapper(String), // Synthetic Block-decorated wrapper for non-struct buffer globals
    Pointer(u32, u32), // storage_class, pointee_type_id
    Function(u32, Vec<u32>), // ret_type_id, param_type_ids
    Sampler,
    Image {
        sampled_ty: u32,
        dim: u32,
        depth: u32,
        arrayed: u32,
        ms: u32,
        sampled: u32,
        format: u32,
    },
    SampledImage(u32),
}

/// Deduplication key for SPIR-V constants.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SpirvConstKey {
    Bool(bool),
    I32(i32),
    U32(u32),
    F32(u32), // f32::to_bits()
    F16(u16),
    Null(u32), // type_id
    Composite(u32, Vec<u32>),
}

/// Loop target labels for `break` and `continue` code generation.
#[derive(Clone, Copy)]
struct LoopTargets {
    continue_label: u32,
    merge_label: u32,
}

/// Value produced by lowering a WGSL expression.
#[derive(Clone)]
struct LoweredVal {
    id: u32,
    ty: WgslType,
}

/// Local or global variable binding during SPIR-V function emission.
#[derive(Clone)]
struct VarBinding {
    ptr_id: u32,
    ty: WgslType,
    storage_class: u32,
    is_block_wrapped: bool,
    is_pointer_var: bool,
}

/// WGSL to SPIR-V 1.5 binary emitter.
pub struct WgslSpirvEmitter<'a> {
    validated: &'a ValidatedModule,
    next_id: u32,
    glsl_ext_id: u32,
    capabilities: BTreeSet<u32>,
    entry_points_words: Vec<u32>,
    exec_modes_words: Vec<u32>,
    debug_words: Vec<u32>,
    annotation_words: Vec<u32>,
    types_consts_globals_words: Vec<u32>,
    functions_words: Vec<u32>,

    type_cache: HashMap<SpirvTypeKey, u32>,
    const_cache: HashMap<SpirvConstKey, u32>,
    global_vars: HashMap<String, VarBinding>,
    fn_ids: HashMap<String, u32>,
    entry_point_infos: Vec<SpirvEntryPointInfo>,

    // Per-function emission state
    cur_fn_header: Vec<u32>,
    cur_fn_vars: Vec<u32>,
    cur_fn_body: Vec<u32>,
    cur_block_terminated: bool,
    loop_stack: Vec<LoopTargets>,
    errors: Vec<WgslError>,
}

impl<'a> WgslSpirvEmitter<'a> {
    pub fn new(validated: &'a ValidatedModule) -> Self {
        Self {
            validated,
            next_id: 1,
            glsl_ext_id: 0,
            capabilities: BTreeSet::new(),
            entry_points_words: Vec::new(),
            exec_modes_words: Vec::new(),
            debug_words: Vec::new(),
            annotation_words: Vec::new(),
            types_consts_globals_words: Vec::new(),
            functions_words: Vec::new(),
            type_cache: HashMap::new(),
            const_cache: HashMap::new(),
            global_vars: HashMap::new(),
            fn_ids: HashMap::new(),
            entry_point_infos: Vec::new(),
            cur_fn_header: Vec::new(),
            cur_fn_vars: Vec::new(),
            cur_fn_body: Vec::new(),
            cur_block_terminated: false,
            loop_stack: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Emits a complete, structurally valid SPIR-V 1.5 binary for the validated WGSL module.
    pub fn emit(mut self) -> Result<SpirvBinary, Vec<WgslError>> {
        self.capabilities.insert(CAP_SHADER);
        self.glsl_ext_id = self.alloc_id();

        // Emit module-scope global variables
        let global_decls: Vec<&GlobalVarDecl> = self
            .validated
            .ast
            .decls
            .iter()
            .filter_map(|d| match d {
                WgslDecl::GlobalVar(g) => Some(g),
                _ => None,
            })
            .collect();
        for g in global_decls {
            self.emit_global_var(g);
        }

        // Pre-allocate function IDs for helper functions and entry points
        let fn_decls: Vec<&FunctionDecl> = self
            .validated
            .ast
            .decls
            .iter()
            .filter_map(|d| match d {
                WgslDecl::Function(f) => Some(f),
                _ => None,
            })
            .collect();
        for f in &fn_decls {
            let id = self.alloc_id();
            self.fn_ids.insert(f.name.clone(), id);
            self.emit_name(id, &f.name);
        }

        // Emit helper functions first, then entry points
        for f in &fn_decls {
            let is_ep = self
                .validated
                .functions
                .get(&f.name)
                .is_some_and(|fi| fi.entry_point.is_some());
            if !is_ep {
                self.emit_helper_function(f);
            }
        }
        for f in &fn_decls {
            if let Some(ep) = self
                .validated
                .functions
                .get(&f.name)
                .and_then(|fi| fi.entry_point.clone())
            {
                self.emit_entry_point_function(f, &ep);
            }
        }

        if !self.errors.is_empty() {
            return Err(self.errors);
        }

        // Assemble final SPIR-V binary in strict Section 2.4 order
        let bound = self.next_id;
        let mut words = Vec::with_capacity(
            5 + self.capabilities.len() * 2
                + self.entry_points_words.len()
                + self.exec_modes_words.len()
                + self.debug_words.len()
                + self.annotation_words.len()
                + self.types_consts_globals_words.len()
                + self.functions_words.len()
                + 16,
        );

        // Header (5 words)
        words.push(SPIRV_MAGIC);
        words.push(SPIRV_VERSION_1_5);
        words.push(NIRVANA_GENERATOR_ID);
        words.push(bound);
        words.push(0); // schema

        // 1. Capabilities
        for cap in &self.capabilities {
            emit_inst(&mut words, OP_CAPABILITY, &[*cap]);
        }

        // 2. ExtInstImport "GLSL.std.450"
        let mut ext_ops = vec![self.glsl_ext_id];
        encode_string(&mut ext_ops, "GLSL.std.450");
        emit_inst(&mut words, OP_EXT_INST_IMPORT, &ext_ops);

        // 3. MemoryModel Logical GLSL450
        emit_inst(
            &mut words,
            OP_MEMORY_MODEL,
            &[ADDR_MODEL_LOGICAL, MEM_MODEL_GLSL450],
        );

        // 4. EntryPoints
        words.extend_from_slice(&self.entry_points_words);

        // 5. ExecutionModes
        words.extend_from_slice(&self.exec_modes_words);

        // 6. Debug
        words.extend_from_slice(&self.debug_words);

        // 7. Annotations
        words.extend_from_slice(&self.annotation_words);

        // 8. Types, Constants & Global Variables
        words.extend_from_slice(&self.types_consts_globals_words);

        // 9. Functions
        words.extend_from_slice(&self.functions_words);

        Ok(SpirvBinary {
            words,
            bound,
            entry_points: self.entry_point_infos,
        })
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn emit_name(&mut self, id: u32, name: &str) {
        let mut ops = vec![id];
        encode_string(&mut ops, name);
        emit_inst(&mut self.debug_words, OP_NAME, &ops);
    }

    fn emit_member_name(&mut self, struct_id: u32, member_idx: u32, name: &str) {
        let mut ops = vec![struct_id, member_idx];
        encode_string(&mut ops, name);
        emit_inst(&mut self.debug_words, OP_MEMBER_NAME, &ops);
    }

    fn emit_decorate(&mut self, target: u32, dec: u32, literals: &[u32]) {
        let mut ops = Vec::with_capacity(2 + literals.len());
        ops.push(target);
        ops.push(dec);
        ops.extend_from_slice(literals);
        emit_inst(&mut self.annotation_words, OP_DECORATE, &ops);
    }

    fn emit_member_decorate(&mut self, struct_id: u32, member: u32, dec: u32, literals: &[u32]) {
        let mut ops = Vec::with_capacity(3 + literals.len());
        ops.push(struct_id);
        ops.push(member);
        ops.push(dec);
        ops.extend_from_slice(literals);
        emit_inst(&mut self.annotation_words, OP_MEMBER_DECORATE, &ops);
    }

    // ---- Deduplicated Type Emission ----

    fn type_void(&mut self) -> u32 {
        if let Some(&id) = self.type_cache.get(&SpirvTypeKey::Void) {
            return id;
        }
        let id = self.alloc_id();
        emit_inst(&mut self.types_consts_globals_words, OP_TYPE_VOID, &[id]);
        self.type_cache.insert(SpirvTypeKey::Void, id);
        id
    }

    fn type_bool(&mut self) -> u32 {
        if let Some(&id) = self.type_cache.get(&SpirvTypeKey::Bool) {
            return id;
        }
        let id = self.alloc_id();
        emit_inst(&mut self.types_consts_globals_words, OP_TYPE_BOOL, &[id]);
        self.type_cache.insert(SpirvTypeKey::Bool, id);
        id
    }

    fn type_int(&mut self, width: u32, signed: bool) -> u32 {
        let key = SpirvTypeKey::Int(width, signed);
        if let Some(&id) = self.type_cache.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_TYPE_INT,
            &[id, width, u32::from(signed)],
        );
        self.type_cache.insert(key, id);
        id
    }

    fn type_float(&mut self, width: u32) -> u32 {
        if width == 16 {
            self.capabilities.insert(CAP_FLOAT16);
        }
        let key = SpirvTypeKey::Float(width);
        if let Some(&id) = self.type_cache.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_TYPE_FLOAT,
            &[id, width],
        );
        self.type_cache.insert(key, id);
        id
    }

    fn type_vector(&mut self, elem_id: u32, count: u8) -> u32 {
        let key = SpirvTypeKey::Vector(elem_id, count);
        if let Some(&id) = self.type_cache.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_TYPE_VECTOR,
            &[id, elem_id, count as u32],
        );
        self.type_cache.insert(key, id);
        id
    }

    fn type_matrix(&mut self, col_vec_id: u32, cols: u8) -> u32 {
        let key = SpirvTypeKey::Matrix(col_vec_id, cols);
        if let Some(&id) = self.type_cache.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_TYPE_MATRIX,
            &[id, col_vec_id, cols as u32],
        );
        self.type_cache.insert(key, id);
        id
    }

    fn type_pointer(&mut self, storage_class: u32, pointee_id: u32) -> u32 {
        let key = SpirvTypeKey::Pointer(storage_class, pointee_id);
        if let Some(&id) = self.type_cache.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_TYPE_POINTER,
            &[id, storage_class, pointee_id],
        );
        self.type_cache.insert(key, id);
        id
    }

    fn type_function(&mut self, ret_id: u32, param_ids: &[u32]) -> u32 {
        let key = SpirvTypeKey::Function(ret_id, param_ids.to_vec());
        if let Some(&id) = self.type_cache.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        let mut ops = Vec::with_capacity(2 + param_ids.len());
        ops.push(id);
        ops.push(ret_id);
        ops.extend_from_slice(param_ids);
        emit_inst(&mut self.types_consts_globals_words, OP_TYPE_FUNCTION, &ops);
        self.type_cache.insert(key, id);
        id
    }

    fn type_sampler(&mut self) -> u32 {
        if let Some(&id) = self.type_cache.get(&SpirvTypeKey::Sampler) {
            return id;
        }
        let id = self.alloc_id();
        emit_inst(&mut self.types_consts_globals_words, OP_TYPE_SAMPLER, &[id]);
        self.type_cache.insert(SpirvTypeKey::Sampler, id);
        id
    }

    fn type_sampled_image(&mut self, image_ty_id: u32) -> u32 {
        let key = SpirvTypeKey::SampledImage(image_ty_id);
        if let Some(&id) = self.type_cache.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_TYPE_SAMPLED_IMAGE,
            &[id, image_ty_id],
        );
        self.type_cache.insert(key, id);
        id
    }

    fn emit_wgsl_type(&mut self, ty: &WgslType) -> u32 {
        match ty {
            WgslType::Void => self.type_void(),
            WgslType::Bool => self.type_bool(),
            WgslType::I32 | WgslType::AbstractInt => self.type_int(32, true),
            WgslType::U32 => self.type_int(32, false),
            WgslType::F32 | WgslType::AbstractFloat => self.type_float(32),
            WgslType::F16 => self.type_float(16),
            WgslType::Atomic(inner) => self.emit_wgsl_type(inner),
            WgslType::Vec(n, elem) => {
                let eid = self.emit_wgsl_type(elem);
                self.type_vector(eid, *n)
            }
            WgslType::Mat(cols, rows, elem) => {
                let eid = self.emit_wgsl_type(elem);
                let vid = self.type_vector(eid, *rows);
                self.type_matrix(vid, *cols)
            }
            WgslType::Array {
                elem,
                count,
                stride,
            } => {
                let eid = self.emit_wgsl_type(elem);
                match count {
                    Some(n) => {
                        let key = SpirvTypeKey::Array(eid, *n, *stride);
                        if let Some(&id) = self.type_cache.get(&key) {
                            return id;
                        }
                        let len_id = self.const_u32(*n);
                        let id = self.alloc_id();
                        emit_inst(
                            &mut self.types_consts_globals_words,
                            OP_TYPE_ARRAY,
                            &[id, eid, len_id],
                        );
                        self.emit_decorate(id, DEC_ARRAY_STRIDE, &[*stride]);
                        self.type_cache.insert(key, id);
                        id
                    }
                    None => {
                        let key = SpirvTypeKey::RuntimeArray(eid, *stride);
                        if let Some(&id) = self.type_cache.get(&key) {
                            return id;
                        }
                        let id = self.alloc_id();
                        emit_inst(
                            &mut self.types_consts_globals_words,
                            OP_TYPE_RUNTIME_ARRAY,
                            &[id, eid],
                        );
                        self.emit_decorate(id, DEC_ARRAY_STRIDE, &[*stride]);
                        self.type_cache.insert(key, id);
                        id
                    }
                }
            }
            WgslType::Struct(name) => {
                let key = SpirvTypeKey::Struct(name.clone());
                if let Some(&id) = self.type_cache.get(&key) {
                    return id;
                }
                let sinfo = match self.validated.structs.get(name) {
                    Some(s) => s.clone(),
                    None => return self.type_void(),
                };
                let mut member_ty_ids = Vec::with_capacity(sinfo.members.len());
                for m in &sinfo.members {
                    member_ty_ids.push(self.emit_wgsl_type(&m.ty));
                }
                let id = self.alloc_id();
                let mut ops = Vec::with_capacity(1 + member_ty_ids.len());
                ops.push(id);
                ops.extend_from_slice(&member_ty_ids);
                emit_inst(&mut self.types_consts_globals_words, OP_TYPE_STRUCT, &ops);
                self.emit_name(id, name);
                for (idx, (m, ml)) in sinfo
                    .members
                    .iter()
                    .zip(sinfo.layout.members.iter())
                    .enumerate()
                {
                    self.emit_member_name(id, idx as u32, &m.name);
                    self.emit_member_decorate(id, idx as u32, DEC_OFFSET, &[ml.offset]);
                    if let WgslType::Mat(_, rows, elem) = &m.ty {
                        let elem_sz = if matches!(elem.as_ref(), WgslType::F16) {
                            2
                        } else {
                            4
                        };
                        let col_align = if *rows == 2 { 2 * elem_sz } else { 4 * elem_sz };
                        let col_stride = round_up(col_align, (*rows as u32) * elem_sz);
                        self.emit_member_decorate(id, idx as u32, DEC_COL_MAJOR, &[]);
                        self.emit_member_decorate(id, idx as u32, DEC_MATRIX_STRIDE, &[col_stride]);
                    }
                }
                self.type_cache.insert(key, id);
                id
            }
            WgslType::Ptr(space, inner, _) => {
                let sc = address_space_to_spirv(*space);
                let inner_id = self.emit_wgsl_type(inner);
                self.type_pointer(sc, inner_id)
            }
            WgslType::Sampler | WgslType::SamplerComparison => self.type_sampler(),
            WgslType::Texture {
                dim,
                kind,
                multisampled,
                arrayed,
            } => {
                let sampled_ty = match kind {
                    TextureKind::SampledFloat | TextureKind::Depth => self.type_float(32),
                    TextureKind::SampledSint => self.type_int(32, true),
                    TextureKind::SampledUint => self.type_int(32, false),
                    TextureKind::Storage(fmt, _) => self.emit_wgsl_type(&fmt.channel_type()),
                };
                let spv_dim = match dim {
                    TextureDim::D1 => 0,
                    TextureDim::D2 => 1,
                    TextureDim::D3 => 2,
                    TextureDim::Cube => 3,
                };
                let depth = u32::from(matches!(kind, TextureKind::Depth));
                let arr = u32::from(*arrayed);
                let ms = u32::from(*multisampled);
                let sampled = if matches!(kind, TextureKind::Storage(_, _)) {
                    2
                } else {
                    1
                };
                let format = match kind {
                    TextureKind::Storage(fmt, _) => texel_format_to_spirv(*fmt),
                    _ => 0,
                };
                let key = SpirvTypeKey::Image {
                    sampled_ty,
                    dim: spv_dim,
                    depth,
                    arrayed: arr,
                    ms,
                    sampled,
                    format,
                };
                if let Some(&id) = self.type_cache.get(&key) {
                    return id;
                }
                let id = self.alloc_id();
                emit_inst(
                    &mut self.types_consts_globals_words,
                    OP_TYPE_IMAGE,
                    &[id, sampled_ty, spv_dim, depth, arr, ms, sampled, format],
                );
                self.type_cache.insert(key, id);
                id
            }
        }
    }

    // ---- Deduplicated Constant Emission ----

    fn const_bool(&mut self, val: bool) -> u32 {
        let key = SpirvConstKey::Bool(val);
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let ty = self.type_bool();
        let id = self.alloc_id();
        let op = if val {
            OP_CONSTANT_TRUE
        } else {
            OP_CONSTANT_FALSE
        };
        emit_inst(&mut self.types_consts_globals_words, op, &[ty, id]);
        self.const_cache.insert(key, id);
        id
    }

    fn const_i32(&mut self, val: i32) -> u32 {
        let key = SpirvConstKey::I32(val);
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let ty = self.type_int(32, true);
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_CONSTANT,
            &[ty, id, val as u32],
        );
        self.const_cache.insert(key, id);
        id
    }

    fn const_u32(&mut self, val: u32) -> u32 {
        let key = SpirvConstKey::U32(val);
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let ty = self.type_int(32, false);
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_CONSTANT,
            &[ty, id, val],
        );
        self.const_cache.insert(key, id);
        id
    }

    fn const_f32(&mut self, val: f32) -> u32 {
        let bits = val.to_bits();
        let key = SpirvConstKey::F32(bits);
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let ty = self.type_float(32);
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_CONSTANT,
            &[ty, id, bits],
        );
        self.const_cache.insert(key, id);
        id
    }

    fn const_f16(&mut self, val: f32) -> u32 {
        let bits = f32_to_f16_bits(val);
        let key = SpirvConstKey::F16(bits);
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let ty = self.type_float(16);
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_CONSTANT,
            &[ty, id, bits as u32],
        );
        self.const_cache.insert(key, id);
        id
    }

    fn const_null(&mut self, ty_id: u32) -> u32 {
        let key = SpirvConstKey::Null(ty_id);
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_CONSTANT_NULL,
            &[ty_id, id],
        );
        self.const_cache.insert(key, id);
        id
    }

    fn const_composite(&mut self, ty_id: u32, elems: Vec<u32>) -> u32 {
        let key = SpirvConstKey::Composite(ty_id, elems.clone());
        if let Some(&id) = self.const_cache.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        let mut ops = Vec::with_capacity(2 + elems.len());
        ops.push(ty_id);
        ops.push(id);
        ops.extend_from_slice(&elems);
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_CONSTANT_COMPOSITE,
            &ops,
        );
        self.const_cache.insert(key, id);
        id
    }

    fn emit_const_value(&mut self, val: &ConstValue, ty: &WgslType) -> u32 {
        match (val, ty) {
            (ConstValue::Bool(b), _) => self.const_bool(*b),
            (ConstValue::Int(n), WgslType::U32) => self.const_u32(*n as u32),
            (ConstValue::Int(n), WgslType::F32 | WgslType::AbstractFloat) => {
                self.const_f32(*n as f32)
            }
            (ConstValue::Int(n), WgslType::F16) => self.const_f16(*n as f32),
            (ConstValue::Int(n), _) => self.const_i32(*n as i32),
            (ConstValue::Float(f), WgslType::F16) => self.const_f16(*f as f32),
            (ConstValue::Float(f), _) => self.const_f32(*f as f32),
            (ConstValue::Vec(elems), WgslType::Vec(n, elem_ty)) => {
                let comp_ids: Vec<u32> = elems
                    .iter()
                    .map(|e| self.emit_const_value(e, elem_ty))
                    .collect();
                let vec_ty_id = self.emit_wgsl_type(&WgslType::Vec(*n, elem_ty.clone()));
                self.const_composite(vec_ty_id, comp_ids)
            }
            (ConstValue::Array(elems), WgslType::Array { elem, .. }) => {
                let comp_ids: Vec<u32> = elems
                    .iter()
                    .map(|e| self.emit_const_value(e, elem))
                    .collect();
                let arr_ty_id = self.emit_wgsl_type(ty);
                self.const_composite(arr_ty_id, comp_ids)
            }
            _ => {
                let tid = self.emit_wgsl_type(ty);
                self.const_null(tid)
            }
        }
    }

    // ---- Global Variable Emission ----

    fn emit_global_var(&mut self, g: &GlobalVarDecl) {
        let info = match self.validated.globals.get(&g.name) {
            Some(i) => i.clone(),
            None => return,
        };
        let sc = address_space_to_spirv(info.address_space);
        let is_buffer = matches!(
            info.address_space,
            AddressSpace::Uniform | AddressSpace::Storage
        );

        let (var_pointee_id, is_block_wrapped) = if is_buffer {
            if let WgslType::Struct(_) = &info.ty {
                let sid = self.emit_wgsl_type(&info.ty);
                self.emit_decorate(sid, DEC_BLOCK, &[]);
                (sid, false)
            } else {
                // Wrap non-struct uniform/storage global in a synthetic Block struct
                let inner_id = self.emit_wgsl_type(&info.ty);
                let wrap_key = SpirvTypeKey::BlockWrapper(g.name.clone());
                let wrap_id = self.alloc_id();
                emit_inst(
                    &mut self.types_consts_globals_words,
                    OP_TYPE_STRUCT,
                    &[wrap_id, inner_id],
                );
                self.emit_decorate(wrap_id, DEC_BLOCK, &[]);
                self.emit_member_decorate(wrap_id, 0, DEC_OFFSET, &[0]);
                self.type_cache.insert(wrap_key, wrap_id);
                (wrap_id, true)
            }
        } else {
            (self.emit_wgsl_type(&info.ty), false)
        };

        let ptr_ty_id = self.type_pointer(sc, var_pointee_id);
        let var_id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_VARIABLE,
            &[ptr_ty_id, var_id, sc],
        );
        self.emit_name(var_id, &g.name);

        if let Some(grp) = info.group {
            self.emit_decorate(var_id, DEC_DESCRIPTOR_SET, &[grp]);
        }
        if let Some(bnd) = info.binding {
            self.emit_decorate(var_id, DEC_BINDING, &[bnd]);
        }
        if info.address_space == AddressSpace::Storage {
            match info.access_mode {
                AccessMode::Read => self.emit_decorate(var_id, DEC_NON_WRITABLE, &[]),
                AccessMode::Write => self.emit_decorate(var_id, DEC_NON_READABLE, &[]),
                AccessMode::ReadWrite => {}
            }
        }

        self.global_vars.insert(
            g.name.clone(),
            VarBinding {
                ptr_id: var_id,
                ty: info.ty,
                storage_class: sc,
                is_block_wrapped,
                is_pointer_var: false,
            },
        );
    }

    // ---- Function & Entry Point Emission ----

    fn emit_helper_function(&mut self, f: &FunctionDecl) {
        let info = match self.validated.functions.get(&f.name) {
            Some(i) => i.clone(),
            None => return,
        };
        let fn_id = self.fn_ids[&f.name];
        let ret_ty_id = self.emit_wgsl_type(&info.return_ty);
        let mut param_ty_ids = Vec::with_capacity(info.params.len());
        for (_, pty) in &info.params {
            param_ty_ids.push(self.emit_wgsl_type(pty));
        }
        let fn_ty_id = self.type_function(ret_ty_id, &param_ty_ids);

        self.cur_fn_header.clear();
        self.cur_fn_vars.clear();
        self.cur_fn_body.clear();
        self.cur_block_terminated = false;
        self.loop_stack.clear();

        emit_inst(
            &mut self.cur_fn_header,
            OP_FUNCTION,
            &[ret_ty_id, fn_id, 0, fn_ty_id],
        );

        let mut scopes: Vec<HashMap<String, VarBinding>> = vec![HashMap::new()];
        let mut param_vals = Vec::with_capacity(info.params.len());
        for ((pname, pty), &pty_id) in info.params.iter().zip(param_ty_ids.iter()) {
            let pid = self.alloc_id();
            emit_inst(&mut self.cur_fn_header, OP_FUNCTION_PARAMETER, &[pty_id, pid]);
            self.emit_name(pid, pname);
            param_vals.push((pname.clone(), pty.clone(), pid));
        }

        let entry_label = self.alloc_id();
        emit_inst(&mut self.cur_fn_header, OP_LABEL, &[entry_label]);

        // Spill value parameters into function-scope variables for uniform access
        for (pname, pty, pid) in param_vals {
            if matches!(pty, WgslType::Ptr(_, _, _)) {
                let sc = match &pty {
                    WgslType::Ptr(s, _, _) => address_space_to_spirv(*s),
                    _ => SC_FUNCTION,
                };
                let inner = match &pty {
                    WgslType::Ptr(_, i, _) => (**i).clone(),
                    _ => pty.clone(),
                };
                scopes[0].insert(
                    pname,
                    VarBinding {
                        ptr_id: pid,
                        ty: inner,
                        storage_class: sc,
                        is_block_wrapped: false,
                        is_pointer_var: true,
                    },
                );
            } else {
                let var_ptr = self.alloc_local_var(&pty);
                emit_inst(&mut self.cur_fn_body, OP_STORE, &[var_ptr, pid]);
                scopes[0].insert(
                    pname,
                    VarBinding {
                        ptr_id: var_ptr,
                        ty: pty,
                        storage_class: SC_FUNCTION,
                        is_block_wrapped: false,
                        is_pointer_var: false,
                    },
                );
            }
        }

        for stmt in &f.body {
            if self.cur_block_terminated {
                break;
            }
            self.emit_stmt(stmt, &mut scopes, &info.return_ty, None);
        }

        if !self.cur_block_terminated {
            if info.return_ty == WgslType::Void {
                emit_inst(&mut self.cur_fn_body, OP_RETURN, &[]);
            } else {
                let null_id = self.const_null(ret_ty_id);
                emit_inst(&mut self.cur_fn_body, OP_RETURN_VALUE, &[null_id]);
            }
        }

        emit_inst(&mut self.cur_fn_body, OP_FUNCTION_END, &[]);
        self.flush_current_function();
    }

    fn emit_entry_point_function(&mut self, f: &FunctionDecl, ep: &EntryPointInfo) {
        let info = match self.validated.functions.get(&f.name) {
            Some(i) => i.clone(),
            None => return,
        };
        let fn_id = self.fn_ids[&f.name];
        let void_id = self.type_void();
        let fn_ty_id = self.type_function(void_id, &[]);

        let mut interface_ids: Vec<u32> = Vec::new();
        // SPIR-V 1.4+ includes all statically referenced global variables in OpEntryPoint interface
        for gv in self.global_vars.values() {
            interface_ids.push(gv.ptr_id);
        }

        self.cur_fn_header.clear();
        self.cur_fn_vars.clear();
        self.cur_fn_body.clear();
        self.cur_block_terminated = false;
        self.loop_stack.clear();

        emit_inst(
            &mut self.cur_fn_header,
            OP_FUNCTION,
            &[void_id, fn_id, 0, fn_ty_id],
        );
        let entry_label = self.alloc_id();
        emit_inst(&mut self.cur_fn_header, OP_LABEL, &[entry_label]);

        let mut scopes: Vec<HashMap<String, VarBinding>> = vec![HashMap::new()];

        // Unpack entry point input parameters from Input global variables
        for (p, (pname, pty)) in f.params.iter().zip(info.params.iter()) {
            if let WgslType::Struct(sname) = pty {
                if let Some(sinfo) = self.validated.structs.get(sname).cloned() {
                    let mut member_vals = Vec::with_capacity(sinfo.members.len());
                    for m in &sinfo.members {
                        let ivar = self.create_interface_var(
                            SC_INPUT,
                            &m.ty,
                            m.location,
                            m.builtin,
                            m.interpolate,
                            &format!("{}_{}_{}", f.name, pname, m.name),
                        );
                        interface_ids.push(ivar);
                        let mty_id = self.emit_wgsl_type(&m.ty);
                        let loaded = self.alloc_id();
                        emit_inst(&mut self.cur_fn_body, OP_LOAD, &[mty_id, loaded, ivar]);
                        member_vals.push(loaded);
                    }
                    let sty_id = self.emit_wgsl_type(pty);
                    let assembled = self.alloc_id();
                    let mut ops = vec![sty_id, assembled];
                    ops.extend_from_slice(&member_vals);
                    emit_inst(&mut self.cur_fn_body, OP_COMPOSITE_CONSTRUCT, &ops);
                    let local_ptr = self.alloc_local_var(pty);
                    emit_inst(&mut self.cur_fn_body, OP_STORE, &[local_ptr, assembled]);
                    scopes[0].insert(
                        pname.clone(),
                        VarBinding {
                            ptr_id: local_ptr,
                            ty: pty.clone(),
                            storage_class: SC_FUNCTION,
                            is_block_wrapped: false,
                            is_pointer_var: false,
                        },
                    );
                }
            } else {
                let io = extract_attrs_for_spirv(&p.attrs);
                let ivar = self.create_interface_var(
                    SC_INPUT,
                    pty,
                    io.location,
                    io.builtin,
                    io.interpolate,
                    &format!("{}_{}", f.name, pname),
                );
                interface_ids.push(ivar);
                let ty_id = self.emit_wgsl_type(pty);
                let loaded = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_LOAD, &[ty_id, loaded, ivar]);
                let local_ptr = self.alloc_local_var(pty);
                emit_inst(&mut self.cur_fn_body, OP_STORE, &[local_ptr, loaded]);
                scopes[0].insert(
                    pname.clone(),
                    VarBinding {
                        ptr_id: local_ptr,
                        ty: pty.clone(),
                        storage_class: SC_FUNCTION,
                        is_block_wrapped: false,
                        is_pointer_var: false,
                    },
                );
            }
        }

        // Create Output interface variables for entry point return value
        let mut output_targets: Vec<(u32, WgslType)> = Vec::new();
        if info.return_ty != WgslType::Void {
            if let WgslType::Struct(sname) = &info.return_ty {
                if let Some(sinfo) = self.validated.structs.get(sname).cloned() {
                    for m in &sinfo.members {
                        let ovar = self.create_interface_var(
                            SC_OUTPUT,
                            &m.ty,
                            m.location,
                            m.builtin,
                            m.interpolate,
                            &format!("{}_out_{}", f.name, m.name),
                        );
                        interface_ids.push(ovar);
                        output_targets.push((ovar, m.ty.clone()));
                    }
                }
            } else {
                let io = extract_attrs_for_spirv(&f.return_attrs);
                let ovar = self.create_interface_var(
                    SC_OUTPUT,
                    &info.return_ty,
                    io.location,
                    io.builtin,
                    io.interpolate,
                    &format!("{}_out", f.name),
                );
                interface_ids.push(ovar);
                output_targets.push((ovar, info.return_ty.clone()));
            }
        }

        let ep_outputs = if output_targets.is_empty() {
            None
        } else {
            Some((info.return_ty.clone(), output_targets))
        };

        for stmt in &f.body {
            if self.cur_block_terminated {
                break;
            }
            self.emit_stmt(stmt, &mut scopes, &info.return_ty, ep_outputs.as_ref());
        }

        if !self.cur_block_terminated {
            emit_inst(&mut self.cur_fn_body, OP_RETURN, &[]);
        }
        emit_inst(&mut self.cur_fn_body, OP_FUNCTION_END, &[]);
        self.flush_current_function();

        // Emit OpEntryPoint and OpExecutionMode
        let exec_model = match ep.stage {
            ShaderStage::Vertex => EXEC_MODEL_VERTEX,
            ShaderStage::Fragment => EXEC_MODEL_FRAGMENT,
            ShaderStage::Compute => EXEC_MODEL_GL_COMPUTE,
        };
        let mut ep_ops = vec![exec_model, fn_id];
        encode_string(&mut ep_ops, &ep.name);
        ep_ops.extend_from_slice(&interface_ids);
        emit_inst(&mut self.entry_points_words, OP_ENTRY_POINT, &ep_ops);

        match ep.stage {
            ShaderStage::Fragment => {
                emit_inst(
                    &mut self.exec_modes_words,
                    OP_EXECUTION_MODE,
                    &[fn_id, EXEC_MODE_ORIGIN_UPPER_LEFT],
                );
            }
            ShaderStage::Compute => {
                let [x, y, z] = ep.workgroup_size.unwrap_or([1, 1, 1]);
                emit_inst(
                    &mut self.exec_modes_words,
                    OP_EXECUTION_MODE,
                    &[fn_id, EXEC_MODE_LOCAL_SIZE, x, y, z],
                );
            }
            ShaderStage::Vertex => {}
        }

        self.entry_point_infos.push(SpirvEntryPointInfo {
            name: ep.name.clone(),
            stage: ep.stage,
            function_id: fn_id,
            workgroup_size: ep.workgroup_size,
        });
    }

    fn create_interface_var(
        &mut self,
        storage_class: u32,
        ty: &WgslType,
        location: Option<u32>,
        builtin: Option<BuiltinValue>,
        interpolate: Option<(InterpolationType, Option<InterpolationSampling>)>,
        debug_name: &str,
    ) -> u32 {
        let ty_id = self.emit_wgsl_type(ty);
        let ptr_ty = self.type_pointer(storage_class, ty_id);
        let var_id = self.alloc_id();
        emit_inst(
            &mut self.types_consts_globals_words,
            OP_VARIABLE,
            &[ptr_ty, var_id, storage_class],
        );
        self.emit_name(var_id, debug_name);
        if let Some(loc) = location {
            self.emit_decorate(var_id, DEC_LOCATION, &[loc]);
        }
        if let Some(bi) = builtin {
            self.emit_decorate(var_id, DEC_BUILTIN, &[builtin_to_spirv(bi)]);
        }
        if let Some((ik, _)) = interpolate {
            match ik {
                InterpolationType::Flat => self.emit_decorate(var_id, DEC_FLAT, &[]),
                InterpolationType::Linear => self.emit_decorate(var_id, DEC_NO_PERSPECTIVE, &[]),
                InterpolationType::Perspective => {}
            }
        }
        var_id
    }

    fn alloc_local_var(&mut self, ty: &WgslType) -> u32 {
        let concrete = ty.concretize();
        let ty_id = self.emit_wgsl_type(&concrete);
        let ptr_ty_id = self.type_pointer(SC_FUNCTION, ty_id);
        let var_id = self.alloc_id();
        emit_inst(
            &mut self.cur_fn_vars,
            OP_VARIABLE,
            &[ptr_ty_id, var_id, SC_FUNCTION],
        );
        var_id
    }

    fn flush_current_function(&mut self) {
        self.functions_words.extend_from_slice(&self.cur_fn_header);
        self.functions_words.extend_from_slice(&self.cur_fn_vars);
        self.functions_words.extend_from_slice(&self.cur_fn_body);
        self.cur_fn_header.clear();
        self.cur_fn_vars.clear();
        self.cur_fn_body.clear();
    }
}

impl<'a> WgslSpirvEmitter<'a> {
    fn emit_stmt(
        &mut self,
        stmt: &WgslStmt,
        scopes: &mut Vec<HashMap<String, VarBinding>>,
        return_ty: &WgslType,
        ep_outputs: Option<&(WgslType, Vec<(u32, WgslType)>)>,
    ) {
        if self.cur_block_terminated {
            return;
        }
        match stmt {
            WgslStmt::Empty(_) | WgslStmt::ConstAssert(_) => {}
            WgslStmt::Block(stmts, _) => {
                scopes.push(HashMap::new());
                for s in stmts {
                    if self.cur_block_terminated {
                        break;
                    }
                    self.emit_stmt(s, scopes, return_ty, ep_outputs);
                }
                scopes.pop();
            }
            WgslStmt::Var {
                name, ty, init, ..
            } => {
                let init_val = init.as_ref().map(|e| self.emit_expr(e, scopes));
                let var_ty = if let Some(te) = ty {
                    self.resolve_ast_type(te)
                } else if let Some(iv) = &init_val {
                    iv.ty.concretize()
                } else {
                    WgslType::F32
                };
                let var_ptr = self.alloc_local_var(&var_ty);
                self.emit_name(var_ptr, name);
                if let Some(iv) = init_val {
                    let coerced = self.coerce_value(iv, &var_ty);
                    emit_inst(&mut self.cur_fn_body, OP_STORE, &[var_ptr, coerced.id]);
                } else {
                    let tid = self.emit_wgsl_type(&var_ty);
                    let null_id = self.const_null(tid);
                    emit_inst(&mut self.cur_fn_body, OP_STORE, &[var_ptr, null_id]);
                }
                if let Some(scope) = scopes.last_mut() {
                    scope.insert(
                        name.clone(),
                        VarBinding {
                            ptr_id: var_ptr,
                            ty: var_ty,
                            storage_class: SC_FUNCTION,
                            is_block_wrapped: false,
                            is_pointer_var: false,
                        },
                    );
                }
            }
            WgslStmt::Let {
                name, ty, init, ..
            }
            | WgslStmt::Const {
                name, ty, init, ..
            } => {
                let iv = self.emit_expr(init, scopes);
                let var_ty = if let Some(te) = ty {
                    self.resolve_ast_type(te)
                } else {
                    iv.ty.concretize()
                };
                let coerced = self.coerce_value(iv, &var_ty);
                let var_ptr = self.alloc_local_var(&var_ty);
                self.emit_name(var_ptr, name);
                emit_inst(&mut self.cur_fn_body, OP_STORE, &[var_ptr, coerced.id]);
                if let Some(scope) = scopes.last_mut() {
                    scope.insert(
                        name.clone(),
                        VarBinding {
                            ptr_id: var_ptr,
                            ty: var_ty,
                            storage_class: SC_FUNCTION,
                            is_block_wrapped: false,
                            is_pointer_var: false,
                        },
                    );
                }
            }
            WgslStmt::Assign { lhs, rhs, .. } => {
                let rval = self.emit_expr(rhs, scopes);
                self.emit_store_lvalue(lhs, rval, scopes);
            }
            WgslStmt::CompoundAssign { lhs, op, rhs, .. } => {
                let lval = self.emit_expr(lhs, scopes);
                let rval = self.emit_expr(rhs, scopes);
                let combined = self.emit_binary(op.to_binary_op(), lval, rval);
                self.emit_store_lvalue(lhs, combined, scopes);
            }
            WgslStmt::Increment { target, .. } => {
                let cur = self.emit_expr(target, scopes);
                let one = match cur.ty {
                    WgslType::U32 => LoweredVal {
                        id: self.const_u32(1),
                        ty: WgslType::U32,
                    },
                    _ => LoweredVal {
                        id: self.const_i32(1),
                        ty: WgslType::I32,
                    },
                };
                let next = self.emit_binary(BinaryOp::Add, cur, one);
                self.emit_store_lvalue(target, next, scopes);
            }
            WgslStmt::Decrement { target, .. } => {
                let cur = self.emit_expr(target, scopes);
                let one = match cur.ty {
                    WgslType::U32 => LoweredVal {
                        id: self.const_u32(1),
                        ty: WgslType::U32,
                    },
                    _ => LoweredVal {
                        id: self.const_i32(1),
                        ty: WgslType::I32,
                    },
                };
                let next = self.emit_binary(BinaryOp::Sub, cur, one);
                self.emit_store_lvalue(target, next, scopes);
            }
            WgslStmt::PhonyAssign { rhs, .. } | WgslStmt::Call { expr: rhs, .. } => {
                let _ = self.emit_expr(rhs, scopes);
            }
            WgslStmt::If {
                cond,
                then_body,
                else_branch,
                ..
            } => {
                let cval = self.emit_expr(cond, scopes);
                let then_label = self.alloc_id();
                let merge_label = self.alloc_id();
                let else_label = if else_branch.is_some() {
                    self.alloc_id()
                } else {
                    merge_label
                };

                emit_inst(&mut self.cur_fn_body, OP_SELECTION_MERGE, &[merge_label, 0]);
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_BRANCH_CONDITIONAL,
                    &[cval.id, then_label, else_label],
                );

                // Then block
                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[then_label]);
                self.cur_block_terminated = false;
                scopes.push(HashMap::new());
                for s in then_body {
                    if self.cur_block_terminated {
                        break;
                    }
                    self.emit_stmt(s, scopes, return_ty, ep_outputs);
                }
                scopes.pop();
                if !self.cur_block_terminated {
                    emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[merge_label]);
                }

                // Else block (if present)
                if let Some(eb) = else_branch {
                    emit_inst(&mut self.cur_fn_body, OP_LABEL, &[else_label]);
                    self.cur_block_terminated = false;
                    self.emit_stmt(eb, scopes, return_ty, ep_outputs);
                    if !self.cur_block_terminated {
                        emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[merge_label]);
                    }
                }

                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[merge_label]);
                self.cur_block_terminated = false;
            }
            WgslStmt::Switch {
                selector, cases, ..
            } => {
                let sval = self.emit_expr(selector, scopes);
                let merge_label = self.alloc_id();
                let mut default_label = merge_label;
                let mut case_labels = Vec::with_capacity(cases.len());
                let mut switch_pairs: Vec<(u32, u32)> = Vec::new();
                let empty_consts = HashMap::new();
                let eval = ConstEvaluator::new(&empty_consts);

                for c in cases {
                    let lbl = self.alloc_id();
                    case_labels.push(lbl);
                    for sel in &c.selectors {
                        match sel {
                            None => default_label = lbl,
                            Some(e) => {
                                let v = eval
                                    .eval(e)
                                    .ok()
                                    .and_then(|cv| cv.as_i64())
                                    .unwrap_or(0) as u32;
                                switch_pairs.push((v, lbl));
                            }
                        }
                    }
                }

                emit_inst(&mut self.cur_fn_body, OP_SELECTION_MERGE, &[merge_label, 0]);
                let mut ops = vec![sval.id, default_label];
                for (lit, lbl) in switch_pairs {
                    ops.push(lit);
                    ops.push(lbl);
                }
                emit_inst(&mut self.cur_fn_body, OP_SWITCH, &ops);

                self.loop_stack.push(LoopTargets {
                    continue_label: merge_label,
                    merge_label,
                });

                for (c, &lbl) in cases.iter().zip(case_labels.iter()) {
                    emit_inst(&mut self.cur_fn_body, OP_LABEL, &[lbl]);
                    self.cur_block_terminated = false;
                    scopes.push(HashMap::new());
                    for s in &c.body {
                        if self.cur_block_terminated {
                            break;
                        }
                        self.emit_stmt(s, scopes, return_ty, ep_outputs);
                    }
                    scopes.pop();
                    if !self.cur_block_terminated {
                        emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[merge_label]);
                    }
                }

                self.loop_stack.pop();
                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[merge_label]);
                self.cur_block_terminated = false;
            }
            WgslStmt::While { cond, body, .. } => {
                let header_label = self.alloc_id();
                let body_label = self.alloc_id();
                let continue_label = self.alloc_id();
                let merge_label = self.alloc_id();

                emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[header_label]);
                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[header_label]);
                self.cur_block_terminated = false;
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_LOOP_MERGE,
                    &[merge_label, continue_label, 0],
                );
                let cval = self.emit_expr(cond, scopes);
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_BRANCH_CONDITIONAL,
                    &[cval.id, body_label, merge_label],
                );

                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[body_label]);
                self.cur_block_terminated = false;
                self.loop_stack.push(LoopTargets {
                    continue_label,
                    merge_label,
                });
                scopes.push(HashMap::new());
                for s in body {
                    if self.cur_block_terminated {
                        break;
                    }
                    self.emit_stmt(s, scopes, return_ty, ep_outputs);
                }
                scopes.pop();
                self.loop_stack.pop();
                if !self.cur_block_terminated {
                    emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[continue_label]);
                }

                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[continue_label]);
                emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[header_label]);

                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[merge_label]);
                self.cur_block_terminated = false;
            }
            WgslStmt::For {
                init,
                cond,
                update,
                body,
                ..
            } => {
                scopes.push(HashMap::new());
                if let Some(i) = init {
                    self.emit_stmt(i, scopes, return_ty, ep_outputs);
                }

                let header_label = self.alloc_id();
                let body_label = self.alloc_id();
                let continue_label = self.alloc_id();
                let merge_label = self.alloc_id();

                emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[header_label]);
                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[header_label]);
                self.cur_block_terminated = false;
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_LOOP_MERGE,
                    &[merge_label, continue_label, 0],
                );
                if let Some(c) = cond {
                    let cval = self.emit_expr(c, scopes);
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_BRANCH_CONDITIONAL,
                        &[cval.id, body_label, merge_label],
                    );
                } else {
                    emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[body_label]);
                }

                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[body_label]);
                self.cur_block_terminated = false;
                self.loop_stack.push(LoopTargets {
                    continue_label,
                    merge_label,
                });
                for s in body {
                    if self.cur_block_terminated {
                        break;
                    }
                    self.emit_stmt(s, scopes, return_ty, ep_outputs);
                }
                self.loop_stack.pop();
                if !self.cur_block_terminated {
                    emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[continue_label]);
                }

                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[continue_label]);
                self.cur_block_terminated = false;
                if let Some(u) = update {
                    self.emit_stmt(u, scopes, return_ty, ep_outputs);
                }
                if !self.cur_block_terminated {
                    emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[header_label]);
                }

                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[merge_label]);
                self.cur_block_terminated = false;
                scopes.pop();
            }
            WgslStmt::Loop {
                body, continuing, ..
            } => {
                let header_label = self.alloc_id();
                let body_label = self.alloc_id();
                let continue_label = self.alloc_id();
                let merge_label = self.alloc_id();

                emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[header_label]);
                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[header_label]);
                self.cur_block_terminated = false;
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_LOOP_MERGE,
                    &[merge_label, continue_label, 0],
                );
                emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[body_label]);

                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[body_label]);
                self.cur_block_terminated = false;
                self.loop_stack.push(LoopTargets {
                    continue_label,
                    merge_label,
                });
                scopes.push(HashMap::new());
                for s in body {
                    if self.cur_block_terminated {
                        break;
                    }
                    self.emit_stmt(s, scopes, return_ty, ep_outputs);
                }
                if !self.cur_block_terminated {
                    emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[continue_label]);
                }

                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[continue_label]);
                self.cur_block_terminated = false;
                if let Some(cont) = continuing {
                    for s in &cont.body {
                        if self.cur_block_terminated {
                            break;
                        }
                        self.emit_stmt(s, scopes, return_ty, ep_outputs);
                    }
                    if let Some(bi) = &cont.break_if {
                        let cval = self.emit_expr(bi, scopes);
                        emit_inst(
                            &mut self.cur_fn_body,
                            OP_BRANCH_CONDITIONAL,
                            &[cval.id, merge_label, header_label],
                        );
                        self.cur_block_terminated = true;
                    }
                }
                if !self.cur_block_terminated {
                    emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[header_label]);
                }
                scopes.pop();
                self.loop_stack.pop();

                emit_inst(&mut self.cur_fn_body, OP_LABEL, &[merge_label]);
                self.cur_block_terminated = false;
            }
            WgslStmt::Break(_) => {
                if let Some(t) = self.loop_stack.last().copied() {
                    emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[t.merge_label]);
                    self.cur_block_terminated = true;
                }
            }
            WgslStmt::Continue(_) => {
                if let Some(t) = self.loop_stack.last().copied() {
                    emit_inst(&mut self.cur_fn_body, OP_BRANCH, &[t.continue_label]);
                    self.cur_block_terminated = true;
                }
            }
            WgslStmt::Discard(_) => {
                emit_inst(&mut self.cur_fn_body, OP_KILL, &[]);
                self.cur_block_terminated = true;
            }
            WgslStmt::Return { value, .. } => {
                if let Some((ret_ty, targets)) = ep_outputs {
                    if let Some(val_expr) = value {
                        let rval = self.emit_expr(val_expr, scopes);
                        let coerced = self.coerce_value(rval, ret_ty);
                        if matches!(ret_ty, WgslType::Struct(_)) {
                            for (idx, (ovar, mty)) in targets.iter().enumerate() {
                                let mty_id = self.emit_wgsl_type(mty);
                                let extracted = self.alloc_id();
                                emit_inst(
                                    &mut self.cur_fn_body,
                                    OP_COMPOSITE_EXTRACT,
                                    &[mty_id, extracted, coerced.id, idx as u32],
                                );
                                emit_inst(&mut self.cur_fn_body, OP_STORE, &[*ovar, extracted]);
                            }
                        } else if let Some((ovar, _)) = targets.first() {
                            emit_inst(&mut self.cur_fn_body, OP_STORE, &[*ovar, coerced.id]);
                        }
                    }
                    emit_inst(&mut self.cur_fn_body, OP_RETURN, &[]);
                } else if let Some(val_expr) = value {
                    let rval = self.emit_expr(val_expr, scopes);
                    let coerced = self.coerce_value(rval, return_ty);
                    emit_inst(&mut self.cur_fn_body, OP_RETURN_VALUE, &[coerced.id]);
                } else {
                    emit_inst(&mut self.cur_fn_body, OP_RETURN, &[]);
                }
                self.cur_block_terminated = true;
            }
        }
    }

    fn emit_lvalue_ptr(
        &mut self,
        expr: &WgslExpr,
        scopes: &[HashMap<String, VarBinding>],
    ) -> Option<(u32, WgslType, u32)> {
        match &expr.kind {
            WgslExprKind::Paren(inner) => self.emit_lvalue_ptr(inner, scopes),
            WgslExprKind::Ident(name) => {
                let binding = lookup_binding(name, scopes, &self.global_vars)?;
                if binding.is_block_wrapped {
                    let zero = self.const_i32(0);
                    let inner_ty_id = self.emit_wgsl_type(&binding.ty);
                    let ptr_ty = self.type_pointer(binding.storage_class, inner_ty_id);
                    let chain = self.alloc_id();
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_ACCESS_CHAIN,
                        &[ptr_ty, chain, binding.ptr_id, zero],
                    );
                    Some((chain, binding.ty, binding.storage_class))
                } else {
                    Some((binding.ptr_id, binding.ty, binding.storage_class))
                }
            }
            WgslExprKind::Member { base, member } => {
                let (base_ptr, base_ty, sc) = self.emit_lvalue_ptr(base, scopes)?;
                match base_ty {
                    WgslType::Struct(sname) => {
                        let sinfo = self.validated.structs.get(&sname)?.clone();
                        let (idx, m) = sinfo
                            .members
                            .iter()
                            .enumerate()
                            .find(|(_, m)| m.name == *member)?;
                        let idx_id = self.const_i32(idx as i32);
                        let mty_id = self.emit_wgsl_type(&m.ty);
                        let ptr_ty = self.type_pointer(sc, mty_id);
                        let chain = self.alloc_id();
                        emit_inst(
                            &mut self.cur_fn_body,
                            OP_ACCESS_CHAIN,
                            &[ptr_ty, chain, base_ptr, idx_id],
                        );
                        Some((chain, m.ty.clone(), sc))
                    }
                    WgslType::Vec(n, elem) => {
                        let indices = parse_swizzle_indices(member, n)?;
                        if indices.len() == 1 {
                            let idx_id = self.const_u32(indices[0]);
                            let ety_id = self.emit_wgsl_type(&elem);
                            let ptr_ty = self.type_pointer(sc, ety_id);
                            let chain = self.alloc_id();
                            emit_inst(
                                &mut self.cur_fn_body,
                                OP_ACCESS_CHAIN,
                                &[ptr_ty, chain, base_ptr, idx_id],
                            );
                            Some((chain, *elem, sc))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            WgslExprKind::Index { base, index } => {
                let (base_ptr, base_ty, sc) = self.emit_lvalue_ptr(base, scopes)?;
                let ival = self.emit_expr(index, scopes);
                let elem_ty = match base_ty {
                    WgslType::Array { elem, .. } | WgslType::Vec(_, elem) => *elem,
                    WgslType::Mat(_, rows, elem) => WgslType::Vec(rows, elem),
                    _ => return None,
                };
                let ety_id = self.emit_wgsl_type(&elem_ty);
                let ptr_ty = self.type_pointer(sc, ety_id);
                let chain = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_ACCESS_CHAIN,
                    &[ptr_ty, chain, base_ptr, ival.id],
                );
                Some((chain, elem_ty, sc))
            }
            WgslExprKind::Unary {
                op: UnaryOp::Deref,
                expr: inner,
            } => {
                if let WgslExprKind::Ident(name) = &inner.kind
                    && let Some(b) = lookup_binding(name, scopes, &self.global_vars)
                    && b.is_pointer_var
                {
                    return Some((b.ptr_id, b.ty, b.storage_class));
                }
                self.emit_lvalue_ptr(inner, scopes)
            }
            _ => None,
        }
    }

    fn emit_store_lvalue(
        &mut self,
        lhs: &WgslExpr,
        rval: LoweredVal,
        scopes: &[HashMap<String, VarBinding>],
    ) {
        // Multi-component vector write swizzle: e.g. `v.xz = vec2(1.0, 2.0);`
        if let WgslExprKind::Member { base, member } = &lhs.kind
            && let Some((vec_ptr, WgslType::Vec(n, elem), _)) = self.emit_lvalue_ptr(base, scopes)
            && let Some(indices) = parse_swizzle_indices(member, n)
            && indices.len() > 1
        {
            let vec_ty = WgslType::Vec(n, elem.clone());
            let vec_ty_id = self.emit_wgsl_type(&vec_ty);
            let mut cur_vec = self.alloc_id();
            emit_inst(&mut self.cur_fn_body, OP_LOAD, &[vec_ty_id, cur_vec, vec_ptr]);
            let rhs_coerced = self.coerce_value(
                rval,
                &WgslType::Vec(indices.len() as u8, elem.clone()),
            );
            let elem_ty_id = self.emit_wgsl_type(&elem);
            for (src_i, &dst_i) in indices.iter().enumerate() {
                let comp = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_COMPOSITE_EXTRACT,
                    &[elem_ty_id, comp, rhs_coerced.id, src_i as u32],
                );
                let next_vec = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_COMPOSITE_INSERT,
                    &[vec_ty_id, next_vec, comp, cur_vec, dst_i],
                );
                cur_vec = next_vec;
            }
            emit_inst(&mut self.cur_fn_body, OP_STORE, &[vec_ptr, cur_vec]);
            return;
        }

        if let Some((ptr, target_ty, _)) = self.emit_lvalue_ptr(lhs, scopes) {
            let coerced = self.coerce_value(rval, &target_ty);
            emit_inst(&mut self.cur_fn_body, OP_STORE, &[ptr, coerced.id]);
        }
    }

    fn emit_expr(
        &mut self,
        expr: &WgslExpr,
        scopes: &[HashMap<String, VarBinding>],
    ) -> LoweredVal {
        match &expr.kind {
            WgslExprKind::BoolLit(b) => LoweredVal {
                id: self.const_bool(*b),
                ty: WgslType::Bool,
            },
            WgslExprKind::IntLit(v, suffix) => match suffix {
                IntSuffix::U32 => LoweredVal {
                    id: self.const_u32(*v as u32),
                    ty: WgslType::U32,
                },
                IntSuffix::I32 => LoweredVal {
                    id: self.const_i32(*v as i32),
                    ty: WgslType::I32,
                },
                IntSuffix::Abstract => LoweredVal {
                    id: self.const_i32(*v as i32),
                    ty: WgslType::AbstractInt,
                },
            },
            WgslExprKind::FloatLit(v, suffix) => match suffix {
                FloatSuffix::F16 => LoweredVal {
                    id: self.const_f16(*v as f32),
                    ty: WgslType::F16,
                },
                FloatSuffix::F32 => LoweredVal {
                    id: self.const_f32(*v as f32),
                    ty: WgslType::F32,
                },
                FloatSuffix::Abstract => LoweredVal {
                    id: self.const_f32(*v as f32),
                    ty: WgslType::AbstractFloat,
                },
            },
            WgslExprKind::Paren(inner) => self.emit_expr(inner, scopes),
            WgslExprKind::Ident(name) => {
                if let Some((ty, cval)) = self.validated.consts.get(name).cloned() {
                    let concrete = ty.concretize();
                    let id = self.emit_const_value(&cval, &concrete);
                    return LoweredVal { id, ty: concrete };
                }
                if let Some(o) = self.validated.overrides.get(name).cloned() {
                    let id = if let Some(dv) = &o.default_value {
                        self.emit_const_value(dv, &o.ty)
                    } else {
                        let tid = self.emit_wgsl_type(&o.ty);
                        self.const_null(tid)
                    };
                    return LoweredVal { id, ty: o.ty };
                }
                if let Some((ptr, ty, _)) = self.emit_lvalue_ptr(expr, scopes) {
                    let tid = self.emit_wgsl_type(&ty);
                    let res = self.alloc_id();
                    emit_inst(&mut self.cur_fn_body, OP_LOAD, &[tid, res, ptr]);
                    return LoweredVal { id: res, ty };
                }
                LoweredVal {
                    id: self.const_f32(0.0),
                    ty: WgslType::F32,
                }
            }
            WgslExprKind::Unary { op, expr: inner } => match op {
                UnaryOp::AddrOf => {
                    if let Some((ptr, ty, sc)) = self.emit_lvalue_ptr(inner, scopes) {
                        let sp = spirv_to_address_space(sc);
                        return LoweredVal {
                            id: ptr,
                            ty: WgslType::Ptr(sp, Box::new(ty), sp.default_access_mode()),
                        };
                    }
                    self.emit_expr(inner, scopes)
                }
                UnaryOp::Deref => {
                    if let Some((ptr, ty, _)) = self.emit_lvalue_ptr(expr, scopes) {
                        let tid = self.emit_wgsl_type(&ty);
                        let res = self.alloc_id();
                        emit_inst(&mut self.cur_fn_body, OP_LOAD, &[tid, res, ptr]);
                        return LoweredVal { id: res, ty };
                    }
                    self.emit_expr(inner, scopes)
                }
                UnaryOp::Neg => {
                    let val = self.emit_expr(inner, scopes);
                    let concrete = val.ty.concretize();
                    let tid = self.emit_wgsl_type(&concrete);
                    let res = self.alloc_id();
                    let opcode = if concrete.is_float_or_float_vec() {
                        OP_F_NEGATE
                    } else {
                        OP_S_NEGATE
                    };
                    emit_inst(&mut self.cur_fn_body, opcode, &[tid, res, val.id]);
                    LoweredVal {
                        id: res,
                        ty: concrete,
                    }
                }
                UnaryOp::Not => {
                    let val = self.emit_expr(inner, scopes);
                    let tid = self.emit_wgsl_type(&val.ty);
                    let res = self.alloc_id();
                    emit_inst(&mut self.cur_fn_body, OP_LOGICAL_NOT, &[tid, res, val.id]);
                    LoweredVal {
                        id: res,
                        ty: val.ty,
                    }
                }
                UnaryOp::BitNot => {
                    let val = self.emit_expr(inner, scopes);
                    let concrete = val.ty.concretize();
                    let tid = self.emit_wgsl_type(&concrete);
                    let res = self.alloc_id();
                    emit_inst(&mut self.cur_fn_body, OP_NOT, &[tid, res, val.id]);
                    LoweredVal {
                        id: res,
                        ty: concrete,
                    }
                }
            },
            WgslExprKind::Binary { op, lhs, rhs } => {
                let lval = self.emit_expr(lhs, scopes);
                let rval = self.emit_expr(rhs, scopes);
                self.emit_binary(*op, lval, rval)
            }
            WgslExprKind::Member { base, member } => {
                let bval = self.emit_expr(base, scopes);
                match &bval.ty {
                    WgslType::Vec(n, elem) => {
                        if let Some(indices) = parse_swizzle_indices(member, *n) {
                            let elem_ty = (**elem).clone();
                            if indices.len() == 1 {
                                let tid = self.emit_wgsl_type(&elem_ty);
                                let res = self.alloc_id();
                                emit_inst(
                                    &mut self.cur_fn_body,
                                    OP_COMPOSITE_EXTRACT,
                                    &[tid, res, bval.id, indices[0]],
                                );
                                return LoweredVal { id: res, ty: elem_ty };
                            }
                            let out_ty = WgslType::Vec(indices.len() as u8, Box::new(elem_ty));
                            let tid = self.emit_wgsl_type(&out_ty);
                            let res = self.alloc_id();
                            let mut ops = vec![tid, res, bval.id, bval.id];
                            ops.extend_from_slice(&indices);
                            emit_inst(&mut self.cur_fn_body, OP_VECTOR_SHUFFLE, &ops);
                            return LoweredVal {
                                id: res,
                                ty: out_ty,
                            };
                        }
                        bval
                    }
                    WgslType::Struct(sname) => {
                        if let Some(sinfo) = self.validated.structs.get(sname).cloned()
                            && let Some((idx, m)) =
                                sinfo.members.iter().enumerate().find(|(_, m)| m.name == *member)
                        {
                            let mty_id = self.emit_wgsl_type(&m.ty);
                            let res = self.alloc_id();
                            emit_inst(
                                &mut self.cur_fn_body,
                                OP_COMPOSITE_EXTRACT,
                                &[mty_id, res, bval.id, idx as u32],
                            );
                            return LoweredVal {
                                id: res,
                                ty: m.ty.clone(),
                            };
                        }
                        bval
                    }
                    _ => bval,
                }
            }
            WgslExprKind::Index { base, index } => {
                if let Some((ptr, ty, _)) = self.emit_lvalue_ptr(expr, scopes) {
                    let tid = self.emit_wgsl_type(&ty);
                    let res = self.alloc_id();
                    emit_inst(&mut self.cur_fn_body, OP_LOAD, &[tid, res, ptr]);
                    return LoweredVal { id: res, ty };
                }
                // R-value indexing: spill to temp var and access chain
                let bval = self.emit_expr(base, scopes);
                let ival = self.emit_expr(index, scopes);
                let elem_ty = match &bval.ty {
                    WgslType::Array { elem, .. } | WgslType::Vec(_, elem) => (**elem).clone(),
                    WgslType::Mat(_, rows, elem) => WgslType::Vec(*rows, elem.clone()),
                    _ => WgslType::F32,
                };
                let tmp_ptr = self.alloc_local_var(&bval.ty);
                emit_inst(&mut self.cur_fn_body, OP_STORE, &[tmp_ptr, bval.id]);
                let ety_id = self.emit_wgsl_type(&elem_ty);
                let ptr_ty = self.type_pointer(SC_FUNCTION, ety_id);
                let chain = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_ACCESS_CHAIN,
                    &[ptr_ty, chain, tmp_ptr, ival.id],
                );
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_LOAD, &[ety_id, res, chain]);
                LoweredVal {
                    id: res,
                    ty: elem_ty,
                }
            }
            WgslExprKind::Bitcast {
                target_ty,
                expr: inner,
            } => {
                let val = self.emit_expr(inner, scopes);
                let dst_ty = self.resolve_ast_type(target_ty);
                let dst_tid = self.emit_wgsl_type(&dst_ty);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_BITCAST, &[dst_tid, res, val.id]);
                LoweredVal {
                    id: res,
                    ty: dst_ty,
                }
            }
            WgslExprKind::Call {
                callee,
                template_args,
                args,
            } => self.emit_call(callee, template_args, args, scopes),
        }
    }

    fn coerce_value(&mut self, val: LoweredVal, target: &WgslType) -> LoweredVal {
        let target_c = target.concretize();
        let val_c = val.ty.concretize();
        if val_c == target_c {
            return LoweredVal {
                id: val.id,
                ty: target_c,
            };
        }
        // Abstract int -> f32 / u32 / f16 conversion
        match (&val.ty, &target_c) {
            (WgslType::AbstractInt | WgslType::I32, WgslType::F32 | WgslType::F16) => {
                let tid = self.emit_wgsl_type(&target_c);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_CONVERT_S_TO_F, &[tid, res, val.id]);
                LoweredVal {
                    id: res,
                    ty: target_c,
                }
            }
            (WgslType::U32, WgslType::F32 | WgslType::F16) => {
                let tid = self.emit_wgsl_type(&target_c);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_CONVERT_U_TO_F, &[tid, res, val.id]);
                LoweredVal {
                    id: res,
                    ty: target_c,
                }
            }
            (WgslType::F32 | WgslType::F16 | WgslType::AbstractFloat, WgslType::I32) => {
                let tid = self.emit_wgsl_type(&target_c);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_CONVERT_F_TO_S, &[tid, res, val.id]);
                LoweredVal {
                    id: res,
                    ty: target_c,
                }
            }
            (WgslType::F32 | WgslType::F16 | WgslType::AbstractFloat, WgslType::U32) => {
                let tid = self.emit_wgsl_type(&target_c);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_CONVERT_F_TO_U, &[tid, res, val.id]);
                LoweredVal {
                    id: res,
                    ty: target_c,
                }
            }
            (WgslType::AbstractInt | WgslType::I32, WgslType::U32)
            | (WgslType::U32, WgslType::I32) => {
                let tid = self.emit_wgsl_type(&target_c);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_BITCAST, &[tid, res, val.id]);
                LoweredVal {
                    id: res,
                    ty: target_c,
                }
            }
            _ => LoweredVal {
                id: val.id,
                ty: target_c,
            },
        }
    }

    fn splat_scalar_to_vec(&mut self, scalar: LoweredVal, n: u8, elem_ty: &WgslType) -> LoweredVal {
        let coerced = self.coerce_value(scalar, elem_ty);
        let vec_ty = WgslType::Vec(n, Box::new(elem_ty.concretize()));
        let vtid = self.emit_wgsl_type(&vec_ty);
        let res = self.alloc_id();
        let mut ops = vec![vtid, res];
        for _ in 0..n {
            ops.push(coerced.id);
        }
        emit_inst(&mut self.cur_fn_body, OP_COMPOSITE_CONSTRUCT, &ops);
        LoweredVal {
            id: res,
            ty: vec_ty,
        }
    }

    fn emit_binary(&mut self, op: BinaryOp, lhs: LoweredVal, rhs: LoweredVal) -> LoweredVal {
        // Matrix & Vector-Scalar special cases for `*`
        if op == BinaryOp::Mul {
            match (&lhs.ty, &rhs.ty) {
                (WgslType::Mat(_, r, e), WgslType::Vec(_, _)) => {
                    let res_ty = WgslType::Vec(*r, e.clone());
                    let tid = self.emit_wgsl_type(&res_ty);
                    let res = self.alloc_id();
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_MATRIX_TIMES_VECTOR,
                        &[tid, res, lhs.id, rhs.id],
                    );
                    return LoweredVal {
                        id: res,
                        ty: res_ty,
                    };
                }
                (WgslType::Vec(_, _), WgslType::Mat(c, _, e)) => {
                    let res_ty = WgslType::Vec(*c, e.clone());
                    let tid = self.emit_wgsl_type(&res_ty);
                    let res = self.alloc_id();
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_VECTOR_TIMES_MATRIX,
                        &[tid, res, lhs.id, rhs.id],
                    );
                    return LoweredVal {
                        id: res,
                        ty: res_ty,
                    };
                }
                (WgslType::Mat(_, r1, e), WgslType::Mat(c2, _, _)) => {
                    let res_ty = WgslType::Mat(*c2, *r1, e.clone());
                    let tid = self.emit_wgsl_type(&res_ty);
                    let res = self.alloc_id();
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_MATRIX_TIMES_MATRIX,
                        &[tid, res, lhs.id, rhs.id],
                    );
                    return LoweredVal {
                        id: res,
                        ty: res_ty,
                    };
                }
                (WgslType::Mat(_, _, e), s) if s.is_numeric_scalar() => {
                    let sc = self.coerce_value(rhs, e);
                    let tid = self.emit_wgsl_type(&lhs.ty);
                    let res = self.alloc_id();
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_MATRIX_TIMES_SCALAR,
                        &[tid, res, lhs.id, sc.id],
                    );
                    return LoweredVal {
                        id: res,
                        ty: lhs.ty,
                    };
                }
                (s, WgslType::Mat(_, _, e)) if s.is_numeric_scalar() => {
                    let sc = self.coerce_value(lhs, e);
                    let tid = self.emit_wgsl_type(&rhs.ty);
                    let res = self.alloc_id();
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_MATRIX_TIMES_SCALAR,
                        &[tid, res, rhs.id, sc.id],
                    );
                    return LoweredVal {
                        id: res,
                        ty: rhs.ty,
                    };
                }
                (WgslType::Vec(_, e), s) if s.is_numeric_scalar() && e.is_float_scalar() => {
                    let sc = self.coerce_value(rhs, e);
                    let tid = self.emit_wgsl_type(&lhs.ty);
                    let res = self.alloc_id();
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_VECTOR_TIMES_SCALAR,
                        &[tid, res, lhs.id, sc.id],
                    );
                    return LoweredVal {
                        id: res,
                        ty: lhs.ty,
                    };
                }
                (s, WgslType::Vec(_, e)) if s.is_numeric_scalar() && e.is_float_scalar() => {
                    let sc = self.coerce_value(lhs, e);
                    let tid = self.emit_wgsl_type(&rhs.ty);
                    let res = self.alloc_id();
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_VECTOR_TIMES_SCALAR,
                        &[tid, res, rhs.id, sc.id],
                    );
                    return LoweredVal {
                        id: res,
                        ty: rhs.ty,
                    };
                }
                _ => {}
            }
        }

        // Broadcast scalar to vector when mixing vector and scalar
        let (l, r) = match (&lhs.ty, &rhs.ty) {
            (WgslType::Vec(n, e), s) if s.is_numeric_scalar() => {
                let n = *n;
                let e = (**e).clone();
                let rv = self.splat_scalar_to_vec(rhs, n, &e);
                (lhs, rv)
            }
            (s, WgslType::Vec(n, e)) if s.is_numeric_scalar() => {
                let n = *n;
                let e = (**e).clone();
                let lv = self.splat_scalar_to_vec(lhs, n, &e);
                (lv, rhs)
            }
            _ => {
                let common = common_numeric_type(&lhs.ty, &rhs.ty)
                    .unwrap_or_else(|| lhs.ty.clone())
                    .concretize();
                let lv = self.coerce_value(lhs, &common);
                let rv = self.coerce_value(rhs, &common);
                (lv, rv)
            }
        };

        let is_float = l.ty.is_float_or_float_vec();
        let is_unsigned = matches!(l.ty.scalar_type(), Some(WgslType::U32));
        let is_bool = l.ty.is_bool_or_bool_vec();

        let (opcode, out_ty) = match op {
            BinaryOp::Add => (if is_float { OP_F_ADD } else { OP_I_ADD }, l.ty.clone()),
            BinaryOp::Sub => (if is_float { OP_F_SUB } else { OP_I_SUB }, l.ty.clone()),
            BinaryOp::Mul => (if is_float { OP_F_MUL } else { OP_I_MUL }, l.ty.clone()),
            BinaryOp::Div => (
                if is_float {
                    OP_F_DIV
                } else if is_unsigned {
                    OP_U_DIV
                } else {
                    OP_S_DIV
                },
                l.ty.clone(),
            ),
            BinaryOp::Rem => (
                if is_float {
                    OP_F_REM
                } else if is_unsigned {
                    OP_U_MOD
                } else {
                    OP_S_REM
                },
                l.ty.clone(),
            ),
            BinaryOp::BitAnd => (OP_BITWISE_AND, l.ty.clone()),
            BinaryOp::BitOr => (OP_BITWISE_OR, l.ty.clone()),
            BinaryOp::BitXor => (OP_BITWISE_XOR, l.ty.clone()),
            BinaryOp::Shl => (OP_SHIFT_LEFT_LOGICAL, l.ty.clone()),
            BinaryOp::Shr => (
                if is_unsigned {
                    OP_SHIFT_RIGHT_LOGICAL
                } else {
                    OP_SHIFT_RIGHT_ARITHMETIC
                },
                l.ty.clone(),
            ),
            BinaryOp::LogAnd => (OP_LOGICAL_AND, WgslType::Bool),
            BinaryOp::LogOr => (OP_LOGICAL_OR, WgslType::Bool),
            BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                let cmp_ty = match &l.ty {
                    WgslType::Vec(n, _) => WgslType::Vec(*n, Box::new(WgslType::Bool)),
                    _ => WgslType::Bool,
                };
                let oc = match op {
                    BinaryOp::Eq => {
                        if is_float {
                            OP_F_ORD_EQUAL
                        } else if is_bool {
                            OP_LOGICAL_EQUAL
                        } else {
                            OP_I_EQUAL
                        }
                    }
                    BinaryOp::Ne => {
                        if is_float {
                            OP_F_ORD_NOT_EQUAL
                        } else if is_bool {
                            OP_LOGICAL_NOT_EQUAL
                        } else {
                            OP_I_NOT_EQUAL
                        }
                    }
                    BinaryOp::Lt => {
                        if is_float {
                            OP_F_ORD_LESS_THAN
                        } else if is_unsigned {
                            OP_U_LESS_THAN
                        } else {
                            OP_S_LESS_THAN
                        }
                    }
                    BinaryOp::Le => {
                        if is_float {
                            OP_F_ORD_LESS_THAN_EQUAL
                        } else if is_unsigned {
                            OP_U_LESS_THAN_EQUAL
                        } else {
                            OP_S_LESS_THAN_EQUAL
                        }
                    }
                    BinaryOp::Gt => {
                        if is_float {
                            OP_F_ORD_GREATER_THAN
                        } else if is_unsigned {
                            OP_U_GREATER_THAN
                        } else {
                            OP_S_GREATER_THAN
                        }
                    }
                    _ => {
                        if is_float {
                            OP_F_ORD_GREATER_THAN_EQUAL
                        } else if is_unsigned {
                            OP_U_GREATER_THAN_EQUAL
                        } else {
                            OP_S_GREATER_THAN_EQUAL
                        }
                    }
                };
                (oc, cmp_ty)
            }
        };

        let tid = self.emit_wgsl_type(&out_ty);
        let res = self.alloc_id();
        emit_inst(&mut self.cur_fn_body, opcode, &[tid, res, l.id, r.id]);
        LoweredVal {
            id: res,
            ty: out_ty,
        }
    }

    fn emit_call(
        &mut self,
        callee: &str,
        template_args: &[WgslTemplateArg],
        args: &[WgslExpr],
        scopes: &[HashMap<String, VarBinding>],
    ) -> LoweredVal {
        // 1. User-defined function call
        if let Some(&fn_id) = self.fn_ids.get(callee)
            && let Some(finfo) = self.validated.functions.get(callee).cloned()
        {
            let mut arg_ids = Vec::with_capacity(args.len());
            for (arg_expr, (_, pty)) in args.iter().zip(finfo.params.iter()) {
                let v = self.emit_expr(arg_expr, scopes);
                let c = self.coerce_value(v, pty);
                arg_ids.push(c.id);
            }
            let rty_id = self.emit_wgsl_type(&finfo.return_ty);
            let res = self.alloc_id();
            let mut ops = vec![rty_id, res, fn_id];
            ops.extend_from_slice(&arg_ids);
            emit_inst(&mut self.cur_fn_body, OP_FUNCTION_CALL, &ops);
            return LoweredVal {
                id: res,
                ty: finfo.return_ty,
            };
        }

        // 2. Struct constructor
        if let Some(sinfo) = self.validated.structs.get(callee).cloned() {
            let sty = WgslType::Struct(callee.to_owned());
            let sty_id = self.emit_wgsl_type(&sty);
            if args.is_empty() {
                return LoweredVal {
                    id: self.const_null(sty_id),
                    ty: sty,
                };
            }
            let mut comp_ids = Vec::with_capacity(args.len());
            for (a, m) in args.iter().zip(sinfo.members.iter()) {
                let v = self.emit_expr(a, scopes);
                let c = self.coerce_value(v, &m.ty);
                comp_ids.push(c.id);
            }
            let res = self.alloc_id();
            let mut ops = vec![sty_id, res];
            ops.extend_from_slice(&comp_ids);
            emit_inst(&mut self.cur_fn_body, OP_COMPOSITE_CONSTRUCT, &ops);
            return LoweredVal { id: res, ty: sty };
        }

        // 3. Barriers, atomics, textures & arrayLength (special argument lowering)
        match callee {
            "workgroupBarrier" => {
                let scope_wg = self.const_u32(2); // Workgroup
                let sem = self.const_u32(0x108); // AcquireRelease | WorkgroupMemory
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_CONTROL_BARRIER,
                    &[scope_wg, scope_wg, sem],
                );
                return LoweredVal {
                    id: 0,
                    ty: WgslType::Void,
                };
            }
            "storageBarrier" | "textureBarrier" => {
                let scope_wg = self.const_u32(2);
                let sem = self.const_u32(0x48); // AcquireRelease | UniformMemory
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_CONTROL_BARRIER,
                    &[scope_wg, scope_wg, sem],
                );
                return LoweredVal {
                    id: 0,
                    ty: WgslType::Void,
                };
            }
            "workgroupUniformLoad" => {
                let ptr_val = self.emit_expr(&args[0], scopes);
                let scope_wg = self.const_u32(2);
                let sem = self.const_u32(0x108);
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_CONTROL_BARRIER,
                    &[scope_wg, scope_wg, sem],
                );
                let inner_ty = match ptr_val.ty {
                    WgslType::Ptr(_, inner, _) => *inner,
                    other => other,
                };
                let tid = self.emit_wgsl_type(&inner_ty);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_LOAD, &[tid, res, ptr_val.id]);
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_CONTROL_BARRIER,
                    &[scope_wg, scope_wg, sem],
                );
                return LoweredVal {
                    id: res,
                    ty: inner_ty,
                };
            }
            "atomicLoad" | "atomicStore" | "atomicAdd" | "atomicSub" | "atomicMin"
            | "atomicMax" | "atomicAnd" | "atomicOr" | "atomicXor" | "atomicExchange" => {
                return self.emit_atomic_call(callee, args, scopes);
            }
            "textureSample" | "textureSampleLevel" | "textureLoad" | "textureStore"
            | "textureDimensions" => {
                return self.emit_texture_call(callee, args, scopes);
            }
            "arrayLength" => {
                if let Some(arg) = args.first()
                    && let WgslExprKind::Unary {
                        op: UnaryOp::AddrOf,
                        expr: inner,
                    } = &arg.kind
                    && let WgslExprKind::Member { base, member } = &inner.kind
                    && let Some((base_ptr, WgslType::Struct(sname), _)) =
                        self.emit_lvalue_ptr(base, scopes)
                    && let Some(sinfo) = self.validated.structs.get(&sname)
                    && let Some((idx, _)) =
                        sinfo.members.iter().enumerate().find(|(_, m)| m.name == *member)
                {
                    let u32_ty = self.type_int(32, false);
                    let res = self.alloc_id();
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_ARRAY_LENGTH,
                        &[u32_ty, res, base_ptr, idx as u32],
                    );
                    return LoweredVal {
                        id: res,
                        ty: WgslType::U32,
                    };
                }
                return LoweredVal {
                    id: self.const_u32(0),
                    ty: WgslType::U32,
                };
            }
            _ => {}
        }

        // Evaluate arguments for constructors and standard builtins
        let vals: Vec<LoweredVal> = args.iter().map(|a| self.emit_expr(a, scopes)).collect();

        // 4. Scalar/Vector/Matrix/Array constructors
        if let Some(ctor_val) = self.try_emit_constructor(callee, template_args, &vals) {
            return ctor_val;
        }

        // 5. Built-in math/vector/matrix/logic/derivative functions
        self.emit_builtin_math(callee, &vals)
    }

    fn emit_atomic_call(
        &mut self,
        callee: &str,
        args: &[WgslExpr],
        scopes: &[HashMap<String, VarBinding>],
    ) -> LoweredVal {
        let ptr_val = self.emit_expr(&args[0], scopes);
        let scalar_ty = match &ptr_val.ty {
            WgslType::Ptr(_, inner, _) => match inner.as_ref() {
                WgslType::Atomic(s) => (**s).clone(),
                other => other.clone(),
            },
            _ => WgslType::U32,
        };
        let is_unsigned = scalar_ty == WgslType::U32;
        let scope = self.const_u32(1); // Device
        let sem = self.const_u32(0); // Relaxed
        let tid = self.emit_wgsl_type(&scalar_ty);

        if callee == "atomicLoad" {
            let res = self.alloc_id();
            emit_inst(
                &mut self.cur_fn_body,
                OP_ATOMIC_LOAD,
                &[tid, res, ptr_val.id, scope, sem],
            );
            return LoweredVal {
                id: res,
                ty: scalar_ty,
            };
        }
        let val = self.emit_expr(&args[1], scopes);
        let val = self.coerce_value(val, &scalar_ty);
        if callee == "atomicStore" {
            emit_inst(
                &mut self.cur_fn_body,
                OP_ATOMIC_STORE,
                &[ptr_val.id, scope, sem, val.id],
            );
            return LoweredVal {
                id: 0,
                ty: WgslType::Void,
            };
        }
        let op = match callee {
            "atomicAdd" => OP_ATOMIC_I_ADD,
            "atomicSub" => OP_ATOMIC_I_SUB,
            "atomicMin" => {
                if is_unsigned {
                    OP_ATOMIC_U_MIN
                } else {
                    OP_ATOMIC_S_MIN
                }
            }
            "atomicMax" => {
                if is_unsigned {
                    OP_ATOMIC_U_MAX
                } else {
                    OP_ATOMIC_S_MAX
                }
            }
            "atomicAnd" => OP_ATOMIC_AND,
            "atomicOr" => OP_ATOMIC_OR,
            "atomicXor" => OP_ATOMIC_XOR,
            _ => OP_ATOMIC_EXCHANGE,
        };
        let res = self.alloc_id();
        emit_inst(
            &mut self.cur_fn_body,
            op,
            &[tid, res, ptr_val.id, scope, sem, val.id],
        );
        LoweredVal {
            id: res,
            ty: scalar_ty,
        }
    }

    fn emit_texture_call(
        &mut self,
        callee: &str,
        args: &[WgslExpr],
        scopes: &[HashMap<String, VarBinding>],
    ) -> LoweredVal {
        let tex = self.emit_expr(&args[0], scopes);
        let vec4f_ty = WgslType::Vec(4, Box::new(WgslType::F32));
        let vec4f_id = self.emit_wgsl_type(&vec4f_ty);
        match callee {
            "textureSample" => {
                let samp = self.emit_expr(&args[1], scopes);
                let coord = self.emit_expr(&args[2], scopes);
                let img_ty_id = self.emit_wgsl_type(&tex.ty);
                let si_ty_id = self.type_sampled_image(img_ty_id);
                let si_id = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_SAMPLED_IMAGE,
                    &[si_ty_id, si_id, tex.id, samp.id],
                );
                let res = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_IMAGE_SAMPLE_IMPLICIT_LOD,
                    &[vec4f_id, res, si_id, coord.id],
                );
                LoweredVal {
                    id: res,
                    ty: vec4f_ty,
                }
            }
            "textureSampleLevel" => {
                let samp = self.emit_expr(&args[1], scopes);
                let coord = self.emit_expr(&args[2], scopes);
                let lod = self.emit_expr(&args[3], scopes);
                let lod = self.coerce_value(lod, &WgslType::F32);
                let img_ty_id = self.emit_wgsl_type(&tex.ty);
                let si_ty_id = self.type_sampled_image(img_ty_id);
                let si_id = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_SAMPLED_IMAGE,
                    &[si_ty_id, si_id, tex.id, samp.id],
                );
                let res = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_IMAGE_SAMPLE_EXPLICIT_LOD,
                    &[vec4f_id, res, si_id, coord.id, 0x2, lod.id], // ImageOperands::Lod = 0x2
                );
                LoweredVal {
                    id: res,
                    ty: vec4f_ty,
                }
            }
            "textureLoad" => {
                let coord = self.emit_expr(&args[1], scopes);
                let res = self.alloc_id();
                if let Some(lod_expr) = args.get(2) {
                    let lod = self.emit_expr(lod_expr, scopes);
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_IMAGE_FETCH,
                        &[vec4f_id, res, tex.id, coord.id, 0x2, lod.id],
                    );
                } else {
                    emit_inst(
                        &mut self.cur_fn_body,
                        OP_IMAGE_FETCH,
                        &[vec4f_id, res, tex.id, coord.id],
                    );
                }
                LoweredVal {
                    id: res,
                    ty: vec4f_ty,
                }
            }
            "textureStore" => {
                let coord = self.emit_expr(&args[1], scopes);
                let val = self.emit_expr(&args[2], scopes);
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_IMAGE_WRITE,
                    &[tex.id, coord.id, val.id],
                );
                LoweredVal {
                    id: 0,
                    ty: WgslType::Void,
                }
            }
            _ => {
                let lod = self.const_i32(0);
                let out_ty = WgslType::Vec(2, Box::new(WgslType::U32));
                let out_id = self.emit_wgsl_type(&out_ty);
                let res = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_IMAGE_QUERY_SIZE_LOD,
                    &[out_id, res, tex.id, lod],
                );
                LoweredVal {
                    id: res,
                    ty: out_ty,
                }
            }
        }
    }

    fn try_emit_constructor(
        &mut self,
        callee: &str,
        template_args: &[WgslTemplateArg],
        vals: &[LoweredVal],
    ) -> Option<LoweredVal> {
        let target_ty = match callee {
            "bool" => WgslType::Bool,
            "i32" => WgslType::I32,
            "u32" => WgslType::U32,
            "f32" => WgslType::F32,
            "f16" => WgslType::F16,
            "vec2f" => WgslType::Vec(2, Box::new(WgslType::F32)),
            "vec3f" => WgslType::Vec(3, Box::new(WgslType::F32)),
            "vec4f" => WgslType::Vec(4, Box::new(WgslType::F32)),
            "vec2i" => WgslType::Vec(2, Box::new(WgslType::I32)),
            "vec3i" => WgslType::Vec(3, Box::new(WgslType::I32)),
            "vec4i" => WgslType::Vec(4, Box::new(WgslType::I32)),
            "vec2u" => WgslType::Vec(2, Box::new(WgslType::U32)),
            "vec3u" => WgslType::Vec(3, Box::new(WgslType::U32)),
            "vec4u" => WgslType::Vec(4, Box::new(WgslType::U32)),
            "vec2h" => WgslType::Vec(2, Box::new(WgslType::F16)),
            "vec3h" => WgslType::Vec(3, Box::new(WgslType::F16)),
            "vec4h" => WgslType::Vec(4, Box::new(WgslType::F16)),
            "mat2x2f" => WgslType::Mat(2, 2, Box::new(WgslType::F32)),
            "mat3x3f" => WgslType::Mat(3, 3, Box::new(WgslType::F32)),
            "mat4x4f" => WgslType::Mat(4, 4, Box::new(WgslType::F32)),
            "vec2" | "vec3" | "vec4" => {
                let n = match callee {
                    "vec2" => 2,
                    "vec3" => 3,
                    _ => 4,
                };
                let elem = if let Some(WgslTemplateArg::Type(t)) = template_args.first() {
                    self.resolve_ast_type(t)
                } else {
                    vals.first()
                        .and_then(|v| v.ty.scalar_type())
                        .cloned()
                        .unwrap_or(WgslType::F32)
                        .concretize()
                };
                WgslType::Vec(n, Box::new(elem))
            }
            "mat2x2" | "mat2x3" | "mat2x4" | "mat3x2" | "mat3x3" | "mat3x4" | "mat4x2"
            | "mat4x3" | "mat4x4" => {
                let bytes = callee.as_bytes();
                let cols = bytes[3] - b'0';
                let rows = bytes[5] - b'0';
                let elem = if let Some(WgslTemplateArg::Type(t)) = template_args.first() {
                    self.resolve_ast_type(t)
                } else {
                    WgslType::F32
                };
                WgslType::Mat(cols, rows, Box::new(elem))
            }
            "array" => {
                let elem = if let Some(WgslTemplateArg::Type(t)) = template_args.first() {
                    self.resolve_ast_type(t)
                } else {
                    vals.first()
                        .map_or(WgslType::F32, |v| v.ty.concretize())
                };
                let (ea, es) =
                    type_align_and_size(&elem, &self.validated.structs).unwrap_or((4, 4));
                WgslType::Array {
                    elem: Box::new(elem),
                    count: Some(vals.len() as u32),
                    stride: round_up(ea, es),
                }
            }
            _ => self.validated.type_aliases.get(callee)?.clone(),
        };

        let tid = self.emit_wgsl_type(&target_ty);
        if vals.is_empty() {
            return Some(LoweredVal {
                id: self.const_null(tid),
                ty: target_ty,
            });
        }

        match &target_ty {
            WgslType::Bool | WgslType::I32 | WgslType::U32 | WgslType::F32 | WgslType::F16 => {
                Some(self.coerce_value(vals[0].clone(), &target_ty))
            }
            WgslType::Vec(n, elem) => {
                if vals.len() == 1 && vals[0].ty.is_scalar() {
                    return Some(self.splat_scalar_to_vec(vals[0].clone(), *n, elem));
                }
                let mut comps = Vec::with_capacity(*n as usize);
                for v in vals {
                    if let WgslType::Vec(k, _) = &v.ty {
                        let etid = self.emit_wgsl_type(elem);
                        for idx in 0..*k {
                            let ex = self.alloc_id();
                            emit_inst(
                                &mut self.cur_fn_body,
                                OP_COMPOSITE_EXTRACT,
                                &[etid, ex, v.id, idx as u32],
                            );
                            comps.push(ex);
                        }
                    } else {
                        let c = self.coerce_value(v.clone(), elem);
                        comps.push(c.id);
                    }
                }
                let res = self.alloc_id();
                let mut ops = vec![tid, res];
                ops.extend_from_slice(&comps);
                emit_inst(&mut self.cur_fn_body, OP_COMPOSITE_CONSTRUCT, &ops);
                Some(LoweredVal {
                    id: res,
                    ty: target_ty,
                })
            }
            WgslType::Mat(cols, rows, elem) => {
                let col_ty = WgslType::Vec(*rows, elem.clone());
                let col_tid = self.emit_wgsl_type(&col_ty);
                let mut col_ids = Vec::with_capacity(*cols as usize);
                if vals.len() == *cols as usize {
                    for v in vals {
                        col_ids.push(self.coerce_value(v.clone(), &col_ty).id);
                    }
                } else {
                    for c in 0..*cols as usize {
                        let start = c * (*rows as usize);
                        let end = (start + *rows as usize).min(vals.len());
                        let mut ops_c = vec![col_tid, self.alloc_id()];
                        let col_id = ops_c[1];
                        for v in &vals[start..end] {
                            ops_c.push(self.coerce_value(v.clone(), elem).id);
                        }
                        emit_inst(&mut self.cur_fn_body, OP_COMPOSITE_CONSTRUCT, &ops_c);
                        col_ids.push(col_id);
                    }
                }
                let res = self.alloc_id();
                let mut ops = vec![tid, res];
                ops.extend_from_slice(&col_ids);
                emit_inst(&mut self.cur_fn_body, OP_COMPOSITE_CONSTRUCT, &ops);
                Some(LoweredVal {
                    id: res,
                    ty: target_ty,
                })
            }
            WgslType::Array { elem, .. } => {
                let mut ops = vec![tid, self.alloc_id()];
                let res = ops[1];
                for v in vals {
                    ops.push(self.coerce_value(v.clone(), elem).id);
                }
                emit_inst(&mut self.cur_fn_body, OP_COMPOSITE_CONSTRUCT, &ops);
                Some(LoweredVal {
                    id: res,
                    ty: target_ty,
                })
            }
            _ => None,
        }
    }

    fn emit_builtin_math(&mut self, name: &str, vals: &[LoweredVal]) -> LoweredVal {
        let first_ty = vals
            .first()
            .map_or(WgslType::F32, |v| v.ty.concretize());
        let is_float = first_ty.is_float_or_float_vec();
        let is_unsigned = matches!(first_ty.scalar_type(), Some(WgslType::U32));

        // Direct SPIR-V instructions
        match name {
            "dot" => {
                let scalar_ty = first_ty.scalar_type().cloned().unwrap_or(WgslType::F32);
                let tid = self.emit_wgsl_type(&scalar_ty);
                let res = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_DOT,
                    &[tid, res, vals[0].id, vals[1].id],
                );
                return LoweredVal {
                    id: res,
                    ty: scalar_ty,
                };
            }
            "transpose" => {
                let out_ty = match &first_ty {
                    WgslType::Mat(c, r, e) => WgslType::Mat(*r, *c, e.clone()),
                    other => other.clone(),
                };
                let tid = self.emit_wgsl_type(&out_ty);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_TRANSPOSE, &[tid, res, vals[0].id]);
                return LoweredVal {
                    id: res,
                    ty: out_ty,
                };
            }
            "all" => {
                let tid = self.type_bool();
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_ALL, &[tid, res, vals[0].id]);
                return LoweredVal {
                    id: res,
                    ty: WgslType::Bool,
                };
            }
            "any" => {
                let tid = self.type_bool();
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_ANY, &[tid, res, vals[0].id]);
                return LoweredVal {
                    id: res,
                    ty: WgslType::Bool,
                };
            }
            "select" => {
                // WGSL `select(f, t, cond)` -> SPIR-V `OpSelect(cond, t, f)`
                let tid = self.emit_wgsl_type(&first_ty);
                let res = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_SELECT,
                    &[tid, res, vals[2].id, vals[1].id, vals[0].id],
                );
                return LoweredVal {
                    id: res,
                    ty: first_ty,
                };
            }
            "dpdx" | "dpdxCoarse" | "dpdxFine" => {
                let tid = self.emit_wgsl_type(&first_ty);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_D_PDX, &[tid, res, vals[0].id]);
                return LoweredVal {
                    id: res,
                    ty: first_ty,
                };
            }
            "dpdy" | "dpdyCoarse" | "dpdyFine" => {
                let tid = self.emit_wgsl_type(&first_ty);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_D_PDY, &[tid, res, vals[0].id]);
                return LoweredVal {
                    id: res,
                    ty: first_ty,
                };
            }
            "fwidth" | "fwidthCoarse" | "fwidthFine" => {
                let tid = self.emit_wgsl_type(&first_ty);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_FWIDTH, &[tid, res, vals[0].id]);
                return LoweredVal {
                    id: res,
                    ty: first_ty,
                };
            }
            "countOneBits" => {
                let tid = self.emit_wgsl_type(&first_ty);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_BIT_COUNT, &[tid, res, vals[0].id]);
                return LoweredVal {
                    id: res,
                    ty: first_ty,
                };
            }
            "reverseBits" => {
                let tid = self.emit_wgsl_type(&first_ty);
                let res = self.alloc_id();
                emit_inst(&mut self.cur_fn_body, OP_BIT_REVERSE, &[tid, res, vals[0].id]);
                return LoweredVal {
                    id: res,
                    ty: first_ty,
                };
            }
            "saturate" => {
                // saturate(x) = clamp(x, 0.0, 1.0)
                let zero = self.const_f32(0.0);
                let one = self.const_f32(1.0);
                let (lo_id, hi_id) = if let WgslType::Vec(n, e) = &first_ty {
                    (
                        self.splat_scalar_to_vec(
                            LoweredVal {
                                id: zero,
                                ty: WgslType::F32,
                            },
                            *n,
                            e,
                        )
                        .id,
                        self.splat_scalar_to_vec(
                            LoweredVal {
                                id: one,
                                ty: WgslType::F32,
                            },
                            *n,
                            e,
                        )
                        .id,
                    )
                } else {
                    (zero, one)
                };
                let tid = self.emit_wgsl_type(&first_ty);
                let res = self.alloc_id();
                emit_inst(
                    &mut self.cur_fn_body,
                    OP_EXT_INST,
                    &[tid, res, self.glsl_ext_id, GLSL_FCLAMP, vals[0].id, lo_id, hi_id],
                );
                return LoweredVal {
                    id: res,
                    ty: first_ty,
                };
            }
            _ => {}
        }

        // GLSL.std.450 extended instructions
        let (glsl_op, ret_ty) = match name {
            "abs" => (if is_float { GLSL_FABS } else { GLSL_SABS }, first_ty.clone()),
            "sign" => (if is_float { GLSL_FSIGN } else { GLSL_SSIGN }, first_ty.clone()),
            "floor" => (GLSL_FLOOR, first_ty.clone()),
            "ceil" => (GLSL_CEIL, first_ty.clone()),
            "round" => (GLSL_ROUND, first_ty.clone()),
            "trunc" => (GLSL_TRUNC, first_ty.clone()),
            "fract" => (GLSL_FRACT, first_ty.clone()),
            "radians" => (GLSL_RADIANS, first_ty.clone()),
            "degrees" => (GLSL_DEGREES, first_ty.clone()),
            "sin" => (GLSL_SIN, first_ty.clone()),
            "cos" => (GLSL_COS, first_ty.clone()),
            "tan" => (GLSL_TAN, first_ty.clone()),
            "asin" => (GLSL_ASIN, first_ty.clone()),
            "acos" => (GLSL_ACOS, first_ty.clone()),
            "atan" => (GLSL_ATAN, first_ty.clone()),
            "atan2" => (GLSL_ATAN2, first_ty.clone()),
            "sinh" => (GLSL_SINH, first_ty.clone()),
            "cosh" => (GLSL_COSH, first_ty.clone()),
            "tanh" => (GLSL_TANH, first_ty.clone()),
            "pow" => (GLSL_POW, first_ty.clone()),
            "exp" => (GLSL_EXP, first_ty.clone()),
            "exp2" => (GLSL_EXP2, first_ty.clone()),
            "log" => (GLSL_LOG, first_ty.clone()),
            "log2" => (GLSL_LOG2, first_ty.clone()),
            "sqrt" => (GLSL_SQRT, first_ty.clone()),
            "inverseSqrt" => (GLSL_INVERSE_SQRT, first_ty.clone()),
            "min" => (
                if is_float {
                    GLSL_FMIN
                } else if is_unsigned {
                    GLSL_UMIN
                } else {
                    GLSL_SMIN
                },
                first_ty.clone(),
            ),
            "max" => (
                if is_float {
                    GLSL_FMAX
                } else if is_unsigned {
                    GLSL_UMAX
                } else {
                    GLSL_SMAX
                },
                first_ty.clone(),
            ),
            "clamp" => (
                if is_float {
                    GLSL_FCLAMP
                } else if is_unsigned {
                    GLSL_UCLAMP
                } else {
                    GLSL_SCLAMP
                },
                first_ty.clone(),
            ),
            "mix" => (GLSL_FMIX, first_ty.clone()),
            "step" => (GLSL_STEP, first_ty.clone()),
            "smoothstep" => (GLSL_SMOOTHSTEP, first_ty.clone()),
            "fma" => (GLSL_FMA, first_ty.clone()),
            "length" => (
                GLSL_LENGTH,
                first_ty.scalar_type().cloned().unwrap_or(WgslType::F32),
            ),
            "distance" => (
                GLSL_DISTANCE,
                first_ty.scalar_type().cloned().unwrap_or(WgslType::F32),
            ),
            "cross" => (GLSL_CROSS, first_ty.clone()),
            "normalize" => (GLSL_NORMALIZE, first_ty.clone()),
            "faceForward" => (GLSL_FACE_FORWARD, first_ty.clone()),
            "reflect" => (GLSL_REFLECT, first_ty.clone()),
            "refract" => (GLSL_REFRACT, first_ty.clone()),
            "determinant" => (
                GLSL_DETERMINANT,
                first_ty.scalar_type().cloned().unwrap_or(WgslType::F32),
            ),
            "pack4x8snorm" => (GLSL_PACK_SNORM_4X8, WgslType::U32),
            "pack4x8unorm" => (GLSL_PACK_UNORM_4X8, WgslType::U32),
            "pack2x16float" => (GLSL_PACK_HALF_2X16, WgslType::U32),
            "unpack4x8snorm" => (GLSL_UNPACK_SNORM_4X8, WgslType::Vec(4, Box::new(WgslType::F32))),
            "unpack4x8unorm" => (GLSL_UNPACK_UNORM_4X8, WgslType::Vec(4, Box::new(WgslType::F32))),
            "unpack2x16float" => (GLSL_UNPACK_HALF_2X16, WgslType::Vec(2, Box::new(WgslType::F32))),
            _ => {
                let tid = self.emit_wgsl_type(&first_ty);
                return LoweredVal {
                    id: self.const_null(tid),
                    ty: first_ty,
                };
            }
        };

        let mut arg_ids = Vec::with_capacity(vals.len());
        for (idx, v) in vals.iter().enumerate() {
            // Broadcast scalar `t` in `mix(vec, vec, scalar)` to vector for GLSL.std.450 FMix
            if name == "mix"
                && idx == 2
                && v.ty.is_scalar()
                && let WgslType::Vec(n, e) = &first_ty
            {
                arg_ids.push(self.splat_scalar_to_vec(v.clone(), *n, e).id);
            } else {
                arg_ids.push(v.id);
            }
        }

        let tid = self.emit_wgsl_type(&ret_ty);
        let res = self.alloc_id();
        let mut ops = vec![tid, res, self.glsl_ext_id, glsl_op];
        ops.extend_from_slice(&arg_ids);
        emit_inst(&mut self.cur_fn_body, OP_EXT_INST, &ops);
        LoweredVal {
            id: res,
            ty: ret_ty,
        }
    }

    fn resolve_ast_type(&self, te: &WgslTypeExpr) -> WgslType {
        match te.name.as_str() {
            "bool" => WgslType::Bool,
            "i32" => WgslType::I32,
            "u32" => WgslType::U32,
            "f32" => WgslType::F32,
            "f16" => WgslType::F16,
            "vec2f" => WgslType::Vec(2, Box::new(WgslType::F32)),
            "vec3f" => WgslType::Vec(3, Box::new(WgslType::F32)),
            "vec4f" => WgslType::Vec(4, Box::new(WgslType::F32)),
            "vec2i" => WgslType::Vec(2, Box::new(WgslType::I32)),
            "vec3i" => WgslType::Vec(3, Box::new(WgslType::I32)),
            "vec4i" => WgslType::Vec(4, Box::new(WgslType::I32)),
            "vec2u" => WgslType::Vec(2, Box::new(WgslType::U32)),
            "vec3u" => WgslType::Vec(3, Box::new(WgslType::U32)),
            "vec4u" => WgslType::Vec(4, Box::new(WgslType::U32)),
            "vec2h" => WgslType::Vec(2, Box::new(WgslType::F16)),
            "vec3h" => WgslType::Vec(3, Box::new(WgslType::F16)),
            "vec4h" => WgslType::Vec(4, Box::new(WgslType::F16)),
            "mat2x2f" => WgslType::Mat(2, 2, Box::new(WgslType::F32)),
            "mat3x3f" => WgslType::Mat(3, 3, Box::new(WgslType::F32)),
            "mat4x4f" => WgslType::Mat(4, 4, Box::new(WgslType::F32)),
            "vec2" | "vec3" | "vec4" => {
                let n = match te.name.as_str() {
                    "vec2" => 2,
                    "vec3" => 3,
                    _ => 4,
                };
                let elem = match te.template_args.first() {
                    Some(WgslTemplateArg::Type(t)) => self.resolve_ast_type(t),
                    _ => WgslType::F32,
                };
                WgslType::Vec(n, Box::new(elem))
            }
            "mat2x2" | "mat2x3" | "mat2x4" | "mat3x2" | "mat3x3" | "mat3x4" | "mat4x2"
            | "mat4x3" | "mat4x4" => {
                let bytes = te.name.as_bytes();
                let cols = bytes[3] - b'0';
                let rows = bytes[5] - b'0';
                let elem = match te.template_args.first() {
                    Some(WgslTemplateArg::Type(t)) => self.resolve_ast_type(t),
                    _ => WgslType::F32,
                };
                WgslType::Mat(cols, rows, Box::new(elem))
            }
            "array" => {
                let elem = match te.template_args.first() {
                    Some(WgslTemplateArg::Type(t)) => self.resolve_ast_type(t),
                    _ => WgslType::F32,
                };
                let const_map: HashMap<String, ConstValue> = self
                    .validated
                    .consts
                    .iter()
                    .map(|(k, (_, v))| (k.clone(), v.clone()))
                    .collect();
                let count = match te.template_args.get(1) {
                    Some(WgslTemplateArg::Expr(e)) => {
                        ConstEvaluator::new(&const_map).eval(e).ok().and_then(|v| v.as_u32())
                    }
                    Some(WgslTemplateArg::Type(t)) => {
                        const_map.get(&t.name).and_then(|v| v.as_u32())
                    }
                    _ => None,
                };
                let (ea, es) =
                    type_align_and_size(&elem, &self.validated.structs).unwrap_or((4, 4));
                WgslType::Array {
                    elem: Box::new(elem),
                    count,
                    stride: round_up(ea, es),
                }
            }
            other => {
                if let Some(t) = self.validated.type_aliases.get(other) {
                    t.clone()
                } else if self.validated.structs.contains_key(other) {
                    WgslType::Struct(other.to_owned())
                } else {
                    WgslType::F32
                }
            }
        }
    }
}

fn lookup_binding(
    name: &str,
    scopes: &[HashMap<String, VarBinding>],
    globals: &HashMap<String, VarBinding>,
) -> Option<VarBinding> {
    for scope in scopes.iter().rev() {
        if let Some(b) = scope.get(name) {
            return Some(b.clone());
        }
    }
    globals.get(name).cloned()
}

fn emit_inst(out: &mut Vec<u32>, opcode: u16, operands: &[u32]) {
    let word_count = (1 + operands.len()) as u32;
    out.push((word_count << 16) | (opcode as u32));
    out.extend_from_slice(operands);
}

fn encode_string(out: &mut Vec<u32>, s: &str) {
    let bytes = s.as_bytes();
    let mut word = 0u32;
    let mut shift = 0u32;
    for &b in bytes {
        word |= (b as u32) << shift;
        shift += 8;
        if shift == 32 {
            out.push(word);
            word = 0;
            shift = 0;
        }
    }
    // Always append NUL terminator (padding remaining bytes with 0)
    out.push(word);
}

fn address_space_to_spirv(space: AddressSpace) -> u32 {
    match space {
        AddressSpace::Function => SC_FUNCTION,
        AddressSpace::Private => SC_PRIVATE,
        AddressSpace::Workgroup => SC_WORKGROUP,
        AddressSpace::Uniform => SC_UNIFORM,
        AddressSpace::Storage => SC_STORAGE_BUFFER,
        AddressSpace::Handle => SC_UNIFORM_CONSTANT,
    }
}

fn spirv_to_address_space(sc: u32) -> AddressSpace {
    match sc {
        SC_PRIVATE => AddressSpace::Private,
        SC_WORKGROUP => AddressSpace::Workgroup,
        SC_UNIFORM => AddressSpace::Uniform,
        SC_STORAGE_BUFFER => AddressSpace::Storage,
        SC_UNIFORM_CONSTANT => AddressSpace::Handle,
        _ => AddressSpace::Function,
    }
}

fn builtin_to_spirv(b: BuiltinValue) -> u32 {
    match b {
        BuiltinValue::Position => BUILTIN_POSITION,
        BuiltinValue::ClipDistances => BUILTIN_CLIP_DISTANCE,
        BuiltinValue::FrontFacing => BUILTIN_FRONT_FACING,
        BuiltinValue::SampleIndex => BUILTIN_SAMPLE_ID,
        BuiltinValue::SampleMask => BUILTIN_SAMPLE_MASK,
        BuiltinValue::FragDepth => BUILTIN_FRAG_DEPTH,
        BuiltinValue::NumWorkgroups => BUILTIN_NUM_WORKGROUPS,
        BuiltinValue::WorkgroupId => BUILTIN_WORKGROUP_ID,
        BuiltinValue::LocalInvocationId => BUILTIN_LOCAL_INVOCATION_ID,
        BuiltinValue::GlobalInvocationId => BUILTIN_GLOBAL_INVOCATION_ID,
        BuiltinValue::LocalInvocationIndex => BUILTIN_LOCAL_INVOCATION_INDEX,
        BuiltinValue::SubgroupSize => BUILTIN_SUBGROUP_SIZE,
        BuiltinValue::SubgroupInvocationId => BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID,
        BuiltinValue::VertexIndex => BUILTIN_VERTEX_INDEX,
        BuiltinValue::InstanceIndex => BUILTIN_INSTANCE_INDEX,
    }
}

fn texel_format_to_spirv(fmt: TexelFormat) -> u32 {
    match fmt {
        TexelFormat::Rgba32Float => 1,
        TexelFormat::Rgba16Float => 2,
        TexelFormat::R32Float => 3,
        TexelFormat::Rgba8Unorm | TexelFormat::Bgra8Unorm => 4,
        TexelFormat::Rgba8Snorm => 5,
        TexelFormat::Rg32Float => 6,
        TexelFormat::Rgba32Sint => 21,
        TexelFormat::Rgba16Sint => 22,
        TexelFormat::Rgba8Sint => 23,
        TexelFormat::R32Sint => 24,
        TexelFormat::Rg32Sint => 25,
        TexelFormat::Rgba32Uint => 30,
        TexelFormat::Rgba16Uint => 31,
        TexelFormat::Rgba8Uint => 32,
        TexelFormat::R32Uint => 33,
        TexelFormat::Rg32Uint => 34,
    }
}

struct SpirvIoAttrs {
    location: Option<u32>,
    builtin: Option<BuiltinValue>,
    interpolate: Option<(InterpolationType, Option<InterpolationSampling>)>,
}

fn extract_attrs_for_spirv(attrs: &[WgslAttribute]) -> SpirvIoAttrs {
    let mut loc = None;
    let mut bi = None;
    let mut interp = None;
    let empty = HashMap::new();
    let eval = ConstEvaluator::new(&empty);
    for a in attrs {
        match &a.kind {
            WgslAttrKind::Location(e) => {
                loc = eval.eval(e).ok().and_then(|v| v.as_u32());
            }
            WgslAttrKind::Builtin(b) => bi = Some(*b),
            WgslAttrKind::Interpolate { kind, sampling } => interp = Some((*kind, *sampling)),
            _ => {}
        }
    }
    SpirvIoAttrs {
        location: loc,
        builtin: bi,
        interpolate: interp,
    }
}

/// Converts IEEE-754 f32 to IEEE-754 binary16 (f16) bit pattern.
fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let mant = bits & 0x007F_FFFF;
    if exp <= 0 {
        sign
    } else if exp >= 31 {
        sign | 0x7C00
    } else {
        sign | ((exp as u16) << 10) | ((mant >> 13) as u16)
    }
}

// ============================================================================
// SECTION 8: SPIR-V STRUCTURAL VERIFIER & TOP-LEVEL COMPILER API
// ============================================================================

/// Summary report produced by `SpirvValidator::verify`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpirvVerificationReport {
    pub version_major: u8,
    pub version_minor: u8,
    pub bound: u32,
    pub instruction_count: usize,
    pub capability_count: usize,
    pub entry_point_count: usize,
    pub function_count: usize,
    pub basic_block_count: usize,
    pub defined_ssa_ids: usize,
}

/// Structural verifier for SPIR-V 1.0–1.6 binaries.
///
/// Validates:
/// - 5-word header (magic `0x07230203`, version, non-zero bound, schema 0)
/// - Exact instruction word boundaries (no truncated or 0-length instructions)
/// - SPIR-V Section 2.4 logical module section ordering
/// - Presence of `OpCapability Shader` and `OpMemoryModel`
/// - SSA ID bounds (`0 < id < bound`) and single-definition uniqueness
/// - Function / basic block structure (`OpLabel`, entry-block `OpVariable` hoisting,
///   valid block terminators, balanced `OpFunction` / `OpFunctionEnd`)
pub struct SpirvValidator;

impl SpirvValidator {
    /// Structurally verifies a `SpirvBinary` word stream.
    pub fn verify(binary: &SpirvBinary) -> Result<SpirvVerificationReport, Vec<WgslError>> {
        Self::verify_words(&binary.words)
    }

    /// Structurally verifies a raw SPIR-V word slice.
    pub fn verify_words(words: &[u32]) -> Result<SpirvVerificationReport, Vec<WgslError>> {
        let mut errors = Vec::new();
        let sp = Span::default();

        if words.len() < 5 {
            errors.push(WgslError::error(
                DiagnosticPhase::SpirvVerify,
                sp,
                format!("SPIR-V binary too short: {} words (minimum 5)", words.len()),
            ));
            return Err(errors);
        }

        if words[0] != SPIRV_MAGIC {
            errors.push(WgslError::error(
                DiagnosticPhase::SpirvVerify,
                sp,
                format!(
                    "invalid SPIR-V magic: expected 0x{SPIRV_MAGIC:08X}, found 0x{:08X}",
                    words[0]
                ),
            ));
        }

        let version = words[1];
        let version_major = ((version >> 16) & 0xFF) as u8;
        let version_minor = ((version >> 8) & 0xFF) as u8;
        if version_major != 1 || version_minor > 6 {
            errors.push(WgslError::error(
                DiagnosticPhase::SpirvVerify,
                sp,
                format!("unsupported SPIR-V version {version_major}.{version_minor}"),
            ));
        }

        let bound = words[3];
        if bound == 0 {
            errors.push(WgslError::error(
                DiagnosticPhase::SpirvVerify,
                sp,
                "SPIR-V header ID bound must be greater than 0",
            ));
        }
        if words[4] != 0 {
            errors.push(WgslError::error(
                DiagnosticPhase::SpirvVerify,
                sp,
                format!("SPIR-V header schema must be 0, found {}", words[4]),
            ));
        }

        let mut pc = 5usize;
        let mut current_section: u8 = 0;
        let mut instruction_count = 0usize;
        let mut capability_count = 0usize;
        let mut has_shader_cap = false;
        let mut has_memory_model = false;
        let mut entry_point_count = 0usize;
        let mut function_count = 0usize;
        let mut basic_block_count = 0usize;
        let mut defined_ids: HashSet<u32> = HashSet::new();

        let mut in_function = false;
        let mut in_block = false;
        let mut block_terminated = false;
        let mut block_index_in_fn = 0usize;
        let mut seen_non_var_in_entry_block = false;

        while pc < words.len() {
            let header_word = words[pc];
            let wc = (header_word >> 16) as usize;
            let opcode = (header_word & 0xFFFF) as u16;
            if wc == 0 || pc + wc > words.len() {
                errors.push(WgslError::error(
                    DiagnosticPhase::SpirvVerify,
                    sp,
                    format!(
                        "malformed SPIR-V instruction at word {pc}: word_count={wc}, remaining={}",
                        words.len() - pc
                    ),
                ));
                break;
            }
            let ops = &words[pc + 1..pc + wc];
            instruction_count += 1;

            // Section ordering check (outside functions)
            if !in_function {
                let sec = spirv_module_section(opcode);
                if sec < current_section {
                    errors.push(WgslError::error(
                        DiagnosticPhase::SpirvVerify,
                        sp,
                        format!(
                            "SPIR-V section ordering violation at word {pc}: opcode {opcode} (section {sec}) appeared after section {current_section}"
                        ),
                    ));
                } else {
                    current_section = sec;
                }
            }

            // Track SSA result ID definition & bounds
            if let Some(res_id) = result_id_for_opcode(opcode, ops) {
                if res_id == 0 || res_id >= bound {
                    errors.push(WgslError::error(
                        DiagnosticPhase::SpirvVerify,
                        sp,
                        format!(
                            "SSA result ID %{res_id} out of bounds (bound={bound}) at word {pc} opcode {opcode}"
                        ),
                    ));
                } else if !defined_ids.insert(res_id) {
                    errors.push(WgslError::error(
                        DiagnosticPhase::SpirvVerify,
                        sp,
                        format!("duplicate SSA definition of %{res_id} at word {pc} opcode {opcode}"),
                    ));
                }
            }

            match opcode {
                OP_CAPABILITY => {
                    capability_count += 1;
                    if ops.first() == Some(&CAP_SHADER) {
                        has_shader_cap = true;
                    }
                }
                OP_MEMORY_MODEL => {
                    has_memory_model = true;
                }
                OP_ENTRY_POINT => {
                    entry_point_count += 1;
                }
                OP_FUNCTION => {
                    if in_function {
                        errors.push(WgslError::error(
                            DiagnosticPhase::SpirvVerify,
                            sp,
                            format!("nested OpFunction at word {pc}"),
                        ));
                    }
                    in_function = true;
                    in_block = false;
                    block_terminated = false;
                    block_index_in_fn = 0;
                    seen_non_var_in_entry_block = false;
                    function_count += 1;
                }
                OP_FUNCTION_END => {
                    if !in_function {
                        errors.push(WgslError::error(
                            DiagnosticPhase::SpirvVerify,
                            sp,
                            format!("OpFunctionEnd outside of function at word {pc}"),
                        ));
                    }
                    if in_block && !block_terminated {
                        errors.push(WgslError::error(
                            DiagnosticPhase::SpirvVerify,
                            sp,
                            format!("basic block not terminated before OpFunctionEnd at word {pc}"),
                        ));
                    }
                    in_function = false;
                    in_block = false;
                    block_terminated = false;
                }
                OP_LABEL => {
                    if !in_function {
                        errors.push(WgslError::error(
                            DiagnosticPhase::SpirvVerify,
                            sp,
                            format!("OpLabel outside of function at word {pc}"),
                        ));
                    }
                    if in_block && !block_terminated {
                        errors.push(WgslError::error(
                            DiagnosticPhase::SpirvVerify,
                            sp,
                            format!("previous basic block not terminated before OpLabel at word {pc}"),
                        ));
                    }
                    in_block = true;
                    block_terminated = false;
                    block_index_in_fn += 1;
                    basic_block_count += 1;
                }
                OP_VARIABLE if in_function => {
                    if block_index_in_fn != 1 || seen_non_var_in_entry_block {
                        errors.push(WgslError::error(
                            DiagnosticPhase::SpirvVerify,
                            sp,
                            format!(
                                "Function-scope OpVariable at word {pc} must appear at the start of the entry block"
                            ),
                        ));
                    }
                }
                OP_FUNCTION_PARAMETER => {}
                op if in_function => {
                    if !in_block {
                        errors.push(WgslError::error(
                            DiagnosticPhase::SpirvVerify,
                            sp,
                            format!("instruction opcode {op} at word {pc} appears before OpLabel"),
                        ));
                    }
                    if block_index_in_fn == 1 {
                        seen_non_var_in_entry_block = true;
                    }
                    if is_block_terminator(op) {
                        block_terminated = true;
                    }
                }
                _ => {}
            }

            pc += wc;
        }

        if in_function {
            errors.push(WgslError::error(
                DiagnosticPhase::SpirvVerify,
                sp,
                "unclosed OpFunction (missing OpFunctionEnd)",
            ));
        }
        if !has_shader_cap {
            errors.push(WgslError::error(
                DiagnosticPhase::SpirvVerify,
                sp,
                "missing required `OpCapability Shader`",
            ));
        }
        if !has_memory_model {
            errors.push(WgslError::error(
                DiagnosticPhase::SpirvVerify,
                sp,
                "missing required `OpMemoryModel`",
            ));
        }

        if !errors.is_empty() {
            return Err(errors);
        }

        Ok(SpirvVerificationReport {
            version_major,
            version_minor,
            bound,
            instruction_count,
            capability_count,
            entry_point_count,
            function_count,
            basic_block_count,
            defined_ssa_ids: defined_ids.len(),
        })
    }
}

fn spirv_module_section(opcode: u16) -> u8 {
    match opcode {
        OP_CAPABILITY => 1,
        OP_EXT_INST_IMPORT => 3,
        OP_MEMORY_MODEL => 4,
        OP_ENTRY_POINT => 5,
        OP_EXECUTION_MODE => 6,
        OP_NAME | OP_MEMBER_NAME => 7,
        OP_DECORATE | OP_MEMBER_DECORATE => 8,
        OP_TYPE_VOID
        | OP_TYPE_BOOL
        | OP_TYPE_INT
        | OP_TYPE_FLOAT
        | OP_TYPE_VECTOR
        | OP_TYPE_MATRIX
        | OP_TYPE_IMAGE
        | OP_TYPE_SAMPLER
        | OP_TYPE_SAMPLED_IMAGE
        | OP_TYPE_ARRAY
        | OP_TYPE_RUNTIME_ARRAY
        | OP_TYPE_STRUCT
        | OP_TYPE_POINTER
        | OP_TYPE_FUNCTION
        | OP_CONSTANT_TRUE
        | OP_CONSTANT_FALSE
        | OP_CONSTANT
        | OP_CONSTANT_COMPOSITE
        | OP_CONSTANT_NULL
        | OP_VARIABLE => 9,
        OP_FUNCTION | OP_FUNCTION_PARAMETER | OP_FUNCTION_END => 10,
        _ => 10,
    }
}

fn is_block_terminator(opcode: u16) -> bool {
    matches!(
        opcode,
        OP_BRANCH
            | OP_BRANCH_CONDITIONAL
            | OP_SWITCH
            | OP_KILL
            | OP_RETURN
            | OP_RETURN_VALUE
            | OP_UNREACHABLE
    )
}

fn result_id_for_opcode(opcode: u16, ops: &[u32]) -> Option<u32> {
    match opcode {
        // Result ID is operand 0 (no result type)
        OP_EXT_INST_IMPORT
        | OP_TYPE_VOID
        | OP_TYPE_BOOL
        | OP_TYPE_INT
        | OP_TYPE_FLOAT
        | OP_TYPE_VECTOR
        | OP_TYPE_MATRIX
        | OP_TYPE_IMAGE
        | OP_TYPE_SAMPLER
        | OP_TYPE_SAMPLED_IMAGE
        | OP_TYPE_ARRAY
        | OP_TYPE_RUNTIME_ARRAY
        | OP_TYPE_STRUCT
        | OP_TYPE_POINTER
        | OP_TYPE_FUNCTION
        | OP_LABEL => ops.first().copied(),
        // Instructions with no result ID
        OP_NAME
        | OP_MEMBER_NAME
        | OP_MEMORY_MODEL
        | OP_ENTRY_POINT
        | OP_EXECUTION_MODE
        | OP_CAPABILITY
        | OP_DECORATE
        | OP_MEMBER_DECORATE
        | OP_FUNCTION_END
        | OP_STORE
        | OP_IMAGE_WRITE
        | OP_CONTROL_BARRIER
        | OP_ATOMIC_STORE
        | OP_LOOP_MERGE
        | OP_SELECTION_MERGE
        | OP_BRANCH
        | OP_BRANCH_CONDITIONAL
        | OP_SWITCH
        | OP_KILL
        | OP_RETURN
        | OP_RETURN_VALUE
        | OP_UNREACHABLE => None,
        // All other instructions have `[ResultType, ResultId, ...]`
        _ => ops.get(1).copied(),
    }
}

/// Options controlling WGSL compilation and verification.
#[derive(Clone, Debug)]
pub struct WgslCompileOptions {
    /// Whether to run `SpirvValidator::verify` on the emitted binary before returning.
    pub verify_spirv: bool,
}

impl Default for WgslCompileOptions {
    fn default() -> Self {
        Self { verify_spirv: true }
    }
}

/// Complete output of `compile_wgsl_with_options`.
#[derive(Clone, Debug)]
pub struct CompiledWgsl {
    pub validated: ValidatedModule,
    pub spirv: SpirvBinary,
    pub verification: Option<SpirvVerificationReport>,
}

/// Compiles WGSL source code into a verified SPIR-V 1.5 binary.
pub fn compile_wgsl_to_spirv(source: &str) -> Result<SpirvBinary, Vec<WgslError>> {
    compile_wgsl_with_options(source, &WgslCompileOptions::default()).map(|c| c.spirv)
}

/// Compiles WGSL source code with explicit options, returning the validated AST,
/// layout metadata, SPIR-V binary, and optional structural verification report.
pub fn compile_wgsl_with_options(
    source: &str,
    options: &WgslCompileOptions,
) -> Result<CompiledWgsl, Vec<WgslError>> {
    let mut lexer = WgslLexer::new(source);
    let tokens = lexer.tokenize()?;
    let mut parser = WgslParser::new(tokens);
    let module = parser.parse_module()?;
    let validated = WgslValidator::new(&module).validate()?;
    let emitter = WgslSpirvEmitter::new(&validated);
    let spirv = emitter.emit()?;
    let verification = if options.verify_spirv {
        Some(SpirvValidator::verify(&spirv)?)
    } else {
        None
    };
    Ok(CompiledWgsl {
        validated,
        spirv,
        verification,
    })
}

/// Computes a deterministic human-readable reflection summary of a compiled WGSL module
/// (bindings, struct layouts, entry points, and SPIR-V metrics).
pub fn reflect_wgsl_module(compiled: &CompiledWgsl) -> BTreeMap<String, String> {
    let mut info = BTreeMap::new();
    info.insert(
        "spirv_words".to_owned(),
        compiled.spirv.word_count().to_string(),
    );
    info.insert("spirv_bound".to_owned(), compiled.spirv.bound.to_string());
    info.insert(
        "entry_points".to_owned(),
        compiled
            .validated
            .entry_points
            .iter()
            .map(|ep| format!("{}:{:?}", ep.name, ep.stage))
            .collect::<Vec<_>>()
            .join(","),
    );
    info.insert(
        "structs".to_owned(),
        compiled.validated.structs.len().to_string(),
    );
    info.insert(
        "globals".to_owned(),
        compiled.validated.globals.len().to_string(),
    );
    info
}
