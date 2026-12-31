//! Tokens produced by the lexer.

use crate::span::Span;

/// What kind of token this is. Keywords are identifiers here: whether a word is
/// reserved depends on context (strict mode, generators, async functions, modules),
/// so the parser decides.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    /// An identifier name. `escaped` is true when it contained `\u` escapes, which
    /// stops it from acting as a keyword.
    Ident { name: crate::name::Name, escaped: bool },
    /// `#name` inside a class body.
    PrivateName(String),
    Number(f64),
    /// A BigInt literal: its decimal digits, without the `n`.
    BigInt(String),
    /// A string literal's value. `legacy_octal` marks escapes that strict mode rejects.
    Str { value: String, legacy_octal: bool },
    /// A template piece. `cooked` is `None` when an escape is invalid (allowed only
    /// in tagged templates). `tail` is true for the final piece.
    /// `text` is `(cooked, raw)`, boxed so that every token stays small.
    Template {
        text: Box<(Option<String>, String)>,
        tail: bool,
    },
    /// A regular expression literal (`(pattern, flags)`), produced only when the parser
    /// asks to rescan `/`.
    RegExp(Box<(String, String)>),
    Punct(Punct),
    Eof,
}

/// Punctuators, longest-match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Punct {
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Ellipsis,
    Semicolon,
    Comma,
    Lt,
    Gt,
    LtEq,
    GtEq,
    EqEq,
    NotEq,
    EqEqEq,
    NotEqEq,
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,
    Shl,
    Shr,
    UShr,
    Amp,
    Pipe,
    Caret,
    Bang,
    Tilde,
    AmpAmp,
    PipePipe,
    Question,
    QuestionQuestion,
    QuestionDot,
    Colon,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    StarStarEq,
    SlashEq,
    PercentEq,
    ShlEq,
    ShrEq,
    UShrEq,
    AmpEq,
    PipeEq,
    CaretEq,
    AmpAmpEq,
    PipePipeEq,
    QuestionQuestionEq,
    Arrow,
    At,
}

impl Punct {
    pub fn as_str(self) -> &'static str {
        use Punct::*;
        match self {
            LBrace => "{",
            RBrace => "}",
            LParen => "(",
            RParen => ")",
            LBracket => "[",
            RBracket => "]",
            Dot => ".",
            Ellipsis => "...",
            Semicolon => ";",
            Comma => ",",
            Lt => "<",
            Gt => ">",
            LtEq => "<=",
            GtEq => ">=",
            EqEq => "==",
            NotEq => "!=",
            EqEqEq => "===",
            NotEqEq => "!==",
            Plus => "+",
            Minus => "-",
            Star => "*",
            StarStar => "**",
            Slash => "/",
            Percent => "%",
            PlusPlus => "++",
            MinusMinus => "--",
            Shl => "<<",
            Shr => ">>",
            UShr => ">>>",
            Amp => "&",
            Pipe => "|",
            Caret => "^",
            Bang => "!",
            Tilde => "~",
            AmpAmp => "&&",
            PipePipe => "||",
            Question => "?",
            QuestionQuestion => "??",
            QuestionDot => "?.",
            Colon => ":",
            Eq => "=",
            PlusEq => "+=",
            MinusEq => "-=",
            StarEq => "*=",
            StarStarEq => "**=",
            SlashEq => "/=",
            PercentEq => "%=",
            ShlEq => "<<=",
            ShrEq => ">>=",
            UShrEq => ">>>=",
            AmpEq => "&=",
            PipeEq => "|=",
            CaretEq => "^=",
            AmpAmpEq => "&&=",
            PipePipeEq => "||=",
            QuestionQuestionEq => "??=",
            Arrow => "=>",
            At => "@",
        }
    }
}

/// One token with its position and whether a line break came before it
/// (needed for automatic semicolon insertion and restricted productions).
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    pub newline_before: bool,
}

impl Token {
    pub fn is_punct(&self, p: Punct) -> bool {
        matches!(self.kind, TokenKind::Punct(q) if q == p)
    }

    /// True for an unescaped identifier spelled exactly `word`.
    pub fn is_word(&self, word: &str) -> bool {
        matches!(&self.kind, TokenKind::Ident { name, escaped: false } if name == word)
    }

    pub fn ident_name(&self) -> Option<&str> {
        match &self.kind {
            TokenKind::Ident { name, .. } => Some(name),
            _ => None,
        }
    }
}
