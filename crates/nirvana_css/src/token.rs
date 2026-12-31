//! CSS token definitions according to CSS Syntax Module Level 3.

/// Recognized dimension units in CSS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DimensionUnit {
    Px,
    Em,
    Rem,
    Pt,
    Vw,
    Vh,
    Percent,
    Fr,
    /// `lh`: the element's own computed line height.
    Lh,
    /// `ch`, `ex`, `cap`, `ic`: lengths of the element's own font (CSS Values 4 §6.1.1).
    Ch,
    Ex,
    Cap,
    Ic,
    /// `vmin`: the smaller of `vw` and `vh`.
    Vmin,
    /// `vmax`: the larger of `vw` and `vh`.
    Vmax,
    /// `cqw`: 1% of the query container's width.
    Cqw,
    /// `cqh`: 1% of the query container's height.
    Cqh,
    /// `cqi`: 1% of the query container's inline size.
    Cqi,
    /// `cqb`: 1% of the query container's block size.
    Cqb,
    /// `cqmin`: the smaller of `cqi` and `cqb`.
    Cqmin,
    /// `cqmax`: the larger of `cqi` and `cqb`.
    Cqmax,
}

impl DimensionUnit {
    /// True for the container query length units (`cqw` … `cqmax`).
    pub fn is_container_relative(self) -> bool {
        matches!(self, Self::Cqw | Self::Cqh | Self::Cqi | Self::Cqb | Self::Cqmin | Self::Cqmax)
    }

    /// The unit's CSS spelling.
    pub fn as_css(self) -> &'static str {
        match self {
            Self::Px => "px",
            Self::Em => "em",
            Self::Rem => "rem",
            Self::Pt => "pt",
            Self::Vw => "vw",
            Self::Vh => "vh",
            Self::Percent => "%",
            Self::Fr => "fr",
            Self::Lh => "lh",
            Self::Ch => "ch",
            Self::Ex => "ex",
            Self::Cap => "cap",
            Self::Ic => "ic",
            Self::Vmin => "vmin",
            Self::Vmax => "vmax",
            Self::Cqw => "cqw",
            Self::Cqh => "cqh",
            Self::Cqi => "cqi",
            Self::Cqb => "cqb",
            Self::Cqmin => "cqmin",
            Self::Cqmax => "cqmax",
        }
    }
}

/// Token produced by the CSS tokenizer.
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Ident(String),
    Hash(String),
    String(String),
    Number(f32),
    Dimension(f32, DimensionUnit),
    AtKeyword(String),
    Function(String),
    Dot,
    Colon,
    Semicolon,
    Comma,
    Star,
    OpenBrace,
    CloseBrace,
    OpenParen,
    CloseParen,
    OpenBracket,
    CloseBracket,
    Greater,
    Less,
    Plus,
    Tilde,
    Bang,
    Ampersand,
    Equals,
    Slash,
    Includes,
    DashMatch,
    PrefixMatch,
    SuffixMatch,
    SubstringMatch,
    Eof,
}
