//! Phase 5/10 Part A: Full International Text Layout, Unicode Bidi (UAX #9),
//! Line Breaking (UAX #14), Script Run Resolution (UAX #24), Liang Hyphenation,
//! and OpenType GSUB/GPOS Shaping (`#![forbid(unsafe_code)]`).
//!
//! Subsystems provided by this module:
//! 1. **Unicode Bidirectional Algorithm (UAX #9)**:
//!    - Paragraph splitting (`P1`) and base level detection (`P2`/`P3`)
//!    - Explicit directional embeddings, overrides, and isolates (`X1`–`X8`)
//!    - Isolating run sequence construction (`X9`–`X10`)
//!    - Weak type resolution (`W1`–`W7`)
//!    - Paired-bracket algorithm (`N0` / BD14–BD16) via [`BracketPairResolver`]
//!    - Neutral & isolate resolution (`N1`–`N2`), implicit levels (`I1`–`I2`)
//!    - Line-level visual reordering & glyph mirroring (`L1`–`L4`)
//! 2. **Unicode Line Breaking Algorithm (UAX #14) & Dictionary Segmentation**:
//!    - Complete line-break class classification (`BK`, `CR`, `LF`, `CM`, `ZWJ`, `WJ`,
//!      `GL`, `BA`, `BB`, `NS`, `ID`, `AL`, `NU`, `OP`, `CL`, `QU`, `PR`, `PO`, `EX`,
//!      `IS`, `HY`, `SY`, `SP`, `ZW`, `RI`, `EB`, `EM`, `SA`, `HL`, `CP`, `IN`, `CJ`)
//!    - Full LB1–LB31 rule engine including Emoji-ZWJ preservation (`LB8a`) and
//!      Regional Indicator pairing (`LB30a`)
//!    - Dictionary-assisted Thai/Lao/CJK segmentation & Japanese Kinsoku shori rules
//! 3. **Script Run Segmentation (UAX #24) & Liang Pattern Hyphenation**:
//!    - `Common` / `Inherited` resolution with paired-bracket script propagation and
//!      `Script_Extensions` matching
//!    - Knuth-Liang pattern hyphenation engine (`en-US`, `de`, `fr`, custom patterns)
//! 4. **OpenType GSUB/GPOS Shaping & International Typography**:
//!    - Arabic / Syriac / N'Ko cursive contextual joining (`isol`/`init`/`medi`/`fina`)
//!      with mandatory `Lam + Alef` ligatures
//!    - OpenType binary `GSUB` / `GPOS` / `cmap` / `hmtx` / `kern` parser & programmatic
//!      shaping engine (`liga`/`rlig`/`clig`/`kern`/`mark`)
//!    - Vertical CJK layout (`vert`/`vrt2`) & UAX #50 upright vs rotated segmentation
//!    - CSS `font-variant-*` (`smcp`/`c2sc`/`tnum`/`pnum`/`frac`/`zero`/`ordn`) engine

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt;

// ============================================================================
// SHARED CORE TYPES
// ============================================================================

/// Errors produced by international layout, hyphenation, or OpenType table parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntlLayoutError {
    /// Binary OpenType table (`GSUB`, `GPOS`, `cmap`, etc.) was truncated or malformed.
    InvalidOpenTypeTable(&'static str),
    /// A Liang hyphenation pattern string contained invalid syntax.
    InvalidHyphenationPattern(String),
    /// An invalid feature tag or configuration parameter was supplied.
    InvalidConfiguration(String),
}

impl fmt::Display for IntlLayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOpenTypeTable(msg) => write!(f, "invalid OpenType table: {msg}"),
            Self::InvalidHyphenationPattern(pat) => {
                write!(f, "invalid Liang hyphenation pattern: {pat}")
            }
            Self::InvalidConfiguration(msg) => write!(f, "invalid layout configuration: {msg}"),
        }
    }
}

impl std::error::Error for IntlLayoutError {}

/// Logical or visual horizontal direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BidiDirection {
    /// Left-to-right direction (even embedding level).
    #[default]
    Ltr,
    /// Right-to-left direction (odd embedding level).
    Rtl,
}

impl BidiDirection {
    /// Returns the direction corresponding to a UAX #9 embedding level.
    #[inline]
    pub const fn from_level(level: u8) -> Self {
        if level & 1 == 1 {
            Self::Rtl
        } else {
            Self::Ltr
        }
    }

    /// Returns the base embedding level (`0` for LTR, `1` for RTL).
    #[inline]
    pub const fn base_level(self) -> u8 {
        match self {
            Self::Ltr => 0,
            Self::Rtl => 1,
        }
    }

    /// Returns the opposite direction.
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Ltr => Self::Rtl,
            Self::Rtl => Self::Ltr,
        }
    }
}

/// Requested paragraph base direction (CSS `direction` / `unicode-bidi: plaintext`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ParagraphBaseDirection {
    /// Automatically detect per paragraph via UAX #9 rules P2/P3 (`unicode-bidi: plaintext`).
    #[default]
    Auto,
    /// Force Left-to-Right paragraph embedding level 0.
    Ltr,
    /// Force Right-to-Left paragraph embedding level 1.
    Rtl,
}

// ============================================================================
// SECTION 1: UNICODE BIDIRECTIONAL ALGORITHM (UAX #9)
// ============================================================================

/// Maximum explicit embedding/isolate depth permitted by UAX #9 (`max_depth = 125`).
pub const BIDI_MAX_DEPTH: u8 = 125;

/// Maximum paired bracket stack depth permitted by UAX #9 BD16 (`63`).
pub const BIDI_MAX_PAIRED_BRACKET_DEPTH: usize = 63;

/// All 23 UAX #9 Bidirectional Character Types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BidiClass {
    /// Strong Left-to-Right (`L`).
    L,
    /// Strong Right-to-Left (`R`).
    R,
    /// Strong Right-to-Left Arabic (`AL`).
    AL,
    /// Weak European Number (`EN`).
    EN,
    /// Weak European Number Separator (`ES`).
    ES,
    /// Weak European Number Terminator (`ET`).
    ET,
    /// Weak Arabic Number (`AN`).
    AN,
    /// Weak Common Number Separator (`CS`).
    CS,
    /// Weak Nonspacing Mark (`NSM`).
    NSM,
    /// Weak Boundary Neutral (`BN`).
    BN,
    /// Paragraph Separator (`B`).
    B,
    /// Segment Separator (`S`).
    S,
    /// Whitespace (`WS`).
    WS,
    /// Other Neutrals (`ON`).
    ON,
    /// Explicit Left-to-Right Embedding (`LRE`, `U+202A`).
    LRE,
    /// Explicit Left-to-Right Override (`LRO`, `U+202D`).
    LRO,
    /// Explicit Right-to-Left Embedding (`RLE`, `U+202B`).
    RLE,
    /// Explicit Right-to-Left Override (`RLO`, `U+202E`).
    RLO,
    /// Pop Directional Format (`PDF`, `U+202C`).
    PDF,
    /// Explicit Left-to-Right Isolate (`LRI`, `U+2066`).
    LRI,
    /// Explicit Right-to-Left Isolate (`RLI`, `U+2067`).
    RLI,
    /// Explicit First Strong Isolate (`FSI`, `U+2068`).
    FSI,
    /// Pop Directional Isolate (`PDI`, `U+2069`).
    PDI,
}

impl BidiClass {
    /// Returns `true` if the class is a strong directional type (`L`, `R`, or `AL`).
    #[inline]
    pub const fn is_strong(self) -> bool {
        matches!(self, Self::L | Self::R | Self::AL)
    }

    /// Returns `true` if the class is an explicit isolate initiator (`LRI`, `RLI`, `FSI`).
    #[inline]
    pub const fn is_isolate_initiator(self) -> bool {
        matches!(self, Self::LRI | Self::RLI | Self::FSI)
    }

    /// Returns `true` if the class is removed by UAX #9 rule X9 (`LRE`, `RLE`, `LRO`, `RLO`, `PDF`, `BN`).
    #[inline]
    pub const fn is_removed_by_x9(self) -> bool {
        matches!(
            self,
            Self::LRE | Self::RLE | Self::LRO | Self::RLO | Self::PDF | Self::BN
        )
    }

    /// Returns `true` if the class is treated as a Neutral or Isolate (`NI`) in rules N0–N2.
    #[inline]
    pub const fn is_neutral_or_isolate(self) -> bool {
        matches!(
            self,
            Self::B | Self::S | Self::WS | Self::ON | Self::FSI | Self::LRI | Self::RLI | Self::PDI
        )
    }

    /// Returns `true` if the class is reset to paragraph level at line ends in rule L1.
    #[inline]
    pub const fn is_l1_resettable(self) -> bool {
        matches!(
            self,
            Self::WS | Self::FSI | Self::LRI | Self::RLI | Self::PDI
        )
    }

    /// Maps `R`, `AL`, `EN`, `AN` to `R` and `L` to `L` for neutral resolution (rules N0/N1).
    #[inline]
    pub const fn strong_for_neutral(self) -> Option<BidiDirection> {
        match self {
            Self::L => Some(BidiDirection::Ltr),
            Self::R | Self::AL | Self::EN | Self::AN => Some(BidiDirection::Rtl),
            _ => None,
        }
    }

    /// Returns the strong direction (`L` -> `Ltr`, `R` | `AL` -> `Rtl`) for P2/P3 and W7.
    #[inline]
    pub const fn strong_direction(self) -> Option<BidiDirection> {
        match self {
            Self::L => Some(BidiDirection::Ltr),
            Self::R | Self::AL => Some(BidiDirection::Rtl),
            _ => None,
        }
    }
}

/// Classifies a Unicode scalar value into its UAX #9 [`BidiClass`].
pub fn bidi_class(c: char) -> BidiClass {
    let cp = c as u32;
    match cp {
        // Explicit Bidi formatting & directional marks
        0x200E => BidiClass::L,   // LRM
        0x200F => BidiClass::R,   // RLM
        0x061C => BidiClass::AL,  // ALM
        0x202A => BidiClass::LRE,
        0x202B => BidiClass::RLE,
        0x202C => BidiClass::PDF,
        0x202D => BidiClass::LRO,
        0x202E => BidiClass::RLO,
        0x2066 => BidiClass::LRI,
        0x2067 => BidiClass::RLI,
        0x2068 => BidiClass::FSI,
        0x2069 => BidiClass::PDI,

        // ASCII C0 controls & Basic Latin
        0x0000..=0x0008 | 0x000E..=0x001B => BidiClass::BN,
        0x0009 | 0x000B | 0x001F => BidiClass::S,
        0x000A | 0x000D | 0x001C..=0x001E => BidiClass::B,
        0x000C | 0x0020 => BidiClass::WS,
        0x0021..=0x0022 | 0x0026..=0x002A | 0x003B..=0x0040 | 0x005B..=0x0060 | 0x007B..=0x007E => {
            BidiClass::ON
        }
        0x0023..=0x0025 => BidiClass::ET, // # $ %
        0x002B | 0x002D => BidiClass::ES, // + -
        0x002C | 0x002E | 0x002F | 0x003A => BidiClass::CS, // , . / :
        0x0030..=0x0039 => BidiClass::EN, // 0..9
        0x0041..=0x005A | 0x0061..=0x007A => BidiClass::L,
        0x007F..=0x0084 | 0x0086..=0x009F | 0x00AD => BidiClass::BN,
        0x0085 => BidiClass::B, // NEL

        // Latin-1 Supplement & Extensions
        0x00A0 => BidiClass::CS, // NBSP
        0x00A1 | 0x00A6..=0x00A9 | 0x00AB..=0x00AC | 0x00AE..=0x00AF | 0x00B4 | 0x00B6..=0x00B8 | 0x00BB..=0x00BF | 0x00D7 | 0x00F7 => {
            BidiClass::ON
        }
        0x00A2..=0x00A5 | 0x00B0..=0x00B1 => BidiClass::ET,
        0x00B2..=0x00B3 | 0x00B9 => BidiClass::EN,
        0x00AA | 0x00B5 | 0x00BA | 0x00C0..=0x00D6 | 0x00D8..=0x00F6 | 0x00F8..=0x02B8 => {
            BidiClass::L
        }
        0x02B9..=0x02C1 | 0x02C6..=0x02D1 | 0x02E0..=0x02E4 | 0x02EC | 0x02EE => BidiClass::L,
        0x02C2..=0x02C5 | 0x02D2..=0x02DF | 0x02E5..=0x02EB | 0x02ED | 0x02EF..=0x02FF => {
            BidiClass::ON
        }
        // Combining Diacritical Marks
        0x0300..=0x036F => BidiClass::NSM,
        // Greek & Coptic
        0x0370..=0x0373 | 0x0376..=0x0377 | 0x037A..=0x037D | 0x037F | 0x0386 | 0x0388..=0x03F5 | 0x03F7..=0x03FF => {
            BidiClass::L
        }
        0x0374..=0x0375 | 0x037E | 0x0384..=0x0385 | 0x0387 | 0x03F6 => BidiClass::ON,
        // Cyrillic, Armenian
        0x0400..=0x0482 | 0x048A..=0x0589 | 0x058B..=0x058C => {
            if cp == 0x0482 || cp == 0x058A {
                BidiClass::ON
            } else {
                BidiClass::L
            }
        }
        0x0483..=0x0489 => BidiClass::NSM,
        0x058A | 0x058D..=0x058E => BidiClass::ON,
        0x058F => BidiClass::ET, // Armenian Dram sign

        // Hebrew Block (U+0590..=U+05FF)
        0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7 => BidiClass::NSM,
        0x05BE | 0x05C0 | 0x05C3 | 0x05C6 | 0x05D0..=0x05F4 => BidiClass::R,

        // Arabic Block (U+0600..=U+06FF)
        0x0600..=0x0605 => BidiClass::AN, // Arabic number signs / Samvat
        0x0606..=0x0607 | 0x060E..=0x060F | 0x06DE | 0x06E9 => BidiClass::ON,
        0x0608 | 0x060B | 0x060D | 0x061B | 0x061D..=0x064A | 0x066D..=0x066F | 0x0671..=0x06D5 | 0x06E5..=0x06E6 | 0x06EE..=0x06EF | 0x06FA..=0x06FF => {
            BidiClass::AL
        }
        0x0609..=0x060A | 0x066A => BidiClass::ET, // Arabic-Indic per mille/percent
        0x060C => BidiClass::CS,                    // Arabic comma
        0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x06E7..=0x06E8 | 0x06EA..=0x06ED => {
            BidiClass::NSM
        }
        0x0660..=0x0669 | 0x066B..=0x066C | 0x06DD => BidiClass::AN,
        0x06F0..=0x06F9 => BidiClass::EN, // Extended Arabic-Indic digits (Persian/Urdu)

        // Syriac (U+0700..=U+074F)
        0x0700..=0x070D | 0x0710 | 0x0712..=0x072F | 0x074D..=0x074F => BidiClass::AL,
        0x0711 | 0x0730..=0x074A => BidiClass::NSM,

        // Arabic Supplement (U+0750..=U+077F)
        0x0750..=0x077F => BidiClass::AL,

        // Thaana (U+0780..=U+07BF)
        0x0780..=0x07A5 | 0x07B1 => BidiClass::AL,
        0x07A6..=0x07B0 => BidiClass::NSM,

        // N'Ko (U+07C0..=U+07FF)
        0x07C0..=0x07EA | 0x07F4..=0x07F5 | 0x07FA | 0x07FE..=0x07FF => BidiClass::R,
        0x07EB..=0x07F3 | 0x07FD => BidiClass::NSM,
        0x07F6..=0x07F9 => BidiClass::ON,

        // Samaritan (U+0800..=U+083F) & Mandaic (U+0840..=U+085F)
        0x0800..=0x0815 | 0x081A | 0x0824 | 0x0828 | 0x0830..=0x083E => BidiClass::R,
        0x0816..=0x0819 | 0x081B..=0x0823 | 0x0825..=0x0827 | 0x0829..=0x082D => BidiClass::NSM,
        0x0840..=0x0858 | 0x085E => BidiClass::R,
        0x0859..=0x085B => BidiClass::NSM,

        // Arabic Extended-B & Extended-A (U+0870..=U+08FF)
        0x0870..=0x088E | 0x08A0..=0x08C9 => BidiClass::AL,
        0x0890..=0x0891 | 0x08E2 => BidiClass::AN,
        0x0898..=0x089F | 0x08CA..=0x08E1 | 0x08E3..=0x08FF => BidiClass::NSM,

        // Indic / Brahmic scripts (marks are NSM, letters/vowels/digits are L)
        0x0900..=0x0902 | 0x093A | 0x093C | 0x0941..=0x0948 | 0x094D | 0x0951..=0x0957 | 0x0962..=0x0963 => {
            BidiClass::NSM
        }
        0x0981 | 0x09BC | 0x09C1..=0x09C4 | 0x09CD | 0x09E2..=0x09E3 | 0x09FE => BidiClass::NSM,
        0x09F2..=0x09F3 | 0x09FB => BidiClass::ET, // Bengali Rupee marks
        0x0A01..=0x0A02 | 0x0A3C | 0x0A41..=0x0A51 | 0x0A70..=0x0A71 | 0x0A75 => BidiClass::NSM,
        0x0A81..=0x0A82 | 0x0ABC | 0x0AC1..=0x0AC8 | 0x0ACD | 0x0AE2..=0x0AE3 | 0x0AFA..=0x0AFF => {
            BidiClass::NSM
        }
        0x0AF1 => BidiClass::ET, // Gujarati Rupee sign
        0x0B01 | 0x0B3C | 0x0B3F | 0x0B41..=0x0B44 | 0x0B4D | 0x0B55..=0x0B56 | 0x0B62..=0x0B63 => {
            BidiClass::NSM
        }
        0x0B82 | 0x0BC0 | 0x0BCD => BidiClass::NSM,
        0x0BF3..=0x0BF8 | 0x0BFA => BidiClass::ON,
        0x0BF9 => BidiClass::ET, // Tamil Rupee sign
        0x0C00 | 0x0C04 | 0x0C3C | 0x0C3E..=0x0C40 | 0x0C46..=0x0C56 | 0x0C62..=0x0C63 => {
            BidiClass::NSM
        }
        0x0C78..=0x0C7E => BidiClass::ON,
        0x0C81 | 0x0CBC | 0x0CBF | 0x0CC6 | 0x0CCC..=0x0CCD | 0x0CE2..=0x0CE3 => BidiClass::NSM,
        0x0D00..=0x0D01 | 0x0D3B..=0x0D3C | 0x0D41..=0x0D44 | 0x0D4D | 0x0D62..=0x0D63 => {
            BidiClass::NSM
        }

        // Thai / Lao / Tibetan / Myanmar
        0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E => BidiClass::NSM,
        0x0E3F => BidiClass::ET, // Thai Baht
        0x0EB1 | 0x0EB4..=0x0EBC | 0x0EC8..=0x0ECE => BidiClass::NSM,
        0x0F18..=0x0F19 | 0x0F35 | 0x0F37 | 0x0F39 | 0x0F71..=0x0F7E | 0x0F80..=0x0F84 | 0x0F86..=0x0F87 | 0x0F8D..=0x0FBC | 0x0FC6 => {
            BidiClass::NSM
        }
        0x0F3A..=0x0F3D => BidiClass::ON,
        0x102D..=0x1030 | 0x1032..=0x1037 | 0x1039..=0x103A | 0x103D..=0x103E | 0x1058..=0x1059 | 0x105E..=0x1060 | 0x1071..=0x1074 | 0x1082 | 0x1085..=0x1086 | 0x108D | 0x109D => {
            BidiClass::NSM
        }

        // Khmer & Mongolian & General Punctuation
        0x1680 => BidiClass::WS,
        0x169B..=0x169C => BidiClass::ON,
        0x17B4..=0x17B5 | 0x17B7..=0x17BD | 0x17C6 | 0x17C9..=0x17D3 | 0x17DD => BidiClass::NSM,
        0x17DB => BidiClass::ET,
        0x1800..=0x180A => BidiClass::ON,
        0x180B..=0x180D | 0x180F | 0x1885..=0x1886 | 0x18A9 => BidiClass::NSM,
        0x180E => BidiClass::BN,

        // General Punctuation (U+2000..=U+206F)
        0x2000..=0x200A => BidiClass::WS,
        0x200B..=0x200D | 0x2060..=0x2064 | 0x206A..=0x206F => BidiClass::BN,
        0x2010..=0x2027 | 0x2035..=0x2043 | 0x2045..=0x205E => BidiClass::ON,
        0x2028 => BidiClass::WS, // Line Separator
        0x2029 => BidiClass::B,  // Paragraph Separator
        0x202F => BidiClass::CS, // Narrow NBSP
        0x2030..=0x2034 => BidiClass::ET, // Per mille, per ten thousand, prime
        0x2044 => BidiClass::CS, // Fraction slash
        0x205F => BidiClass::WS,

        // Superscripts/Subscripts & Currency Symbols
        0x2070 | 0x2074..=0x2079 | 0x2080..=0x2089 => BidiClass::EN,
        0x207A..=0x207B | 0x208A..=0x208B => BidiClass::ES,
        0x207C..=0x207E | 0x208C..=0x208E => BidiClass::ON,
        0x20A0..=0x20CF => BidiClass::ET, // Currency symbols (€, ₹, ₿, etc.)
        0x20D0..=0x20FF => BidiClass::NSM,

        // Letterlike, Number Forms, Arrows, Math Operators, Misc Technical
        0x2100..=0x2101 | 0x2103..=0x2106 | 0x2108..=0x2109 | 0x2114 | 0x2116..=0x2118 | 0x211E..=0x2123 | 0x2125 | 0x2127 | 0x2129 | 0x212E | 0x213A..=0x213B | 0x2140..=0x2144 | 0x214A..=0x214D => {
            BidiClass::ON
        }
        0x2190..=0x2211 | 0x2214..=0x245F => BidiClass::ON,
        0x2212..=0x2213 => BidiClass::ES, // Minus sign, minus-or-plus
        0x2460..=0x249B | 0x24EA..=0x24FF => BidiClass::EN, // Circled digits/numbers
        0x249C..=0x24E9 => BidiClass::L,  // Parenthesized/circled Latin
        0x2500..=0x2BFF => BidiClass::ON, // Box drawing, shapes, dingbats, symbols

        // CJK Symbols, Ideographs, Kana, Hangul
        0x3000 => BidiClass::WS,
        0x3001..=0x3004 | 0x3008..=0x3020 | 0x3030 | 0x3036..=0x3037 | 0x303E..=0x303F => {
            BidiClass::ON
        }
        0x302A..=0x302D | 0x3099..=0x309A => BidiClass::NSM,
        0x309B..=0x309C | 0x30A0 | 0x30FB => BidiClass::ON,
        0x3005..=0x3007 | 0x3021..=0x3029 | 0x3031..=0x3035 | 0x3038..=0x303D | 0x3040..=0x3098 | 0x309D..=0x309F | 0x30A1..=0x30FA | 0x30FC..=0x30FF => {
            BidiClass::L
        }
        0x3200..=0x321E | 0x3220..=0x324F | 0x3260..=0x327B | 0x3280..=0x32B0 | 0x32D0..=0x3376 | 0x3380..=0x33DF => {
            BidiClass::L
        }
        0x3250..=0x325F | 0x327C..=0x327F | 0x32B1..=0x32CF | 0x3377..=0x337A | 0x33E0..=0x33FF => {
            BidiClass::ON
        }

        // Arabic Presentation Forms-A (U+FB50..=U+FDFF) & Hebrew Presentation Forms (U+FB1D..=U+FB4F)
        0xFB1D | 0xFB1F..=0xFB28 | 0xFB2A..=0xFB4F => BidiClass::R,
        0xFB1E => BidiClass::NSM,
        0xFB29 => BidiClass::ES, // Hebrew Alternative Plus Sign
        0xFB50..=0xFD3D | 0xFD50..=0xFDFD => BidiClass::AL,
        0xFD3E..=0xFD4F | 0xFDFE..=0xFDFF => BidiClass::ON,

        // Variation Selectors & Combining Half Marks
        0xFE00..=0xFE0F | 0xFE20..=0xFE2F => BidiClass::NSM,
        0xFE10..=0xFE19 | 0xFE30..=0xFE52 | 0xFE54..=0xFE66 | 0xFE68..=0xFE6B => {
            if cp == 0xFE50 || cp == 0xFE52 || cp == 0xFE55 {
                BidiClass::CS
            } else if cp == 0xFE62 || cp == 0xFE63 {
                BidiClass::ES
            } else if cp == 0xFE5F || cp == 0xFE6A {
                BidiClass::ET
            } else {
                BidiClass::ON
            }
        }
        // Arabic Presentation Forms-B (U+FE70..=U+FEFF)
        0xFE70..=0xFEFC => BidiClass::AL,
        0xFEFF => BidiClass::BN, // BOM / ZWNBSP

        // Halfwidth and Fullwidth Forms (U+FF00..=U+FFEF)
        0xFF03..=0xFF05 => BidiClass::ET,
        0xFF0B | 0xFF0D => BidiClass::ES,
        0xFF0C | 0xFF0E | 0xFF0F | 0xFF1A => BidiClass::CS,
        0xFF10..=0xFF19 => BidiClass::EN,
        0xFF21..=0xFF3A | 0xFF41..=0xFF5A | 0xFF66..=0xFFDC => BidiClass::L,
        0xFFE0..=0xFFE1 | 0xFFE5..=0xFFE6 => BidiClass::ET,
        0xFF01..=0xFF02 | 0xFF06..=0xFF0A | 0xFF1B..=0xFF20 | 0xFF3B..=0xFF40 | 0xFF5B..=0xFF65 | 0xFFE2..=0xFFE4 | 0xFFE8..=0xFFEE => {
            BidiClass::ON
        }
        0xFFF9..=0xFFFD => BidiClass::ON,

        // Supplementary Multilingual Plane RTL scripts & Emoji
        0x10800..=0x10FFF => BidiClass::R, // Cypriot, Phoenician, Lydian, Imperial Aramaic, Kharoshthi, etc.
        0x1E800..=0x1E8CF | 0x1E900..=0x1E943 | 0x1E94B | 0x1E950..=0x1E959 => BidiClass::R, // Mende Kikakui, Adlam
        0x1E944..=0x1E94A => BidiClass::NSM,
        0x1EC70..=0x1ECBF | 0x1ED00..=0x1ED4F => BidiClass::AL, // Indic/Ottoman Siyaq numbers
        0x1EE00..=0x1EEFF => BidiClass::AL, // Arabic Mathematical Alphabetic Symbols
        0x1D167..=0x1D169 | 0x1D17B..=0x1D182 | 0x1D185..=0x1D18B | 0x1D1AA..=0x1D1AD => {
            BidiClass::NSM
        }
        0x1D7CE..=0x1D7FF => BidiClass::EN, // Mathematical bold/italic/etc digits
        0x1F100..=0x1F10C => BidiClass::EN,
        0x1F000..=0x1FAFF => BidiClass::ON, // Mahjong, Domino, Playing Cards, Emoji blocks
        0xE0001 | 0xE0020..=0xE007F => BidiClass::BN, // Tag characters
        0xE0100..=0xE01EF => BidiClass::NSM, // Variation Selectors Supplement

        // Default strong LTR (Latin, Indic, CJK Unified Ideographs, Hangul, etc.)
        _ => BidiClass::L,
    }
}

/// Canonical bracket equivalence per UAX #9 (`U+2329`/`U+3008` and `U+232A`/`U+3009`).
#[inline]
pub fn canonical_bracket(c: char) -> char {
    match c {
        '\u{2329}' => '\u{3008}',
        '\u{232A}' => '\u{3009}',
        _ => c,
    }
}

/// Paired bracket classification from Unicode `BidiBrackets.txt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BidiPairedBracketType {
    /// Character is not a paired bracket (`n`).
    None,
    /// Opening paired bracket (`o`) with its corresponding closing bracket.
    Open(char),
    /// Closing paired bracket (`c`) with its corresponding opening bracket.
    Close(char),
}

/// Looks up the UAX #9 paired bracket property (`BidiBrackets.txt`) for `c`.
pub fn bidi_paired_bracket(c: char) -> BidiPairedBracketType {
    match c {
        '(' => BidiPairedBracketType::Open(')'),
        ')' => BidiPairedBracketType::Close('('),
        '[' => BidiPairedBracketType::Open(']'),
        ']' => BidiPairedBracketType::Close('['),
        '{' => BidiPairedBracketType::Open('}'),
        '}' => BidiPairedBracketType::Close('{'),
        '\u{0F3A}' => BidiPairedBracketType::Open('\u{0F3B}'),
        '\u{0F3B}' => BidiPairedBracketType::Close('\u{0F3A}'),
        '\u{0F3C}' => BidiPairedBracketType::Open('\u{0F3D}'),
        '\u{0F3D}' => BidiPairedBracketType::Close('\u{0F3C}'),
        '\u{169B}' => BidiPairedBracketType::Open('\u{169C}'),
        '\u{169C}' => BidiPairedBracketType::Close('\u{169B}'),
        '\u{2045}' => BidiPairedBracketType::Open('\u{2046}'),
        '\u{2046}' => BidiPairedBracketType::Close('\u{2045}'),
        '\u{207D}' => BidiPairedBracketType::Open('\u{207E}'),
        '\u{207E}' => BidiPairedBracketType::Close('\u{207D}'),
        '\u{208D}' => BidiPairedBracketType::Open('\u{208E}'),
        '\u{208E}' => BidiPairedBracketType::Close('\u{208D}'),
        '\u{2308}' => BidiPairedBracketType::Open('\u{2309}'),
        '\u{2309}' => BidiPairedBracketType::Close('\u{2308}'),
        '\u{230A}' => BidiPairedBracketType::Open('\u{230B}'),
        '\u{230B}' => BidiPairedBracketType::Close('\u{230A}'),
        '\u{2329}' => BidiPairedBracketType::Open('\u{232A}'),
        '\u{232A}' => BidiPairedBracketType::Close('\u{2329}'),
        '\u{2768}' => BidiPairedBracketType::Open('\u{2769}'),
        '\u{2769}' => BidiPairedBracketType::Close('\u{2768}'),
        '\u{276A}' => BidiPairedBracketType::Open('\u{276B}'),
        '\u{276B}' => BidiPairedBracketType::Close('\u{276A}'),
        '\u{276C}' => BidiPairedBracketType::Open('\u{276D}'),
        '\u{276D}' => BidiPairedBracketType::Close('\u{276C}'),
        '\u{276E}' => BidiPairedBracketType::Open('\u{276F}'),
        '\u{276F}' => BidiPairedBracketType::Close('\u{276E}'),
        '\u{2770}' => BidiPairedBracketType::Open('\u{2771}'),
        '\u{2771}' => BidiPairedBracketType::Close('\u{2770}'),
        '\u{2772}' => BidiPairedBracketType::Open('\u{2773}'),
        '\u{2773}' => BidiPairedBracketType::Close('\u{2772}'),
        '\u{2774}' => BidiPairedBracketType::Open('\u{2775}'),
        '\u{2775}' => BidiPairedBracketType::Close('\u{2774}'),
        '\u{27C5}' => BidiPairedBracketType::Open('\u{27C6}'),
        '\u{27C6}' => BidiPairedBracketType::Close('\u{27C5}'),
        '\u{27E6}' => BidiPairedBracketType::Open('\u{27E7}'),
        '\u{27E7}' => BidiPairedBracketType::Close('\u{27E6}'),
        '\u{27E8}' => BidiPairedBracketType::Open('\u{27E9}'),
        '\u{27E9}' => BidiPairedBracketType::Close('\u{27E8}'),
        '\u{27EA}' => BidiPairedBracketType::Open('\u{27EB}'),
        '\u{27EB}' => BidiPairedBracketType::Close('\u{27EA}'),
        '\u{27EC}' => BidiPairedBracketType::Open('\u{27ED}'),
        '\u{27ED}' => BidiPairedBracketType::Close('\u{27EC}'),
        '\u{27EE}' => BidiPairedBracketType::Open('\u{27EF}'),
        '\u{27EF}' => BidiPairedBracketType::Close('\u{27EE}'),
        '\u{2983}' => BidiPairedBracketType::Open('\u{2984}'),
        '\u{2984}' => BidiPairedBracketType::Close('\u{2983}'),
        '\u{2985}' => BidiPairedBracketType::Open('\u{2986}'),
        '\u{2986}' => BidiPairedBracketType::Close('\u{2985}'),
        '\u{2987}' => BidiPairedBracketType::Open('\u{2988}'),
        '\u{2988}' => BidiPairedBracketType::Close('\u{2987}'),
        '\u{2989}' => BidiPairedBracketType::Open('\u{298A}'),
        '\u{298A}' => BidiPairedBracketType::Close('\u{2989}'),
        '\u{298B}' => BidiPairedBracketType::Open('\u{298C}'),
        '\u{298C}' => BidiPairedBracketType::Close('\u{298B}'),
        '\u{298D}' => BidiPairedBracketType::Open('\u{2990}'),
        '\u{2990}' => BidiPairedBracketType::Close('\u{298D}'),
        '\u{298F}' => BidiPairedBracketType::Open('\u{298E}'),
        '\u{298E}' => BidiPairedBracketType::Close('\u{298F}'),
        '\u{2991}' => BidiPairedBracketType::Open('\u{2992}'),
        '\u{2992}' => BidiPairedBracketType::Close('\u{2991}'),
        '\u{2993}' => BidiPairedBracketType::Open('\u{2994}'),
        '\u{2994}' => BidiPairedBracketType::Close('\u{2993}'),
        '\u{2995}' => BidiPairedBracketType::Open('\u{2996}'),
        '\u{2996}' => BidiPairedBracketType::Close('\u{2995}'),
        '\u{2997}' => BidiPairedBracketType::Open('\u{2998}'),
        '\u{2998}' => BidiPairedBracketType::Close('\u{2997}'),
        '\u{29D8}' => BidiPairedBracketType::Open('\u{29D9}'),
        '\u{29D9}' => BidiPairedBracketType::Close('\u{29D8}'),
        '\u{29DA}' => BidiPairedBracketType::Open('\u{29DB}'),
        '\u{29DB}' => BidiPairedBracketType::Close('\u{29DA}'),
        '\u{29FC}' => BidiPairedBracketType::Open('\u{29FD}'),
        '\u{29FD}' => BidiPairedBracketType::Close('\u{29FC}'),
        '\u{2E22}' => BidiPairedBracketType::Open('\u{2E23}'),
        '\u{2E23}' => BidiPairedBracketType::Close('\u{2E22}'),
        '\u{2E24}' => BidiPairedBracketType::Open('\u{2E25}'),
        '\u{2E25}' => BidiPairedBracketType::Close('\u{2E24}'),
        '\u{2E26}' => BidiPairedBracketType::Open('\u{2E27}'),
        '\u{2E27}' => BidiPairedBracketType::Close('\u{2E26}'),
        '\u{2E28}' => BidiPairedBracketType::Open('\u{2E29}'),
        '\u{2E29}' => BidiPairedBracketType::Close('\u{2E28}'),
        '\u{3008}' => BidiPairedBracketType::Open('\u{3009}'),
        '\u{3009}' => BidiPairedBracketType::Close('\u{3008}'),
        '\u{300A}' => BidiPairedBracketType::Open('\u{300B}'),
        '\u{300B}' => BidiPairedBracketType::Close('\u{300A}'),
        '\u{300C}' => BidiPairedBracketType::Open('\u{300D}'),
        '\u{300D}' => BidiPairedBracketType::Close('\u{300C}'),
        '\u{300E}' => BidiPairedBracketType::Open('\u{300F}'),
        '\u{300F}' => BidiPairedBracketType::Close('\u{300E}'),
        '\u{3010}' => BidiPairedBracketType::Open('\u{3011}'),
        '\u{3011}' => BidiPairedBracketType::Close('\u{3010}'),
        '\u{3014}' => BidiPairedBracketType::Open('\u{3015}'),
        '\u{3015}' => BidiPairedBracketType::Close('\u{3014}'),
        '\u{3016}' => BidiPairedBracketType::Open('\u{3017}'),
        '\u{3017}' => BidiPairedBracketType::Close('\u{3016}'),
        '\u{3018}' => BidiPairedBracketType::Open('\u{3019}'),
        '\u{3019}' => BidiPairedBracketType::Close('\u{3018}'),
        '\u{301A}' => BidiPairedBracketType::Open('\u{301B}'),
        '\u{301B}' => BidiPairedBracketType::Close('\u{301A}'),
        '\u{FE59}' => BidiPairedBracketType::Open('\u{FE5A}'),
        '\u{FE5A}' => BidiPairedBracketType::Close('\u{FE59}'),
        '\u{FE5B}' => BidiPairedBracketType::Open('\u{FE5C}'),
        '\u{FE5C}' => BidiPairedBracketType::Close('\u{FE5B}'),
        '\u{FE5D}' => BidiPairedBracketType::Open('\u{FE5E}'),
        '\u{FE5E}' => BidiPairedBracketType::Close('\u{FE5D}'),
        '\u{FF08}' => BidiPairedBracketType::Open('\u{FF09}'),
        '\u{FF09}' => BidiPairedBracketType::Close('\u{FF08}'),
        '\u{FF3B}' => BidiPairedBracketType::Open('\u{FF3D}'),
        '\u{FF3D}' => BidiPairedBracketType::Close('\u{FF3B}'),
        '\u{FF5B}' => BidiPairedBracketType::Open('\u{FF5D}'),
        '\u{FF5D}' => BidiPairedBracketType::Close('\u{FF5B}'),
        '\u{FF5F}' => BidiPairedBracketType::Open('\u{FF60}'),
        '\u{FF60}' => BidiPairedBracketType::Close('\u{FF5F}'),
        '\u{FF62}' => BidiPairedBracketType::Open('\u{FF63}'),
        '\u{FF63}' => BidiPairedBracketType::Close('\u{FF62}'),
        _ => BidiPairedBracketType::None,
    }
}

/// Returns the mirrored glyph for `c` when rendered in an odd (RTL) Bidi level (UAX #9 `L4`).
pub fn bidi_mirror_glyph(c: char) -> Option<char> {
    match bidi_paired_bracket(c) {
        BidiPairedBracketType::Open(pair) | BidiPairedBracketType::Close(pair) => {
            return Some(pair);
        }
        BidiPairedBracketType::None => {}
    }
    match c {
        '<' => Some('>'),
        '>' => Some('<'),
        '\u{00AB}' => Some('\u{00BB}'), // « »
        '\u{00BB}' => Some('\u{00AB}'),
        '\u{2039}' => Some('\u{203A}'), // ‹ ›
        '\u{203A}' => Some('\u{2039}'),
        '\u{2208}' => Some('\u{220B}'), // ∈ ∋
        '\u{220B}' => Some('\u{2208}'),
        '\u{2209}' => Some('\u{220C}'), // ∉ ∌
        '\u{220C}' => Some('\u{2209}'),
        '\u{220A}' => Some('\u{220D}'),
        '\u{220D}' => Some('\u{220A}'),
        '\u{2215}' => Some('\u{29F5}'), // ∕ ⧵
        '\u{29F5}' => Some('\u{2215}'),
        '\u{223C}' => Some('\u{223D}'), // ∼ ∽
        '\u{223D}' => Some('\u{223C}'),
        '\u{2243}' => Some('\u{22CD}'), // ≃ ⋍
        '\u{22CD}' => Some('\u{2243}'),
        '\u{2252}' => Some('\u{2253}'), // ≒ ≓
        '\u{2253}' => Some('\u{2252}'),
        '\u{2254}' => Some('\u{2255}'), // ≔ ≕
        '\u{2255}' => Some('\u{2254}'),
        '\u{2264}' => Some('\u{2265}'), // ≤ ≥
        '\u{2265}' => Some('\u{2264}'),
        '\u{2266}' => Some('\u{2267}'), // ≦ ≧
        '\u{2267}' => Some('\u{2266}'),
        '\u{2268}' => Some('\u{2269}'), // ≨ ≩
        '\u{2269}' => Some('\u{2268}'),
        '\u{226A}' => Some('\u{226B}'), // ≪ ≫
        '\u{226B}' => Some('\u{226A}'),
        '\u{226E}' => Some('\u{226F}'), // ≮ ≯
        '\u{226F}' => Some('\u{226E}'),
        '\u{2270}' => Some('\u{2271}'), // ≰ ≱
        '\u{2271}' => Some('\u{2270}'),
        '\u{2272}' => Some('\u{2273}'), // ≲ ≳
        '\u{2273}' => Some('\u{2272}'),
        '\u{2274}' => Some('\u{2275}'), // ≴ ≵
        '\u{2275}' => Some('\u{2274}'),
        '\u{2276}' => Some('\u{2277}'), // ≶ ≷
        '\u{2277}' => Some('\u{2276}'),
        '\u{2278}' => Some('\u{2279}'), // ≸ ≹
        '\u{2279}' => Some('\u{2278}'),
        '\u{227A}' => Some('\u{227B}'), // ≺ ≻
        '\u{227B}' => Some('\u{227A}'),
        '\u{227C}' => Some('\u{227D}'), // ≼ ≽
        '\u{227D}' => Some('\u{227C}'),
        '\u{227E}' => Some('\u{227F}'), // ≾ ≿
        '\u{227F}' => Some('\u{227E}'),
        '\u{2280}' => Some('\u{2281}'), // ⊀ ⊁
        '\u{2281}' => Some('\u{2280}'),
        '\u{2282}' => Some('\u{2283}'), // ⊂ ⊃
        '\u{2283}' => Some('\u{2282}'),
        '\u{2284}' => Some('\u{2285}'), // ⊄ ⊅
        '\u{2285}' => Some('\u{2284}'),
        '\u{2286}' => Some('\u{2287}'), // ⊆ ⊇
        '\u{2287}' => Some('\u{2286}'),
        '\u{2288}' => Some('\u{2289}'), // ⊈ ⊉
        '\u{2289}' => Some('\u{2288}'),
        '\u{228A}' => Some('\u{228B}'), // ⊊ ⊋
        '\u{228B}' => Some('\u{228A}'),
        '\u{228F}' => Some('\u{2290}'), // ⊏ ⊐
        '\u{2290}' => Some('\u{228F}'),
        '\u{2291}' => Some('\u{2292}'), // ⊑ ⊒
        '\u{2292}' => Some('\u{2291}'),
        '\u{22A2}' => Some('\u{22A3}'), // ⊢ ⊣
        '\u{22A3}' => Some('\u{22A2}'),
        '\u{22A6}' => Some('\u{2ADE}'),
        '\u{2ADE}' => Some('\u{22A6}'),
        '\u{22A8}' => Some('\u{2AE4}'),
        '\u{2AE4}' => Some('\u{22A8}'),
        '\u{22B0}' => Some('\u{22B1}'),
        '\u{22B1}' => Some('\u{22B0}'),
        '\u{22B2}' => Some('\u{22B3}'),
        '\u{22B3}' => Some('\u{22B2}'),
        '\u{22B4}' => Some('\u{22B5}'),
        '\u{22B5}' => Some('\u{22B4}'),
        '\u{22B6}' => Some('\u{22B7}'),
        '\u{22B7}' => Some('\u{22B6}'),
        '\u{22C9}' => Some('\u{22CA}'), // ⋉ ⋊
        '\u{22CA}' => Some('\u{22C9}'),
        '\u{22CB}' => Some('\u{22CC}'), // ⋋ ⋌
        '\u{22CC}' => Some('\u{22CB}'),
        '\u{22D0}' => Some('\u{22D1}'), // ⋐ ⋑
        '\u{22D1}' => Some('\u{22D0}'),
        '\u{22D6}' => Some('\u{22D7}'), // ⋖ ⋗
        '\u{22D7}' => Some('\u{22D6}'),
        '\u{22D8}' => Some('\u{22D9}'), // ⋘ ⋙
        '\u{22D9}' => Some('\u{22D8}'),
        '\u{22DA}' => Some('\u{22DB}'), // ⋚ ⋛
        '\u{22DB}' => Some('\u{22DA}'),
        '\u{22DC}' => Some('\u{22DD}'), // ⋜ ⋝
        '\u{22DD}' => Some('\u{22DC}'),
        '\u{22DE}' => Some('\u{22DF}'), // ⋞ ⋟
        '\u{22DF}' => Some('\u{22DE}'),
        '\u{22E0}' => Some('\u{22E1}'),
        '\u{22E1}' => Some('\u{22E0}'),
        '\u{22E2}' => Some('\u{22E3}'),
        '\u{22E3}' => Some('\u{22E2}'),
        '\u{22E4}' => Some('\u{22E5}'),
        '\u{22E5}' => Some('\u{22E4}'),
        '\u{22E6}' => Some('\u{22E7}'),
        '\u{22E7}' => Some('\u{22E6}'),
        '\u{22E8}' => Some('\u{22E9}'),
        '\u{22E9}' => Some('\u{22E8}'),
        '\u{22EA}' => Some('\u{22EB}'),
        '\u{22EB}' => Some('\u{22EA}'),
        '\u{22EC}' => Some('\u{22ED}'),
        '\u{22ED}' => Some('\u{22EC}'),
        '\u{22F0}' => Some('\u{22F1}'),
        '\u{22F1}' => Some('\u{22F0}'),
        '\u{27C3}' => Some('\u{27C4}'),
        '\u{27C4}' => Some('\u{27C3}'),
        '\u{27D5}' => Some('\u{27D6}'),
        '\u{27D6}' => Some('\u{27D5}'),
        '\u{27DD}' => Some('\u{27DE}'),
        '\u{27DE}' => Some('\u{27DD}'),
        '\u{29B8}' => Some('\u{2298}'),
        '\u{2298}' => Some('\u{29B8}'),
        '\u{29C0}' => Some('\u{29C1}'),
        '\u{29C1}' => Some('\u{29C0}'),
        '\u{29E3}' => Some('\u{29E5}'),
        '\u{29E5}' => Some('\u{29E3}'),
        '\u{2A79}' => Some('\u{2A7A}'),
        '\u{2A7A}' => Some('\u{2A79}'),
        '\u{2A7D}' => Some('\u{2A7E}'),
        '\u{2A7E}' => Some('\u{2A7D}'),
        '\u{2AA1}' => Some('\u{2AA2}'),
        '\u{2AA2}' => Some('\u{2AA1}'),
        '\u{2AAF}' => Some('\u{2AB0}'),
        '\u{2AB0}' => Some('\u{2AAF}'),
        '\u{FF1C}' => Some('\u{FF1E}'),
        '\u{FF1E}' => Some('\u{FF1C}'),
        _ => None,
    }
}

/// A matched pair of brackets inside an isolating run sequence (indices into the sequence).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BracketPair {
    /// Index of the opening bracket in the isolating run sequence.
    pub open_seq_idx: usize,
    /// Index of the closing bracket in the isolating run sequence.
    pub close_seq_idx: usize,
    /// Opening character.
    pub open_char: char,
    /// Closing character.
    pub close_char: char,
}

/// UAX #9 Paired Bracket Algorithm (BD14–BD16 & Rule N0) resolver.
#[derive(Debug, Clone, Default)]
pub struct BracketPairResolver {
    /// Stack limit override (defaults to [`BIDI_MAX_PAIRED_BRACKET_DEPTH`] = 63).
    pub max_depth: Option<usize>,
}

impl BracketPairResolver {
    /// Creates a new UAX #9 bracket pair resolver with the standard BD16 stack limit of 63.
    pub fn new() -> Self {
        Self {
            max_depth: Some(BIDI_MAX_PAIRED_BRACKET_DEPTH),
        }
    }

    /// Identifies paired brackets within an isolating run sequence per UAX #9 BD16.
    ///
    /// `seq_chars` holds `(char, current_bidi_class)` for each element of the sequence.
    /// Only characters whose current class is `BidiClass::ON` participate as brackets
    /// (since overridden or non-neutral brackets do not form pairs in N0).
    pub fn find_pairs(&self, seq_chars: &[(char, BidiClass)]) -> Vec<BracketPair> {
        let limit = self.max_depth.unwrap_or(BIDI_MAX_PAIRED_BRACKET_DEPTH);
        let mut stack: Vec<(usize, char)> = Vec::new();
        let mut pairs: Vec<BracketPair> = Vec::new();

        for (idx, &(ch, cls)) in seq_chars.iter().enumerate() {
            if cls != BidiClass::ON {
                continue;
            }
            match bidi_paired_bracket(ch) {
                BidiPairedBracketType::Open(expected_close) => {
                    if stack.len() >= limit {
                        // BD16: if stack overflows 63 entries, stop scanning the isolating run sequence.
                        break;
                    }
                    stack.push((idx, canonical_bracket(expected_close)));
                }
                BidiPairedBracketType::Close(_) => {
                    let canon_close = canonical_bracket(ch);
                    if let Some(pos) = stack
                        .iter()
                        .rposition(|&(_, expected)| expected == canon_close)
                    {
                        let (open_idx, _) = stack[pos];
                        stack.truncate(pos);
                        pairs.push(BracketPair {
                            open_seq_idx: open_idx,
                            close_seq_idx: idx,
                            open_char: seq_chars[open_idx].0,
                            close_char: ch,
                        });
                    }
                }
                BidiPairedBracketType::None => {}
            }
        }

        // BD16: sort pairs in ascending order of their opening bracket position.
        pairs.sort_by_key(|p| p.open_seq_idx);
        pairs
    }

    /// Resolves paired brackets inside an isolating run sequence per UAX #9 rule N0.
    ///
    /// `classes` contains the mutable working `BidiClass` vector after W1–W7,
    /// `original_classes` contains the pre-W1 classes (for NSM propagation),
    /// `chars` contains the corresponding characters in sequence order,
    /// `embedding_dir` is `e` (the embedding direction of the isolating run sequence),
    /// and `sos` is the start-of-sequence strong type.
    pub fn resolve_n0(
        &self,
        chars: &[char],
        classes: &mut [BidiClass],
        original_classes: &[BidiClass],
        embedding_dir: BidiDirection,
        sos: BidiClass,
    ) -> Vec<BracketPair> {
        let seq_input: Vec<(char, BidiClass)> =
            chars.iter().copied().zip(classes.iter().copied()).collect();
        let pairs = self.find_pairs(&seq_input);

        let e_class = match embedding_dir {
            BidiDirection::Ltr => BidiClass::L,
            BidiDirection::Rtl => BidiClass::R,
        };
        let o_class = match embedding_dir.opposite() {
            BidiDirection::Ltr => BidiClass::L,
            BidiDirection::Rtl => BidiClass::R,
        };

        for pair in &pairs {
            let mut found_e = false;
            let mut found_o = false;

            for &cls in &classes[(pair.open_seq_idx + 1)..pair.close_seq_idx] {
                if let Some(dir) = cls.strong_for_neutral() {
                    if dir == embedding_dir {
                        found_e = true;
                        break;
                    } else {
                        found_o = true;
                    }
                }
            }

            let resolved_class = if found_e {
                // N0b: strong type matching embedding direction inside pair -> set both to e.
                Some(e_class)
            } else if found_o {
                // N0c: opposite strong type inside pair -> scan backwards before opening bracket
                // up to sos for first strong type (L, R, AL, EN, AN).
                let mut context_dir = sos.strong_for_neutral().unwrap_or(embedding_dir);
                for &cls in classes[..pair.open_seq_idx].iter().rev() {
                    if let Some(dir) = cls.strong_for_neutral() {
                        context_dir = dir;
                        break;
                    }
                }
                if context_dir == embedding_dir.opposite() {
                    Some(o_class)
                } else {
                    Some(e_class)
                }
            } else {
                // N0d: no strong characters inside pair -> leave as ON for N1/N2.
                None
            };

            if let Some(target) = resolved_class {
                classes[pair.open_seq_idx] = target;
                classes[pair.close_seq_idx] = target;

                // Propagate to any NSMs originally attached immediately after either bracket.
                Self::propagate_following_nsm(pair.open_seq_idx, target, classes, original_classes);
                Self::propagate_following_nsm(
                    pair.close_seq_idx,
                    target,
                    classes,
                    original_classes,
                );
            }
        }

        pairs
    }

    fn propagate_following_nsm(
        bracket_idx: usize,
        target: BidiClass,
        classes: &mut [BidiClass],
        original_classes: &[BidiClass],
    ) {
        let mut j = bracket_idx + 1;
        while j < classes.len() && original_classes[j] == BidiClass::NSM {
            classes[j] = target;
            j += 1;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectionalOverride {
    Neutral,
    Ltr,
    Rtl,
}

#[derive(Debug, Clone, Copy)]
struct DirectionalStatus {
    level: u8,
    override_status: DirectionalOverride,
    isolate_status: bool,
}

/// Per-character resolved UAX #9 Bidi metadata in logical order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BidiCharInfo {
    /// Original character from input text.
    pub ch: char,
    /// Byte offset of this character in the input text.
    pub byte_offset: usize,
    /// Byte length of this character in UTF-8.
    pub byte_len: usize,
    /// Original Unicode Bidi class before resolution.
    pub original_class: BidiClass,
    /// Resolved Bidi class after W1–W7 and N0–N2.
    pub resolved_class: BidiClass,
    /// Resolved embedding level (`0..=125`, even = LTR, odd = RTL).
    pub level: u8,
    /// `true` if the character was removed by rule X9 (explicit formatting / BN).
    pub removed_by_x9: bool,
}

/// A contiguous visual run produced after UAX #9 level resolution and L2 reordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiRun {
    /// Byte range in the original input string (logical slice bounds).
    pub byte_start: usize,
    /// Exclusive byte end in the original input string.
    pub byte_end: usize,
    /// Character range in the paragraph's logical character array.
    pub char_start: usize,
    /// Exclusive character end in the paragraph's logical character array.
    pub char_end: usize,
    /// Resolved embedding level for this run.
    pub level: u8,
    /// Direction derived from `level`.
    pub direction: BidiDirection,
    /// Visual characters in display order (with L4 mirroring applied if `direction == Rtl`).
    pub visual_chars: Vec<BidiVisualChar>,
}

/// A single character positioned in visual order after UAX #9 L1–L4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BidiVisualChar {
    /// Logical index inside the paragraph.
    pub logical_char_idx: usize,
    /// Byte offset inside the source string.
    pub byte_offset: usize,
    /// Logical character.
    pub logical_char: char,
    /// Visual display character (mirrored if `is_mirrored` is `true`).
    pub visual_char: char,
    /// Resolved Bidi embedding level.
    pub level: u8,
    /// Whether UAX #9 L4 glyph mirroring changed the character.
    pub is_mirrored: bool,
}

/// Full UAX #9 analysis result for a single paragraph (delimited by `BidiClass::B`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiParagraph {
    /// Byte range of this paragraph in the original text (including trailing separator if any).
    pub byte_start: usize,
    /// Exclusive byte end of this paragraph.
    pub byte_end: usize,
    /// Paragraph base embedding level (`0` = LTR, `1` = RTL).
    pub base_level: u8,
    /// Paragraph base direction.
    pub base_direction: BidiDirection,
    /// Per-character resolved metadata in logical order.
    pub chars: Vec<BidiCharInfo>,
    /// Paired brackets resolved by rule N0 across the isolating run sequences.
    pub resolved_bracket_pairs: Vec<(usize, usize)>,
}

impl BidiParagraph {
    /// Returns the resolved embedding levels for every logical character in the paragraph.
    pub fn levels(&self) -> Vec<u8> {
        self.chars.iter().map(|c| c.level).collect()
    }
}

#[derive(Debug, Clone)]
struct IsolatingRunSequence {
    /// Indices into the paragraph's character vector.
    indices: Vec<usize>,
    level: u8,
    sos: BidiClass,
    eos: BidiClass,
}

/// Pure-Rust UAX #9 Unicode Bidirectional Algorithm analyzer.
#[derive(Debug, Clone, Default)]
pub struct BidiAnalyzer {
    /// Paired-bracket resolver used during step N0.
    pub bracket_resolver: BracketPairResolver,
}

impl BidiAnalyzer {
    /// Creates a new [`BidiAnalyzer`] with default UAX #9 limits.
    pub fn new() -> Self {
        Self {
            bracket_resolver: BracketPairResolver::new(),
        }
    }

    /// Analyzes the input `text`, splitting it into UAX #9 paragraphs (`P1`) and resolving
    /// all explicit/weak/neutral/implicit levels (`P2`–`I2`).
    pub fn analyze(&self, text: &str, base: ParagraphBaseDirection) -> Vec<BidiParagraph> {
        if text.is_empty() {
            return Vec::new();
        }

        let all_chars: Vec<(usize, usize, char, BidiClass)> = text
            .char_indices()
            .map(|(byte_off, ch)| (byte_off, ch.len_utf8(), ch, bidi_class(ch)))
            .collect();

        // P1: Split into paragraphs at BidiClass::B (treating \r\n as a single separator).
        let mut paragraphs = Vec::new();
        let mut p_start = 0usize;
        let mut i = 0usize;
        while i < all_chars.len() {
            let (_, _, ch, cls) = all_chars[i];
            if cls == BidiClass::B {
                let mut p_end = i + 1;
                if ch == '\r'
                    && p_end < all_chars.len()
                    && all_chars[p_end].2 == '\n'
                {
                    p_end += 1;
                }
                paragraphs.push(self.analyze_paragraph(&all_chars[p_start..p_end], base));
                p_start = p_end;
                i = p_end;
            } else {
                i += 1;
            }
        }
        if p_start < all_chars.len() {
            paragraphs.push(self.analyze_paragraph(&all_chars[p_start..], base));
        }

        paragraphs
    }

    /// Computes paragraph base embedding level via UAX #9 P2/P3 over a slice of `(char, BidiClass)`.
    pub fn detect_paragraph_level(&self, chars: &[(char, BidiClass)]) -> u8 {
        let mut isolate_depth = 0usize;
        for &(_, cls) in chars {
            if cls.is_isolate_initiator() {
                isolate_depth += 1;
                continue;
            }
            if cls == BidiClass::PDI {
                isolate_depth = isolate_depth.saturating_sub(1);
                continue;
            }
            if isolate_depth == 0
                && let Some(dir) = cls.strong_direction()
            {
                return dir.base_level();
            }
        }
        0
    }

    fn detect_slice_level(slice: &[(usize, usize, char, BidiClass)]) -> u8 {
        let mut isolate_depth = 0usize;
        for &(_, _, _, cls) in slice {
            if cls.is_isolate_initiator() {
                isolate_depth += 1;
                continue;
            }
            if cls == BidiClass::PDI {
                isolate_depth = isolate_depth.saturating_sub(1);
                continue;
            }
            if isolate_depth == 0
                && let Some(dir) = cls.strong_direction()
            {
                return dir.base_level();
            }
        }
        0
    }

    fn analyze_paragraph(
        &self,
        slice: &[(usize, usize, char, BidiClass)],
        base: ParagraphBaseDirection,
    ) -> BidiParagraph {
        let byte_start = slice.first().map_or(0, |x| x.0);
        let byte_end = slice.last().map_or(byte_start, |x| x.0 + x.1);

        // P2 & P3
        let base_level = match base {
            ParagraphBaseDirection::Ltr => 0,
            ParagraphBaseDirection::Rtl => 1,
            ParagraphBaseDirection::Auto => Self::detect_slice_level(slice),
        };

        let n = slice.len();
        let mut char_infos: Vec<BidiCharInfo> = slice
            .iter()
            .map(|&(boff, blen, ch, cls)| BidiCharInfo {
                ch,
                byte_offset: boff,
                byte_len: blen,
                original_class: cls,
                resolved_class: cls,
                level: base_level,
                removed_by_x9: cls.is_removed_by_x9(),
            })
            .collect();

        // Pre-match isolate initiator -> PDI pairs (BD9) for FSI & X10.
        let isolate_pairs = Self::match_isolates(slice);

        // X1..X8: Explicit levels and directional controls.
        let mut stack: Vec<DirectionalStatus> = vec![DirectionalStatus {
            level: base_level,
            override_status: DirectionalOverride::Neutral,
            isolate_status: false,
        }];
        let mut overflow_isolate_count: usize = 0;
        let mut overflow_embedding_count: usize = 0;
        let mut valid_isolate_count: usize = 0;

        for idx in 0..n {
            let orig = char_infos[idx].original_class;
            match orig {
                BidiClass::RLE | BidiClass::LRE | BidiClass::RLO | BidiClass::LRO => {
                    let is_rtl = matches!(orig, BidiClass::RLE | BidiClass::RLO);
                    let ovr = match orig {
                        BidiClass::RLO => DirectionalOverride::Rtl,
                        BidiClass::LRO => DirectionalOverride::Ltr,
                        _ => DirectionalOverride::Neutral,
                    };
                    let cur_level = stack.last().map_or(base_level, |s| s.level);
                    let next_level = if is_rtl {
                        Self::least_greater_odd(cur_level)
                    } else {
                        Self::least_greater_even(cur_level)
                    };
                    if next_level <= BIDI_MAX_DEPTH
                        && overflow_isolate_count == 0
                        && overflow_embedding_count == 0
                    {
                        stack.push(DirectionalStatus {
                            level: next_level,
                            override_status: ovr,
                            isolate_status: false,
                        });
                    } else if overflow_isolate_count == 0 {
                        overflow_embedding_count += 1;
                    }
                    char_infos[idx].level = cur_level;
                }
                BidiClass::RLI | BidiClass::LRI | BidiClass::FSI => {
                    let is_rtl = match orig {
                        BidiClass::RLI => true,
                        BidiClass::LRI => false,
                        BidiClass::FSI => {
                            let close_idx = isolate_pairs[idx].unwrap_or(n);
                            let inner = if idx + 1 < close_idx {
                                &slice[idx + 1..close_idx]
                            } else {
                                &[]
                            };
                            Self::detect_slice_level(inner) == 1
                        }
                        _ => false,
                    };

                    let cur_status = *stack.last().unwrap_or(&DirectionalStatus {
                        level: base_level,
                        override_status: DirectionalOverride::Neutral,
                        isolate_status: false,
                    });
                    char_infos[idx].level = cur_status.level;
                    match cur_status.override_status {
                        DirectionalOverride::Ltr => char_infos[idx].resolved_class = BidiClass::L,
                        DirectionalOverride::Rtl => char_infos[idx].resolved_class = BidiClass::R,
                        DirectionalOverride::Neutral => {}
                    }

                    let next_level = if is_rtl {
                        Self::least_greater_odd(cur_status.level)
                    } else {
                        Self::least_greater_even(cur_status.level)
                    };

                    if next_level <= BIDI_MAX_DEPTH
                        && overflow_isolate_count == 0
                        && overflow_embedding_count == 0
                    {
                        valid_isolate_count += 1;
                        stack.push(DirectionalStatus {
                            level: next_level,
                            override_status: DirectionalOverride::Neutral,
                            isolate_status: true,
                        });
                    } else {
                        overflow_isolate_count += 1;
                    }
                }
                BidiClass::PDI => {
                    if overflow_isolate_count > 0 {
                        overflow_isolate_count -= 1;
                    } else if valid_isolate_count > 0 {
                        overflow_embedding_count = 0;
                        while let Some(top) = stack.last() {
                            if top.isolate_status {
                                break;
                            }
                            stack.pop();
                        }
                        if stack.len() > 1 {
                            stack.pop();
                        }
                        valid_isolate_count -= 1;
                    }
                    let cur_status = *stack.last().unwrap_or(&DirectionalStatus {
                        level: base_level,
                        override_status: DirectionalOverride::Neutral,
                        isolate_status: false,
                    });
                    char_infos[idx].level = cur_status.level;
                    match cur_status.override_status {
                        DirectionalOverride::Ltr => char_infos[idx].resolved_class = BidiClass::L,
                        DirectionalOverride::Rtl => char_infos[idx].resolved_class = BidiClass::R,
                        DirectionalOverride::Neutral => {}
                    }
                }
                BidiClass::PDF => {
                    let cur_level = stack.last().map_or(base_level, |s| s.level);
                    char_infos[idx].level = cur_level;
                    if overflow_isolate_count == 0 {
                        if overflow_embedding_count > 0 {
                            overflow_embedding_count -= 1;
                        } else if let Some(top) = stack.last()
                            && !top.isolate_status
                            && stack.len() >= 2
                        {
                            stack.pop();
                        }
                    }
                }
                BidiClass::B => {
                    char_infos[idx].level = base_level;
                }
                BidiClass::BN => {
                    char_infos[idx].level = stack.last().map_or(base_level, |s| s.level);
                }
                _ => {
                    let cur_status = *stack.last().unwrap_or(&DirectionalStatus {
                        level: base_level,
                        override_status: DirectionalOverride::Neutral,
                        isolate_status: false,
                    });
                    char_infos[idx].level = cur_status.level;
                    match cur_status.override_status {
                        DirectionalOverride::Ltr => char_infos[idx].resolved_class = BidiClass::L,
                        DirectionalOverride::Rtl => char_infos[idx].resolved_class = BidiClass::R,
                        DirectionalOverride::Neutral => {}
                    }
                }
            }
        }

        // X10: Build isolating run sequences.
        let sequences = Self::build_isolating_run_sequences(
            &char_infos,
            &isolate_pairs,
            base_level,
        );

        let mut resolved_bracket_pairs = Vec::new();
        for seq in &sequences {
            if seq.indices.is_empty() {
                continue;
            }
            let mut seq_classes: Vec<BidiClass> = seq
                .indices
                .iter()
                .map(|&idx| char_infos[idx].resolved_class)
                .collect();
            let seq_orig_classes: Vec<BidiClass> =
                seq.indices.iter().map(|&idx| char_infos[idx].resolved_class).collect();
            let seq_chars: Vec<char> = seq.indices.iter().map(|&idx| char_infos[idx].ch).collect();

            // W1..W7
            Self::resolve_weak_types(&mut seq_classes, seq.sos);

            // N0 (Paired Bracket Algorithm)
            let emb_dir = BidiDirection::from_level(seq.level);
            let pairs = self.bracket_resolver.resolve_n0(
                &seq_chars,
                &mut seq_classes,
                &seq_orig_classes,
                emb_dir,
                seq.sos,
            );
            for p in pairs {
                resolved_bracket_pairs
                    .push((seq.indices[p.open_seq_idx], seq.indices[p.close_seq_idx]));
            }

            // N1..N2
            Self::resolve_neutrals(&mut seq_classes, seq.level, seq.sos, seq.eos);

            // I1..I2 + write back to paragraph characters
            let is_even = seq.level & 1 == 0;
            for (k, &orig_idx) in seq.indices.iter().enumerate() {
                let cls = seq_classes[k];
                char_infos[orig_idx].resolved_class = cls;
                if is_even {
                    match cls {
                        BidiClass::R => char_infos[orig_idx].level = seq.level.saturating_add(1),
                        BidiClass::AN | BidiClass::EN => {
                            char_infos[orig_idx].level = seq.level.saturating_add(2);
                        }
                        _ => char_infos[orig_idx].level = seq.level,
                    }
                } else {
                    match cls {
                        BidiClass::L | BidiClass::EN | BidiClass::AN => {
                            char_infos[orig_idx].level = seq.level.saturating_add(1);
                        }
                        _ => char_infos[orig_idx].level = seq.level,
                    }
                }
            }
        }

        // Assign reasonable levels to X9-removed characters (for indexing stability).
        for idx in 0..n {
            if char_infos[idx].removed_by_x9 {
                char_infos[idx].level = if idx > 0 {
                    char_infos[idx - 1].level
                } else {
                    base_level
                };
            }
        }

        BidiParagraph {
            byte_start,
            byte_end,
            base_level,
            base_direction: BidiDirection::from_level(base_level),
            chars: char_infos,
            resolved_bracket_pairs,
        }
    }

    #[inline]
    const fn least_greater_odd(level: u8) -> u8 {
        if level & 1 == 1 {
            level.saturating_add(2)
        } else {
            level.saturating_add(1)
        }
    }

    #[inline]
    const fn least_greater_even(level: u8) -> u8 {
        if level & 1 == 0 {
            level.saturating_add(2)
        } else {
            level.saturating_add(1)
        }
    }

    fn match_isolates(slice: &[(usize, usize, char, BidiClass)]) -> Vec<Option<usize>> {
        let mut pairs = vec![None; slice.len()];
        let mut stack: Vec<usize> = Vec::new();
        for (idx, &(_, _, _, cls)) in slice.iter().enumerate() {
            if cls.is_isolate_initiator() {
                stack.push(idx);
            } else if cls == BidiClass::PDI
                && let Some(open) = stack.pop()
            {
                pairs[open] = Some(idx);
            }
        }
        pairs
    }

    fn build_isolating_run_sequences(
        chars: &[BidiCharInfo],
        isolate_pairs: &[Option<usize>],
        base_level: u8,
    ) -> Vec<IsolatingRunSequence> {
        let n = chars.len();
        if n == 0 {
            return Vec::new();
        }

        // Collect maximal contiguous runs of non-X9-removed characters at the same level.
        #[derive(Clone)]
        struct LevelRun {
            indices: Vec<usize>,
            level: u8,
        }

        let mut level_runs: Vec<LevelRun> = Vec::new();
        let mut cur_indices: Vec<usize> = Vec::new();
        let mut cur_level = base_level;

        for (idx, info) in chars.iter().enumerate() {
            if info.removed_by_x9 {
                continue;
            }
            if cur_indices.is_empty() {
                cur_level = info.level;
                cur_indices.push(idx);
            } else if info.level == cur_level {
                cur_indices.push(idx);
            } else {
                level_runs.push(LevelRun {
                    indices: std::mem::take(&mut cur_indices),
                    level: cur_level,
                });
                cur_level = info.level;
                cur_indices.push(idx);
            }
        }
        if !cur_indices.is_empty() {
            level_runs.push(LevelRun {
                indices: cur_indices,
                level: cur_level,
            });
        }

        if level_runs.is_empty() {
            return Vec::new();
        }

        // Map first char index -> run index, and last char index -> run index.
        let mut run_starting_at = vec![None; n];
        let mut run_ending_at = vec![None; n];
        for (r_idx, run) in level_runs.iter().enumerate() {
            if let Some(&first) = run.indices.first() {
                run_starting_at[first] = Some(r_idx);
            }
            if let Some(&last) = run.indices.last() {
                run_ending_at[last] = Some(r_idx);
            }
        }

        // Link runs from isolate initiator to matching PDI.
        let mut next_run = vec![None; level_runs.len()];
        let mut has_prev_run = vec![false; level_runs.len()];

        for (r_idx, run) in level_runs.iter().enumerate() {
            let last_char_idx = *run.indices.last().unwrap_or(&0);
            if chars[last_char_idx].original_class.is_isolate_initiator()
                && let Some(pdi_idx) = isolate_pairs[last_char_idx]
                && let Some(target_run) = run_starting_at[pdi_idx]
                && level_runs[target_run].level == run.level
            {
                next_run[r_idx] = Some(target_run);
                has_prev_run[target_run] = true;
            }
        }

        let mut sequences = Vec::new();
        for r_idx in 0..level_runs.len() {
            if has_prev_run[r_idx] {
                continue;
            }
            let seq_level = level_runs[r_idx].level;
            let first_char_idx = level_runs[r_idx].indices[0];

            // sos: max of level of this run and level of immediately preceding non-removed run (or base_level)
            let prev_level = if r_idx > 0 {
                // If first char is PDI matching an isolate whose run did not merge, check preceding char run
                level_runs[r_idx - 1].level
            } else {
                base_level
            };
            // Per UAX #9 X10: if the first character is a PDI matching an isolate at a different level,
            // preceding level is still the level of the run immediately before this run in the paragraph.
            let _ = first_char_idx;
            let sos_level = seq_level.max(prev_level);
            let sos = if sos_level & 1 == 1 {
                BidiClass::R
            } else {
                BidiClass::L
            };

            let mut merged = Vec::new();
            let mut cur_r = Some(r_idx);
            let mut last_r = r_idx;
            while let Some(ri) = cur_r {
                merged.extend_from_slice(&level_runs[ri].indices);
                last_r = ri;
                cur_r = next_run[ri];
            }

            let last_char_idx = *merged.last().unwrap_or(&0);
            let ends_with_unpaired_or_diff_isolate =
                chars[last_char_idx].original_class.is_isolate_initiator();
            let next_level = if ends_with_unpaired_or_diff_isolate {
                base_level
            } else if last_r + 1 < level_runs.len() {
                level_runs[last_r + 1].level
            } else {
                base_level
            };
            let eos_level = seq_level.max(next_level);
            let eos = if eos_level & 1 == 1 {
                BidiClass::R
            } else {
                BidiClass::L
            };

            sequences.push(IsolatingRunSequence {
                indices: merged,
                level: seq_level,
                sos,
                eos,
            });
        }

        sequences
    }

    fn resolve_weak_types(classes: &mut [BidiClass], sos: BidiClass) {
        let len = classes.len();
        if len == 0 {
            return;
        }

        // W1: NSM takes type of preceding character (or sos if at start, ON after isolate/PDI).
        let mut prev = sos;
        for cls in classes.iter_mut() {
            if *cls == BidiClass::NSM {
                *cls = if prev.is_isolate_initiator() || prev == BidiClass::PDI {
                    BidiClass::ON
                } else {
                    prev
                };
            }
            prev = *cls;
        }

        // W2: EN -> AN if preceding strong type (back to sos) is AL.
        let mut last_strong = sos;
        for cls in classes.iter_mut() {
            if cls.is_strong() {
                last_strong = *cls;
            } else if *cls == BidiClass::EN && last_strong == BidiClass::AL {
                *cls = BidiClass::AN;
            }
        }

        // W3: AL -> R.
        for cls in classes.iter_mut() {
            if *cls == BidiClass::AL {
                *cls = BidiClass::R;
            }
        }

        // W4: Single ES between EN and EN -> EN; single CS between two EN -> EN or two AN -> AN.
        if len >= 3 {
            for i in 1..(len - 1) {
                match classes[i] {
                    BidiClass::ES => {
                        if classes[i - 1] == BidiClass::EN && classes[i + 1] == BidiClass::EN {
                            classes[i] = BidiClass::EN;
                        }
                    }
                    BidiClass::CS => {
                        if classes[i - 1] == BidiClass::EN && classes[i + 1] == BidiClass::EN {
                            classes[i] = BidiClass::EN;
                        } else if classes[i - 1] == BidiClass::AN && classes[i + 1] == BidiClass::AN
                        {
                            classes[i] = BidiClass::AN;
                        }
                    }
                    _ => {}
                }
            }
        }

        // W5: Sequences of ET adjacent to EN -> EN.
        let mut i = 0;
        while i < len {
            if classes[i] == BidiClass::ET {
                let start = i;
                while i < len && classes[i] == BidiClass::ET {
                    i += 1;
                }
                let prev_is_en = start > 0 && classes[start - 1] == BidiClass::EN;
                let next_is_en = i < len && classes[i] == BidiClass::EN;
                if prev_is_en || next_is_en {
                    for c in &mut classes[start..i] {
                        *c = BidiClass::EN;
                    }
                }
            } else {
                i += 1;
            }
        }

        // W6: Remaining ES, ET, CS -> ON.
        for cls in classes.iter_mut() {
            if matches!(*cls, BidiClass::ES | BidiClass::ET | BidiClass::CS) {
                *cls = BidiClass::ON;
            }
        }

        // W7: EN -> L if preceding strong type (back to sos) is L.
        let mut strong = sos;
        for cls in classes.iter_mut() {
            if *cls == BidiClass::L || *cls == BidiClass::R {
                strong = *cls;
            } else if *cls == BidiClass::EN && strong == BidiClass::L {
                *cls = BidiClass::L;
            }
        }
    }

    fn resolve_neutrals(
        classes: &mut [BidiClass],
        seq_level: u8,
        sos: BidiClass,
        eos: BidiClass,
    ) {
        let len = classes.len();
        let e_class = if seq_level & 1 == 1 {
            BidiClass::R
        } else {
            BidiClass::L
        };

        let mut i = 0;
        while i < len {
            if classes[i].is_neutral_or_isolate() {
                let start = i;
                while i < len && classes[i].is_neutral_or_isolate() {
                    i += 1;
                }
                let prev_dir = if start > 0 {
                    classes[start - 1].strong_for_neutral()
                } else {
                    sos.strong_for_neutral()
                };
                let next_dir = if i < len {
                    classes[i].strong_for_neutral()
                } else {
                    eos.strong_for_neutral()
                };

                // N1: If bounded by identical strong direction (L..L or R..R), use that direction.
                // N2: Otherwise use embedding direction e.
                let resolved = match (prev_dir, next_dir) {
                    (Some(a), Some(b)) if a == b => match a {
                        BidiDirection::Ltr => BidiClass::L,
                        BidiDirection::Rtl => BidiClass::R,
                    },
                    _ => e_class,
                };

                for c in &mut classes[start..i] {
                    *c = resolved;
                }
            } else {
                i += 1;
            }
        }
    }

    /// Reorders a full paragraph into visual character order (UAX #9 L1–L4).
    pub fn reorder_visual(&self, paragraph: &BidiParagraph) -> Vec<BidiVisualChar> {
        let runs = self.reorder_line(paragraph, 0, paragraph.chars.len());
        runs.into_iter().flat_map(|r| r.visual_chars).collect()
    }

    /// Reorders a logical line slice `char_start..char_end` of `paragraph` into visual [`BidiRun`]s
    /// implementing UAX #9 rules L1, L2, L3, and L4.
    pub fn reorder_line(
        &self,
        paragraph: &BidiParagraph,
        char_start: usize,
        char_end: usize,
    ) -> Vec<BidiRun> {
        let end = char_end.min(paragraph.chars.len());
        if char_start >= end {
            return Vec::new();
        }
        let line_chars = &paragraph.chars[char_start..end];
        let n = line_chars.len();

        // L1: Reset levels of B, S, and trailing WS/isolates (and WS/isolates before S/B)
        // to the paragraph base level.
        let mut levels: Vec<u8> = line_chars.iter().map(|c| c.level).collect();
        let base_level = paragraph.base_level;

        for (idx, info) in line_chars.iter().enumerate() {
            if matches!(info.original_class, BidiClass::B | BidiClass::S) {
                levels[idx] = base_level;
                let mut back = idx;
                while back > 0 {
                    back -= 1;
                    let b_cls = line_chars[back].original_class;
                    if b_cls.is_l1_resettable() || line_chars[back].removed_by_x9 {
                        levels[back] = base_level;
                    } else {
                        break;
                    }
                }
            }
        }
        // Reset trailing whitespace / isolates at end of line.
        let mut back = n;
        while back > 0 {
            back -= 1;
            let cls = line_chars[back].original_class;
            if cls.is_l1_resettable() || line_chars[back].removed_by_x9 {
                levels[back] = base_level;
            } else {
                break;
            }
        }

        // Build visual character items (excluding X9-removed formatting characters from display,
        // while keeping their byte offsets anchored cleanly in runs).
        let mut items: Vec<BidiVisualChar> = Vec::with_capacity(n);
        let mut max_level = 0u8;
        let mut lowest_odd = u8::MAX;

        for (rel_idx, info) in line_chars.iter().enumerate() {
            if info.removed_by_x9 {
                continue;
            }
            let lvl = levels[rel_idx];
            max_level = max_level.max(lvl);
            if lvl & 1 == 1 {
                lowest_odd = lowest_odd.min(lvl);
            }
            let mirrored = if lvl & 1 == 1 {
                bidi_mirror_glyph(info.ch)
            } else {
                None
            };
            items.push(BidiVisualChar {
                logical_char_idx: char_start + rel_idx,
                byte_offset: info.byte_offset,
                logical_char: info.ch,
                visual_char: mirrored.unwrap_or(info.ch),
                level: lvl,
                is_mirrored: mirrored.is_some(),
            });
        }

        if items.is_empty() {
            return Vec::new();
        }

        // L2: From highest level down to lowest odd level, reverse any contiguous sequence
        // of characters whose level is >= current level.
        if lowest_odd <= max_level {
            let mut lvl = max_level;
            loop {
                let mut i = 0;
                while i < items.len() {
                    if items[i].level >= lvl {
                        let start = i;
                        while i < items.len() && items[i].level >= lvl {
                            i += 1;
                        }
                        items[start..i].reverse();
                    } else {
                        i += 1;
                    }
                }
                if lvl <= lowest_odd {
                    break;
                }
                lvl -= 1;
            }
        }

        // L3: Combining marks in RTL runs must stay attached after their base in logical order
        // when reversing; swap base+combining mark runs so base precedes its marks visually if needed,
        // or keep logical cluster ordering. Here we reorder NSM sequences inside odd levels so
        // combining marks follow their base character for display engines expecting base-then-mark.
        let mut k = 0;
        while k < items.len() {
            if items[k].level & 1 == 1
                && paragraph.chars[items[k].logical_char_idx].original_class == BidiClass::NSM
            {
                let m_start = k;
                while k < items.len()
                    && items[k].level == items[m_start].level
                    && paragraph.chars[items[k].logical_char_idx].original_class == BidiClass::NSM
                {
                    k += 1;
                }
                if k < items.len() && items[k].level == items[m_start].level {
                    // Swap the trailing base character before the NSM cluster and restore NSM order.
                    items[m_start..k].reverse();
                    items[m_start..=k].rotate_right(1);
                }
                k += 1;
            } else {
                k += 1;
            }
        }

        // Group adjacent visual characters of identical level into BidiRuns.
        let mut runs = Vec::new();
        let mut r_start = 0usize;
        while r_start < items.len() {
            let run_level = items[r_start].level;
            let mut r_end = r_start + 1;
            while r_end < items.len() && items[r_end].level == run_level {
                r_end += 1;
            }
            let slice = items[r_start..r_end].to_vec();
            let mut byte_min = usize::MAX;
            let mut byte_max = 0usize;
            let mut char_min = usize::MAX;
            let mut char_max = 0usize;
            for vc in &slice {
                let info = &paragraph.chars[vc.logical_char_idx];
                byte_min = byte_min.min(info.byte_offset);
                byte_max = byte_max.max(info.byte_offset + info.byte_len);
                char_min = char_min.min(vc.logical_char_idx);
                char_max = char_max.max(vc.logical_char_idx + 1);
            }
            runs.push(BidiRun {
                byte_start: byte_min,
                byte_end: byte_max,
                char_start: char_min,
                char_end: char_max,
                level: run_level,
                direction: BidiDirection::from_level(run_level),
                visual_chars: slice,
            });
            r_start = r_end;
        }

        runs
    }

    /// Convenience helper returning the visually reordered string (with L4 glyph mirroring)
    /// across all paragraphs in `text`, omitting invisible isolate formatting controls.
    pub fn visual_string(&self, text: &str, base: ParagraphBaseDirection) -> String {
        let paragraphs = self.analyze(text, base);
        let mut out = String::with_capacity(text.len());
        for p in &paragraphs {
            for vc in self.reorder_visual(p) {
                let cls = p.chars[vc.logical_char_idx].original_class;
                if !cls.is_isolate_initiator() && cls != BidiClass::PDI {
                    out.push(vc.visual_char);
                }
            }
        }
        out
    }
}

// ============================================================================
// SECTION 2: UNICODE LINE BREAKING (UAX #14) & CJK / THAI / LAO SEGMENTATION
// ============================================================================

/// UAX #14 Line Break Property classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineBreakClass {
    /// Mandatory Break (`BK`: VT, FF, NEL, LS, PS).
    BK,
    /// Carriage Return (`CR`).
    CR,
    /// Line Feed (`LF`).
    LF,
    /// Combining Mark (`CM`: combining marks, variation selectors, ZWNJ).
    CM,
    /// Zero Width Joiner (`ZWJ`, `U+200D`).
    ZWJ,
    /// Word Joiner (`WJ`, `U+2060`, `U+FEFF`).
    WJ,
    /// Non-breaking ("Glue") (`GL`: NBSP, NNBSP, figure space, non-breaking hyphen).
    GL,
    /// Break After (`BA`: soft hyphen, spaces/hyphens allowing break after).
    BA,
    /// Break Before (`BB`: acute/cedilla/etc. or Tibetan head marks).
    BB,
    /// Nonstarter (`NS`: Japanese small kana in strict mode, `々`, `ー`, etc.).
    NS,
    /// Ideographic (`ID`: CJK ideographs, Hiragana, Katakana, Hangul, pictographs).
    ID,
    /// Alphabetic (`AL`: Latin, Greek, Cyrillic, Arabic, Indic, etc.).
    AL,
    /// Numeric (`NU`: decimal digits).
    NU,
    /// Open Punctuation (`OP`: `(`, `[`, `{`, `「`, `（`, etc.).
    OP,
    /// Close Punctuation (`CL`: `}`, `」`, `）`, `、`, `。`, etc.).
    CL,
    /// Quotation (`QU`: `"`, `'`, `«`, `»`, `‘`, `’`, `“`, `”`).
    QU,
    /// Prefix Numeric (`PR`: `$`, `€`, `£`, `¥`, `₹`, `+`, `\`).
    PR,
    /// Postfix Numeric (`PO`: `%`, `‰`, `°`, `¢`, `′`, `″`).
    PO,
    /// Exclamation / Interrogation (`EX`: `!`, `?`, `！`, `？`).
    EX,
    /// Infix Numeric Separator (`IS`: `,`, `.`, `:`, `;`).
    IS,
    /// Hyphen (`HY`: ASCII `-`, Unicode hyphen `‐`).
    HY,
    /// Symbols Allowing Break After (`SY`: `/`).
    SY,
    /// Space (`SP`: ASCII space `U+0020`).
    SP,
    /// Zero Width Space (`ZW`: `U+200B`).
    ZW,
    /// Contingent Break Opportunity (`CB`: `U+FFFC` object replacement).
    CB,
    /// Break Opportunity Before and After (`B2`: em dash `—`).
    B2,
    /// Hebrew Letter (`HL`: Hebrew alphabet `U+05D0..=U+05EA`).
    HL,
    /// Close Parenthesis (`CP`: `)`, `]`).
    CP,
    /// Inseparable (`IN`: leaders `…`, `‥`, `︰`).
    IN,
    /// Conditional Japanese Starter (`CJ`: small kana `ぁぃぅぇぉっゃゅょゎ...`).
    CJ,
    /// Regional Indicator (`RI`: `U+1F1E6..=U+1F1FF`).
    RI,
    /// Emoji Base (`EB`).
    EB,
    /// Emoji Modifier (`EM`: Fitzpatrick skin tones `U+1F3FB..=U+1F3FF`).
    EM,
    /// Complex Context Dependent (`SA`: Thai, Lao, Myanmar, Khmer).
    SA,
    /// Ambiguous (`AI`: East Asian ambiguous width punctuation/Greek/Cyrillic).
    AI,
    /// Unknown (`XX`).
    XX,
    /// Aksara (`AK`).
    AK,
    /// Aksara Prebase (`AP`).
    AP,
    /// Aksara Start (`AS`).
    AS,
    /// Virama Final (`VF`).
    VF,
    /// Virama (`VI`).
    VI,
}

impl LineBreakClass {
    /// Returns `true` if this class is an opening or closing Kinsoku line-start prohibited class.
    #[inline]
    pub const fn is_prohibited_at_line_start(self) -> bool {
        matches!(
            self,
            Self::CL | Self::CP | Self::EX | Self::IS | Self::SY | Self::NS | Self::BA | Self::HY | Self::PO
        )
    }

    /// Returns `true` if this class is prohibited at the end of a line (`OP` / `BB`).
    #[inline]
    pub const fn is_prohibited_at_line_end(self) -> bool {
        matches!(self, Self::OP | Self::BB)
    }

    /// Returns `true` if this class represents an explicit hard-break trigger (`BK`, `CR`, `LF`).
    #[inline]
    pub const fn is_mandatory_trigger(self) -> bool {
        matches!(self, Self::BK | Self::CR | Self::LF)
    }
}

/// Classifies a Unicode scalar value into its UAX #14 [`LineBreakClass`].
pub fn line_break_class(c: char) -> LineBreakClass {
    let cp = c as u32;
    match cp {
        // Explicit Mandatory Breaks & Spaces
        0x000A => LineBreakClass::LF,
        0x000B | 0x000C | 0x0085 | 0x2028 | 0x2029 => LineBreakClass::BK,
        0x000D => LineBreakClass::CR,
        0x0009 | 0x007C | 0x00AD | 0x2010 | 0x2012..=0x2013 | 0x2027 | 0x0F0B => {
            LineBreakClass::BA
        }
        0x0020 => LineBreakClass::SP,
        0x200B => LineBreakClass::ZW,
        0x200D => LineBreakClass::ZWJ,
        0x200C | 0x0300..=0x036F | 0x0483..=0x0489 | 0xFE00..=0xFE0F | 0xE0100..=0xE01EF => {
            LineBreakClass::CM
        }
        0x2060 | 0xFEFF => LineBreakClass::WJ,
        0x00A0 | 0x2007 | 0x2011 | 0x202F | 0x0F0C => LineBreakClass::GL,
        0xFFFC => LineBreakClass::CB,

        // ASCII Punctuation & Digits
        0x0021 | 0x003F => LineBreakClass::EX,
        0x0022 | 0x0027 => LineBreakClass::QU,
        0x0024 | 0x002B | 0x005C => LineBreakClass::PR,
        0x0025 => LineBreakClass::PO,
        0x0028 | 0x005B | 0x007B => LineBreakClass::OP,
        0x0029 | 0x005D => LineBreakClass::CP,
        0x007D => LineBreakClass::CL,
        0x002C | 0x002E | 0x003A | 0x003B => LineBreakClass::IS,
        0x002D => LineBreakClass::HY,
        0x002F => LineBreakClass::SY,
        0x0030..=0x0039 => LineBreakClass::NU,
        0x0041..=0x005A | 0x0061..=0x007A | 0x005F | 0x00C0..=0x02FF => LineBreakClass::AL,

        // Latin-1 symbols & quotes
        0x00A1 => LineBreakClass::OP,
        0x00A2 | 0x00B0 | 0x2030..=0x2037 => LineBreakClass::PO,
        0x00A3..=0x00A5 | 0x00B1 | 0x20A0..=0x20CF | 0x2116 => LineBreakClass::PR,
        0x00AB | 0x00BB | 0x2018..=0x201F | 0x2039..=0x203A | 0x2E00..=0x2E0D => LineBreakClass::QU,
        0x00BF => LineBreakClass::OP,
        0x2014 => LineBreakClass::B2,
        0x2024..=0x2026 => LineBreakClass::IN, // . .. …
        0x2000..=0x2006 | 0x2008..=0x200A | 0x205F | 0x1680 => LineBreakClass::BA,
        0x2044 => LineBreakClass::IS,

        // Hebrew Letters & Punctuation
        0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7 => LineBreakClass::CM,
        0x05D0..=0x05EA | 0x05EF..=0x05F4 => LineBreakClass::HL,
        0x05BE => LineBreakClass::BA,

        // Arabic
        0x060C | 0x060D => LineBreakClass::IS,
        0x061B | 0x061F | 0x061E => LineBreakClass::EX,
        0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x06E7..=0x06E8 | 0x06EA..=0x06ED => {
            LineBreakClass::CM
        }
        0x0660..=0x0669 | 0x06F0..=0x06F9 => LineBreakClass::NU,
        0x066A | 0x0609..=0x060A => LineBreakClass::PO,
        0x066B..=0x066C => LineBreakClass::IS,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF => LineBreakClass::AL,

        // Indic Combining Marks & Digits
        0x0900..=0x0903 | 0x093A..=0x094F | 0x0951..=0x0957 | 0x0962..=0x0963 => {
            LineBreakClass::CM
        }
        0x0966..=0x096F | 0x09E6..=0x09EF | 0x0A66..=0x0A6F | 0x0AE6..=0x0AEF | 0x0B66..=0x0B6F | 0x0BE6..=0x0BEF | 0x0C66..=0x0C6F | 0x0CE6..=0x0CEF | 0x0D66..=0x0D6F => {
            LineBreakClass::NU
        }
        0x0964..=0x0965 => LineBreakClass::BA, // Devanagari Danda / Double Danda
        0x0904..=0x0939 | 0x0958..=0x0961 | 0x0980..=0x0DFF => LineBreakClass::AL,

        // Thai / Lao / Myanmar / Khmer -> Complex Context (SA) except digits & explicit marks
        0x0E3F => LineBreakClass::PR, // Baht
        0x0E50..=0x0E59 | 0x0ED0..=0x0ED9 => LineBreakClass::NU,
        0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x0EB1 | 0x0EB4..=0x0EBC | 0x0EC8..=0x0ECE => {
            LineBreakClass::CM
        }
        0x0E4F | 0x0E5A..=0x0E5B => LineBreakClass::BA,
        0x0E46 | 0x0EC6 => LineBreakClass::NS, // Thai Maiyamok / Lao Ko La
        0x0E01..=0x0E30 | 0x0E32..=0x0E33 | 0x0E40..=0x0E45 | 0x0E81..=0x0EB0 | 0x0EB2..=0x0EB3 | 0x0EC0..=0x0EC4 | 0x0EDC..=0x0EDF => {
            LineBreakClass::SA
        }
        0x1040..=0x1049 | 0x17E0..=0x17E9 => LineBreakClass::NU,
        0x1000..=0x103F | 0x104A..=0x109F | 0x1780..=0x17DF | 0x17EA..=0x17FF => {
            LineBreakClass::SA
        }

        // CJK Symbols & Punctuation (U+3000..=U+303F)
        0x3000 => LineBreakClass::BA, // Ideographic space
        0x3001..=0x3002 => LineBreakClass::CL, // 、 。
        0x3008 | 0x300A | 0x300C | 0x300E | 0x3010 | 0x3014 | 0x3016 | 0x3018 | 0x301A | 0x301D => {
            LineBreakClass::OP
        }
        0x3009 | 0x300B | 0x300D | 0x300F | 0x3011 | 0x3015 | 0x3017 | 0x3019 | 0x301B | 0x301E..=0x301F => {
            LineBreakClass::CL
        }
        0x3005 | 0x301C | 0x303B..=0x303C => LineBreakClass::NS, // 々 〜 〻
        0x302A..=0x302F | 0x3099..=0x309A => LineBreakClass::CM,
        0x30FB => LineBreakClass::NS, // ・ Katakana middle dot

        // Hiragana (U+3040..=U+309F)
        0x3041 | 0x3043 | 0x3045 | 0x3047 | 0x3049 | 0x3063 | 0x3083 | 0x3085 | 0x3087 | 0x308E | 0x3095..=0x3096 => {
            LineBreakClass::CJ // Small Hiragana
        }
        0x309B..=0x309E => LineBreakClass::NS, // Voiced marks & iteration marks ゝゞ
        0x3040..=0x309F => LineBreakClass::ID,

        // Katakana (U+30A0..=U+30FF)
        0x30A0 | 0x30FC..=0x30FE => LineBreakClass::NS, // ゠ ー ヽ ヾ
        0x30A1 | 0x30A3 | 0x30A5 | 0x30A7 | 0x30A9 | 0x30C3 | 0x30E3 | 0x30E5 | 0x30E7 | 0x30EE | 0x30F5..=0x30F6 => {
            LineBreakClass::CJ // Small Katakana
        }
        0x30A2..=0x30FF => LineBreakClass::ID,

        // CJK Unified Ideographs & Hangul
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xAC00..=0xD7AF | 0x20000..=0x323AF => {
            LineBreakClass::ID
        }
        0x1100..=0x11FF => LineBreakClass::AL, // Hangul Jamo handled cleanly via ID/AL

        // Fullwidth & Halfwidth CJK Punctuation
        0xFF01 | 0xFF1F => LineBreakClass::EX, // ！ ？
        0xFF08 | 0xFF3B | 0xFF5B | 0xFF5F | 0xFF62 => LineBreakClass::OP,
        0xFF09 | 0xFF3D | 0xFF5D | 0xFF60 | 0xFF63 | 0xFF61 | 0xFF64 => LineBreakClass::CL,
        0xFF0C | 0xFF0E | 0xFF1A | 0xFF1B => LineBreakClass::CL,
        0xFF04 | 0xFFE1 | 0xFFE5..=0xFFE6 => LineBreakClass::PR,
        0xFF05 => LineBreakClass::PO,
        0xFF10..=0xFF19 => LineBreakClass::NU,
        0xFF65 | 0xFF70 | 0xFF9E..=0xFF9F => LineBreakClass::NS,
        0xFF66..=0xFF9D => LineBreakClass::ID,

        // Emoji & Regional Indicators
        0x1F1E6..=0x1F1FF => LineBreakClass::RI,
        0x1F3FB..=0x1F3FF => LineBreakClass::EM,
        0x1F300..=0x1F3FA | 0x1F400..=0x1FAFF => LineBreakClass::EB,
        0x2600..=0x27BF => LineBreakClass::ID,
        0x20E3 => LineBreakClass::CM, // Combining enclosing keycap

        // Variation & Formatting
        0xE0020..=0xE007F => LineBreakClass::CM, // Tag chars in flag emoji sequences

        // General symbols / letters fallback
        0x0370..=0x058F | 0x1E00..=0x1EFF => LineBreakClass::AL,
        _ => LineBreakClass::AL,
    }
}

/// Line-break permission classification returned by [`Uax14LineBreaker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BreakOpportunity {
    /// Line break is strictly prohibited here (`×`).
    Forbidden,
    /// Line break is permitted here (`÷`).
    Allowed,
    /// Hard/mandatory line break required here (`BK`/`CR`/`LF` or EOT).
    Mandatory,
}

/// A single break decision at a character boundary in the source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineBreakPoint {
    /// Byte offset in the UTF-8 string immediately before which the break decision applies.
    pub byte_offset: usize,
    /// Scalar character index in the string.
    pub char_offset: usize,
    /// Break opportunity at this boundary.
    pub opportunity: BreakOpportunity,
    /// UAX #14 rule tag or explanation for diagnostics (e.g., `"LB5"`, `"LB8a"`, `"Kinsoku"`).
    pub rule: &'static str,
}

/// Strictness level for Japanese/CJK Kinsoku shori rules (CSS `line-break`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum KinsokuLevel {
    /// Strict Kinsoku: small kana (`っ`, `ゃ`, `ぁ`, ...), prolonged sound mark (`ー`), and iteration marks are non-starters (`NS`).
    Strict,
    /// Normal Kinsoku (default CSS `line-break: auto` / `normal`).
    #[default]
    Normal,
    /// Loose Kinsoku: allows breaks before small kana and iteration marks.
    Loose,
}

/// Configuration for [`Uax14LineBreaker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineBreakOptions {
    /// Kinsoku strictness level (`Strict`, `Normal`, `Loose`).
    pub kinsoku_level: KinsokuLevel,
    /// Mirrors CSS `word-break: break-all` (permits breaks between `AL`/`NU` letters).
    pub break_all: bool,
    /// Mirrors CSS `word-break: keep-all` (inhibits breaks between CJK ideographs).
    pub keep_all: bool,
    /// Enables dictionary-assisted Thai and Lao word segmentation for `SA` runs.
    pub enable_thai_lao_dict: bool,
    /// Enables dictionary-assisted CJK phrase grouping.
    pub enable_cjk_phrase_dict: bool,
}

impl Default for LineBreakOptions {
    fn default() -> Self {
        Self {
            kinsoku_level: KinsokuLevel::Normal,
            break_all: false,
            keep_all: false,
            enable_thai_lao_dict: true,
            enable_cjk_phrase_dict: true,
        }
    }
}

/// Kinsoku Shori (`禁則処理`) rule queries for Japanese & CJK typography.
pub struct KinsokuRules;

impl KinsokuRules {
    /// Returns `true` if `c` is prohibited at the start of a line (*gyōtō-kinsoku*, 行頭禁則).
    pub fn is_line_start_prohibited(c: char, level: KinsokuLevel) -> bool {
        if matches!(
            c,
            '、' | '。' | '，' | '．' | '・' | '：' | '；' | '？' | '！'
                | '゛' | '゜' | 'ヽ' | 'ヾ' | 'ゝ' | 'ゞ' | '々' | 'ー'
                | '）' | '］' | '｝' | '」' | '』' | '】' | '〉' | '》' | '〕' | '〙' | '〗' | '〞' | '〟'
                | ')' | ']' | '}' | ',' | '.' | ':' | ';' | '!' | '?' | '%' | '‰' | '°'
                | 'ฯ' | 'ๆ'
        ) {
            return true;
        }
        if matches!(level, KinsokuLevel::Strict | KinsokuLevel::Normal) {
            return matches!(
                c,
                'ぁ' | 'ぃ' | 'ぅ' | 'ぇ' | 'ぉ' | 'っ' | 'ゃ' | 'ゅ' | 'ょ' | 'ゎ' | 'ゕ' | 'ゖ'
                    | 'ァ' | 'ィ' | 'ゥ' | 'ェ' | 'ォ' | 'ッ' | 'ャ' | 'ュ' | 'ョ' | 'ヮ' | 'ヵ' | 'ヶ'
                    | '〜' | '～' | '‐' | '－'
            );
        }
        false
    }

    /// Returns `true` if `c` is prohibited at the end of a line (*gyōmatsu-kinsoku*, 行末禁則).
    pub fn is_line_end_prohibited(c: char, _level: KinsokuLevel) -> bool {
        matches!(
            c,
            '（' | '［' | '｛' | '「' | '『' | '【' | '〈' | '《' | '〔' | '〘' | '〖' | '〝'
                | '(' | '[' | '{' | '$' | '€' | '£' | '¥' | '₹'
        )
    }

    /// Returns `true` if `c` is eligible for hanging punctuation (*burasage*, ぶら下げ).
    pub fn is_hanging_punctuation(c: char) -> bool {
        matches!(c, '、' | '。' | '，' | '．' | ',' | '.')
    }
}

/// A segmented word or phrase slice returned by [`CjkThaiSegmenter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentedWord<'a> {
    /// Text slice of the segmented token.
    pub text: &'a str,
    /// Start byte offset in the source string.
    pub byte_start: usize,
    /// Exclusive end byte offset in the source string.
    pub byte_end: usize,
}

/// Dictionary-assisted word segmenter for Thai, Lao, and CJK compounds.
#[derive(Debug, Clone)]
pub struct CjkThaiSegmenter {
    thai_words: HashSet<&'static str>,
    lao_words: HashSet<&'static str>,
    cjk_phrases: HashSet<&'static str>,
    custom_words: HashSet<String>,
    max_word_chars: usize,
}

impl Default for CjkThaiSegmenter {
    fn default() -> Self {
        Self::new()
    }
}

impl CjkThaiSegmenter {
    /// Builds a segmenter loaded with curated Thai, Lao, and CJK compound dictionaries.
    pub fn new() -> Self {
        let thai_list: &[&str] = &[
            // Common Thai words, particles, pronouns, prepositions, and technical terms
            "สวัสดี", "ครับ", "ค่ะ", "คะ", "ขอบคุณ", "มาก", "น้อย", "ภาษา", "ไทย", "อังกฤษ",
            "ประเทศ", "กรุงเทพ", "มหานคร", "และ", "หรือ", "แต่", "เพราะ", "ว่า", "ที่", "ซึ่ง",
            "อัน", "ใน", "นอก", "บน", "ล่าง", "ข้าง", "หน้า", "หลัง", "ของ", "กับ", "จาก", "ถึง",
            "โดย", "เพื่อ", "สำหรับ", "เป็น", "อยู่", "คือ", "มี", "ไม่", "ใช่", "ได้", "จะ", "แล้ว",
            "กำลัง", "ต้อง", "ควร", "อาจ", "การ", "ความ", "คน", "ผู้", "เด็ก", "วัน", "เดือน", "ปี",
            "เวลา", "เช้า", "กลางวัน", "เย็น", "ค่ำ", "คืน", "นี้", "นั้น", "โน้น", "นี่", "นั่น",
            "ผม", "ฉัน", "ดิฉัน", "คุณ", "ท่าน", "เขา", "เธอ", "เรา", "พวก", "ทำ", "งาน", "บ้าน",
            "โรงเรียน", "มหาวิทยาลัย", "หนังสือ", "เรียน", "เขียน", "อ่าน", "พูด", "ฟัง", "ดู", "เห็น",
            "กิน", "ดื่ม", "น้ำ", "ข้าว", "อาหาร", "ผลไม้", "รัก", "ดี", "สวย", "งาม", "ใหญ่", "เล็ก",
            "สูง", "ต่ำ", "ยาว", "สั้น", "ใหม่", "เก่า", "เร็ว", "ช้า", "ร้อน", "หนาว", "เย็น",
            "โปรแกรม", "ระบบ", "ข้อมูล", "เครือข่าย", "อินเทอร์เน็ต", "เบราว์เซอร์", "คอมพิวเตอร์",
            "หน้าจอ", "ตัวอักษร", "ข้อความ", "บรรทัด", "การตัดคำ", "พจนานุกรม", "เทคโนโลยี",
            "พัฒนา", "ทดสอบ", "ความเร็ว", "ประสิทธิภาพ", "ปลอดภัย", "มาตรฐาน", "สากล",
            "หนึ่ง", "สอง", "สาม", "สี่", "ห้า", "หก", "เจ็ด", "แปด", "เก้า", "สิบ", "ร้อย", "พัน",
        ];
        let lao_list: &[&str] = &[
            "ສະບາຍດີ", "ຂອບໃຈ", "ພາສາ", "ລາວ", "ປະເທດ", "ວຽງຈັນ", "ແລະ", "ຫຼື", "ແຕ່",
            "ໃນ", "ຂອງ", "ກັບ", "ຈາກ", "ເຖິງ", "ເພື່ອ", "ສຳລັບ", "ເປັນ", "ຢູ່", "ຄື", "ມີ", "ບໍ່",
            "ໄດ້", "ຈະ", "ແລ້ວ", "ການ", "ຄວາມ", "ຄົນ", "ມື້", "ເດືອນ", "ປີ", "ເວລາ", "ນີ້", "ນັ້ນ",
            "ຂ້ອຍ", "ເຈົ້າ", "ພວກ", "ເຮັດ", "ວຽກ", "ບ້ານ", "ໂຮງຮຽນ", "ປຶ້ມ", "ຮຽນ", "ຂຽນ", "ອ່ານ",
            "ກິນ", "ດື່ມ", "ນ້ຳ", "ເຂົ້າ", "ອາຫານ", "ດີ", "ງາມ", "ໃຫຍ່", "ນ້ອຍ", "ໃໝ່", "ເກົ່າ",
            "ລະບົບ", "ຂໍ້ມູນ", "ຄອມພິວເຕີ", "ໂປຣແກຣມ", "ຕົວອັກສອນ", "ຂໍ້ຄວາມ", "ມາດຕະຖານ",
        ];
        let cjk_list: &[&str] = &[
            "日本", "日本語", "東京", "大阪", "京都", "中国", "中文", "北京", "上海", "한국",
            "한국어", "서울", "プログラム", "システム", "ブラウザ", "エンジン", "テキスト",
            "レイアウト", "ユニコード", "データ", "ネットワーク", "コンピュータ", "アプリケーション",
            "です", "ます", "ました", "ません", "ません", "こと", "もの", "ため", "よう", "から",
            "まで", "より", "について", "における", "および", "または", "しかし", "そして", "それで",
            "文字", "文字列", "改行", "禁則処理", "縦書き", "横書き", "国際化", "最適化",
            "現在", "問題", "解決", "方法", "機能", "性能", "開発", "設計", "実装", "検証",
            "我們", "你們", "他們", "這個", "那個", "什麼", "為什麼", "因為", "所以", "如果",
            "雖然", "但是", "已經", "可以", "應該", "必須", "非常", "重要", "技術", "標準",
        ];

        Self {
            thai_words: thai_list.iter().copied().collect(),
            lao_words: lao_list.iter().copied().collect(),
            cjk_phrases: cjk_list.iter().copied().collect(),
            custom_words: HashSet::new(),
            max_word_chars: 16,
        }
    }

    /// Registers an additional custom word in the segmenter dictionary.
    pub fn add_word(&mut self, word: impl Into<String>) {
        let w = word.into();
        let chars = w.chars().count();
        if chars > self.max_word_chars {
            self.max_word_chars = chars;
        }
        if !w.is_empty() {
            self.custom_words.insert(w);
        }
    }

    /// Checks whether `word` exists in the Thai, Lao, CJK, or custom dictionaries.
    pub fn contains_word(&self, word: &str) -> bool {
        self.thai_words.contains(word)
            || self.lao_words.contains(word)
            || self.cjk_phrases.contains(word)
            || self.custom_words.contains(word)
    }

    /// Returns `true` if `c` is a Thai or Lao leading vowel (`เ`, `แ`, `โ`, `ใ`, `ไ` / Lao equivalents)
    /// that visually precedes its base consonant and must never be separated from the following consonant.
    #[inline]
    pub const fn is_thai_lao_leading_vowel(c: char) -> bool {
        matches!(
            c,
            '\u{0E40}'..='\u{0E44}' | '\u{0EC0}'..='\u{0EC4}'
        )
    }

    /// Returns `true` if `c` is a Thai or Lao combining mark / tone / non-spacing vowel.
    #[inline]
    pub const fn is_thai_lao_combining(c: char) -> bool {
        matches!(
            c as u32,
            0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x0EB1 | 0x0EB4..=0x0EBC | 0x0EC8..=0x0ECE
        )
    }

    /// Segments a Thai or Lao `SA` span using shortest-path DP word matching over the dictionary,
    /// falling back to syllable boundaries when an out-of-vocabulary span is encountered.
    pub fn segment_thai_lao<'a>(&self, text: &'a str) -> Vec<SegmentedWord<'a>> {
        if text.is_empty() {
            return Vec::new();
        }
        let char_offsets: Vec<(usize, char)> = text.char_indices().collect();
        let n = char_offsets.len();
        let mut byte_bounds: Vec<usize> = char_offsets.iter().map(|&(b, _)| b).collect();
        byte_bounds.push(text.len());

        // DP: best[i] = (min_tokens_from_i, next_char_idx)
        const INF: usize = usize::MAX / 2;
        let mut best_cost = vec![INF; n + 1];
        let mut next_idx = vec![0usize; n + 1];
        best_cost[n] = 0;

        for i in (0..n).rev() {
            // Try dictionary matches starting at char index i.
            let max_end = (i + self.max_word_chars).min(n);
            for end in ((i + 2)..=max_end).rev() {
                let slice = &text[byte_bounds[i]..byte_bounds[end]];
                if self.thai_words.contains(slice)
                    || self.lao_words.contains(slice)
                    || self.custom_words.contains(slice)
                {
                    let candidate = 1 + best_cost[end];
                    if candidate < best_cost[i] {
                        best_cost[i] = candidate;
                        next_idx[i] = end;
                    }
                }
            }

            // Fallback: advance by one valid Thai/Lao syllable cluster.
            let syl_end = self.advance_thai_lao_syllable(&char_offsets, i);
            let penalty = 100usize;
            let candidate = penalty + best_cost[syl_end];
            if candidate < best_cost[i] {
                best_cost[i] = candidate;
                next_idx[i] = syl_end;
            }
        }

        let mut out = Vec::new();
        let mut cur = 0usize;
        while cur < n {
            let nxt = next_idx[cur].max(cur + 1).min(n);
            let b0 = byte_bounds[cur];
            let b1 = byte_bounds[nxt];
            out.push(SegmentedWord {
                text: &text[b0..b1],
                byte_start: b0,
                byte_end: b1,
            });
            cur = nxt;
        }
        out
    }

    fn advance_thai_lao_syllable(&self, chars: &[(usize, char)], start: usize) -> usize {
        let n = chars.len();
        if start >= n {
            return n;
        }
        let mut i = start;
        // Consume leading vowel (e.g. เ แ โ ใ ไ) and attach to following base consonant.
        if Self::is_thai_lao_leading_vowel(chars[i].1) && i + 1 < n {
            i += 1;
        }
        // Consume base character.
        i += 1;
        // Consume trailing combining marks, tone marks, and Sara Am (ำ / ຳ).
        while i < n
            && (Self::is_thai_lao_combining(chars[i].1)
                || matches!(chars[i].1, '\u{0E33}' | '\u{0EB3}' | '\u{0E46}' | '\u{0EC6}' | '\u{0E2F}'))
        {
            i += 1;
        }
        i.min(n)
    }

    /// Segments a CJK span using dictionary phrase matching + Kinsoku attachment.
    pub fn segment_cjk_phrases<'a>(
        &self,
        text: &'a str,
        level: KinsokuLevel,
    ) -> Vec<SegmentedWord<'a>> {
        if text.is_empty() {
            return Vec::new();
        }
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let n = chars.len();
        let mut byte_bounds: Vec<usize> = chars.iter().map(|&(b, _)| b).collect();
        byte_bounds.push(text.len());

        let mut out = Vec::new();
        let mut i = 0usize;
        while i < n {
            let mut end = i + 1;
            let max_end = (i + self.max_word_chars).min(n);
            for cand_end in ((i + 2)..=max_end).rev() {
                let slice = &text[byte_bounds[i]..byte_bounds[cand_end]];
                if self.cjk_phrases.contains(slice) || self.custom_words.contains(slice) {
                    end = cand_end;
                    break;
                }
            }
            // Pull forward any line-end-prohibited opener at i or line-start-prohibited chars after end.
            while end < n && KinsokuRules::is_line_start_prohibited(chars[end].1, level) {
                end += 1;
            }
            while end < n && KinsokuRules::is_line_end_prohibited(chars[end - 1].1, level) {
                end += 1;
            }
            out.push(SegmentedWord {
                text: &text[byte_bounds[i]..byte_bounds[end]],
                byte_start: byte_bounds[i],
                byte_end: byte_bounds[end],
            });
            i = end;
        }
        out
    }

    /// Returns internal byte offsets inside `text` where breaks are allowed by Thai/Lao/CJK segmentation.
    pub fn break_offsets(&self, text: &str, level: KinsokuLevel) -> Vec<usize> {
        let mut offsets = Vec::new();
        let has_thai_lao = text
            .chars()
            .any(|c| matches!(c as u32, 0x0E00..=0x0EFF));
        let segments = if has_thai_lao {
            self.segment_thai_lao(text)
        } else {
            self.segment_cjk_phrases(text, level)
        };
        for seg in segments.iter().skip(1) {
            offsets.push(seg.byte_start);
        }
        offsets
    }
}

struct PairEvalCtx<'a> {
    i: usize,
    raw_chars: &'a [(usize, usize, char, LineBreakClass)],
    effective_cls: &'a [LineBreakClass],
    ri_count: &'a [usize],
    prev_raw: LineBreakClass,
    curr_raw: LineBreakClass,
    byte_off: usize,
    sa_allowed_bytes: &'a HashSet<usize>,
    cjk_protected_bytes: &'a HashSet<usize>,
}

/// Complete UAX #14 Unicode Line Breaking Engine with Kinsoku Shori & Thai/Lao/CJK segmentation.
#[derive(Debug, Clone, Default)]
pub struct Uax14LineBreaker {
    /// Line-breaking options.
    pub options: LineBreakOptions,
    /// Dictionary segmenter for Thai, Lao, and CJK runs.
    pub segmenter: CjkThaiSegmenter,
}

impl Uax14LineBreaker {
    /// Creates a new [`Uax14LineBreaker`] with default options and built-in dictionaries.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new [`Uax14LineBreaker`] with custom [`LineBreakOptions`].
    pub fn with_options(options: LineBreakOptions) -> Self {
        Self {
            options,
            segmenter: CjkThaiSegmenter::new(),
        }
    }

    /// Computes all UAX #14 line break opportunities for `text` (one entry per character end / boundary).
    pub fn breaks(&self, text: &str) -> Vec<LineBreakPoint> {
        if text.is_empty() {
            return Vec::new();
        }

        let raw_chars: Vec<(usize, usize, char, LineBreakClass)> = text
            .char_indices()
            .map(|(off, ch)| {
                let raw_cls = line_break_class(ch);
                let resolved = self.resolve_lb1(raw_cls);
                (off, ch.len_utf8(), ch, resolved)
            })
            .collect();
        let n = raw_chars.len();

        // Precompute SA (Thai/Lao) dictionary break offsets if enabled.
        let mut sa_allowed_bytes: HashSet<usize> = HashSet::new();
        if self.options.enable_thai_lao_dict {
            let mut idx = 0usize;
            while idx < n {
                if raw_chars[idx].3 == LineBreakClass::SA
                    || matches!(raw_chars[idx].2 as u32, 0x0E00..=0x0EFF)
                {
                    let start_byte = raw_chars[idx].0;
                    while idx < n
                        && (raw_chars[idx].3 == LineBreakClass::SA
                            || raw_chars[idx].3 == LineBreakClass::CM
                            || matches!(raw_chars[idx].2 as u32, 0x0E00..=0x0EFF))
                    {
                        idx += 1;
                    }
                    let end_byte = if idx < n {
                        raw_chars[idx].0
                    } else {
                        text.len()
                    };
                    let span = &text[start_byte..end_byte];
                    for off in self.segmenter.break_offsets(span, self.options.kinsoku_level) {
                        sa_allowed_bytes.insert(start_byte + off);
                    }
                } else {
                    idx += 1;
                }
            }
        }

        // Precompute optional CJK phrase lockouts when CJK dictionary grouping is used in Strict mode.
        let mut cjk_protected_bytes: HashSet<usize> = HashSet::new();
        if self.options.enable_cjk_phrase_dict && self.options.keep_all {
            let mut idx = 0usize;
            while idx < n {
                if raw_chars[idx].3 == LineBreakClass::ID {
                    let start_byte = raw_chars[idx].0;
                    while idx < n && raw_chars[idx].3 == LineBreakClass::ID {
                        idx += 1;
                    }
                    let end_byte = if idx < n {
                        raw_chars[idx].0
                    } else {
                        text.len()
                    };
                    for seg in self
                        .segmenter
                        .segment_cjk_phrases(&text[start_byte..end_byte], self.options.kinsoku_level)
                    {
                        for (b_rel, _) in seg.text.char_indices().skip(1) {
                            cjk_protected_bytes.insert(seg.byte_start + b_rel);
                        }
                    }
                } else {
                    idx += 1;
                }
            }
        }

        let mut points = Vec::with_capacity(n);

        // Effective base class stream for LB9 (combining marks attach to previous non-CM/non-ZWJ base)
        let mut effective_cls: Vec<LineBreakClass> = Vec::with_capacity(n);
        for (i, &(_, _, _, cls)) in raw_chars.iter().enumerate() {
            let eff = if matches!(cls, LineBreakClass::CM | LineBreakClass::ZWJ) {
                if i > 0
                    && !matches!(
                        effective_cls[i - 1],
                        LineBreakClass::BK
                            | LineBreakClass::CR
                            | LineBreakClass::LF
                            | LineBreakClass::SP
                            | LineBreakClass::ZW
                    )
                {
                    effective_cls[i - 1]
                } else {
                    LineBreakClass::AL
                }
            } else {
                cls
            };
            effective_cls.push(eff);
        }

        // Track consecutive Regional Indicators (LB30a)
        let mut ri_count = vec![0usize; n];
        let mut cur_ri = 0usize;
        for i in 0..n {
            if raw_chars[i].3 == LineBreakClass::RI {
                cur_ri += 1;
            } else if !matches!(raw_chars[i].3, LineBreakClass::CM | LineBreakClass::ZWJ) {
                cur_ri = 0;
            }
            ri_count[i] = cur_ri;
        }

        for i in 1..n {
            let prev_raw = raw_chars[i - 1].3;
            let curr_raw = raw_chars[i].3;
            let byte_off = raw_chars[i].0;

            let ctx = PairEvalCtx {
                i,
                raw_chars: &raw_chars,
                effective_cls: &effective_cls,
                ri_count: &ri_count,
                prev_raw,
                curr_raw,
                byte_off,
                sa_allowed_bytes: &sa_allowed_bytes,
                cjk_protected_bytes: &cjk_protected_bytes,
            };
            let (opp, rule) = self.evaluate_pair(&ctx);

            points.push(LineBreakPoint {
                byte_offset: byte_off,
                char_offset: i,
                opportunity: opp,
                rule,
            });
        }

        // LB3: Always break at the end of text (`! eot`).
        points.push(LineBreakPoint {
            byte_offset: text.len(),
            char_offset: n,
            opportunity: BreakOpportunity::Mandatory,
            rule: "LB3",
        });

        points
    }

    fn resolve_lb1(&self, cls: LineBreakClass) -> LineBreakClass {
        match cls {
            LineBreakClass::AI | LineBreakClass::XX => LineBreakClass::AL,
            LineBreakClass::CJ => match self.options.kinsoku_level {
                KinsokuLevel::Strict | KinsokuLevel::Normal => LineBreakClass::NS,
                KinsokuLevel::Loose => LineBreakClass::ID,
            },
            other => other,
        }
    }

    fn evaluate_pair(&self, ctx: &PairEvalCtx<'_>) -> (BreakOpportunity, &'static str) {
        let i = ctx.i;
        let raw_chars = ctx.raw_chars;
        let effective_cls = ctx.effective_cls;
        let ri_count = ctx.ri_count;
        let prev_raw = ctx.prev_raw;
        let curr_raw = ctx.curr_raw;
        let byte_off = ctx.byte_off;
        let sa_allowed_bytes = ctx.sa_allowed_bytes;
        let cjk_protected_bytes = ctx.cjk_protected_bytes;
        // LB4: BK !
        if prev_raw == LineBreakClass::BK {
            return (BreakOpportunity::Mandatory, "LB4");
        }
        // LB5: CR × LF ; CR ! ; LF !
        if prev_raw == LineBreakClass::CR {
            if curr_raw == LineBreakClass::LF {
                return (BreakOpportunity::Forbidden, "LB5");
            }
            return (BreakOpportunity::Mandatory, "LB5");
        }
        if prev_raw == LineBreakClass::LF {
            return (BreakOpportunity::Mandatory, "LB5");
        }

        // LB6: × (BK | CR | LF)
        if curr_raw.is_mandatory_trigger() {
            return (BreakOpportunity::Forbidden, "LB6");
        }

        // LB7: × SP ; × ZW
        if matches!(curr_raw, LineBreakClass::SP | LineBreakClass::ZW) {
            return (BreakOpportunity::Forbidden, "LB7");
        }

        // LB8: ZW SP* ÷
        if self.preceded_by_ignoring_sp(i, raw_chars, LineBreakClass::ZW) {
            return (BreakOpportunity::Allowed, "LB8");
        }

        // LB8a: ZWJ × (never break immediately after ZWJ — preserves Emoji ZWJ & Indic conjuncts)
        if prev_raw == LineBreakClass::ZWJ {
            return (BreakOpportunity::Forbidden, "LB8a");
        }

        // LB9: Do not break a combining character sequence (× CM, × ZWJ) unless preceded by BK/CR/LF/SP/ZW
        if matches!(curr_raw, LineBreakClass::CM | LineBreakClass::ZWJ)
            && !matches!(
                prev_raw,
                LineBreakClass::BK
                    | LineBreakClass::CR
                    | LineBreakClass::LF
                    | LineBreakClass::SP
                    | LineBreakClass::ZW
            )
        {
            return (BreakOpportunity::Forbidden, "LB9");
        }

        let prev_eff = effective_cls[i - 1];
        let curr_eff = effective_cls[i];

        // LB11: × WJ ; WJ ×
        if prev_eff == LineBreakClass::WJ || curr_eff == LineBreakClass::WJ {
            return (BreakOpportunity::Forbidden, "LB11");
        }

        // LB12: GL ×
        if prev_eff == LineBreakClass::GL {
            return (BreakOpportunity::Forbidden, "LB12");
        }
        // LB12a: [^SP BA HY] × GL
        if curr_eff == LineBreakClass::GL
            && !matches!(
                prev_eff,
                LineBreakClass::SP | LineBreakClass::BA | LineBreakClass::HY
            )
        {
            return (BreakOpportunity::Forbidden, "LB12a");
        }

        // LB13: × CL ; × CP ; × EX ; × IS ; × SY
        if matches!(
            curr_eff,
            LineBreakClass::CL
                | LineBreakClass::CP
                | LineBreakClass::EX
                | LineBreakClass::IS
                | LineBreakClass::SY
        ) {
            return (BreakOpportunity::Forbidden, "LB13");
        }

        // LB14: OP SP* ×
        if self.preceded_by_ignoring_sp_eff(i, raw_chars, effective_cls, LineBreakClass::OP) {
            return (BreakOpportunity::Forbidden, "LB14");
        }

        // LB15: QU SP* × OP
        if curr_eff == LineBreakClass::OP
            && self.preceded_by_ignoring_sp_eff(i, raw_chars, effective_cls, LineBreakClass::QU)
        {
            return (BreakOpportunity::Forbidden, "LB15");
        }

        // LB16: (CL | CP) SP* × NS
        if curr_eff == LineBreakClass::NS
            && self.preceded_by_cl_or_cp_sp(i, raw_chars, effective_cls)
        {
            return (BreakOpportunity::Forbidden, "LB16");
        }

        // LB17: B2 SP* × B2
        if curr_eff == LineBreakClass::B2
            && self.preceded_by_ignoring_sp_eff(i, raw_chars, effective_cls, LineBreakClass::B2)
        {
            return (BreakOpportunity::Forbidden, "LB17");
        }

        // LB18: SP ÷
        if prev_raw == LineBreakClass::SP {
            return (BreakOpportunity::Allowed, "LB18");
        }

        // LB19: × QU ; QU ×
        if prev_eff == LineBreakClass::QU || curr_eff == LineBreakClass::QU {
            return (BreakOpportunity::Forbidden, "LB19");
        }

        // LB20: ÷ CB ; CB ÷
        if prev_eff == LineBreakClass::CB || curr_eff == LineBreakClass::CB {
            return (BreakOpportunity::Allowed, "LB20");
        }

        // LB21: × BA ; × HY ; × NS ; BB ×
        if matches!(
            curr_eff,
            LineBreakClass::BA | LineBreakClass::HY | LineBreakClass::NS
        ) || prev_eff == LineBreakClass::BB
        {
            return (BreakOpportunity::Forbidden, "LB21");
        }

        // LB21a: HL (HY | BA) × [^HL]
        if i >= 2
            && matches!(prev_eff, LineBreakClass::HY | LineBreakClass::BA)
            && effective_cls[i - 2] == LineBreakClass::HL
            && curr_eff != LineBreakClass::HL
        {
            return (BreakOpportunity::Forbidden, "LB21a");
        }

        // LB21b: SY × HL
        if prev_eff == LineBreakClass::SY && curr_eff == LineBreakClass::HL {
            return (BreakOpportunity::Forbidden, "LB21b");
        }

        // LB22: × IN
        if curr_eff == LineBreakClass::IN {
            return (BreakOpportunity::Forbidden, "LB22");
        }

        // LB23: (AL | HL) × NU ; NU × (AL | HL)
        if (matches!(prev_eff, LineBreakClass::AL | LineBreakClass::HL)
            && curr_eff == LineBreakClass::NU)
            || (prev_eff == LineBreakClass::NU
                && matches!(curr_eff, LineBreakClass::AL | LineBreakClass::HL))
        {
            return (BreakOpportunity::Forbidden, "LB23");
        }

        // LB23a: PR × (ID | EB | EM) ; (ID | EB | EM) × PO
        if (prev_eff == LineBreakClass::PR
            && matches!(
                curr_eff,
                LineBreakClass::ID | LineBreakClass::EB | LineBreakClass::EM
            ))
            || (matches!(
                prev_eff,
                LineBreakClass::ID | LineBreakClass::EB | LineBreakClass::EM
            ) && curr_eff == LineBreakClass::PO)
        {
            return (BreakOpportunity::Forbidden, "LB23a");
        }

        // LB24: (PR | PO) × (AL | HL) ; (AL | HL) × (PR | PO)
        if (matches!(prev_eff, LineBreakClass::PR | LineBreakClass::PO)
            && matches!(curr_eff, LineBreakClass::AL | LineBreakClass::HL))
            || (matches!(prev_eff, LineBreakClass::AL | LineBreakClass::HL)
                && matches!(curr_eff, LineBreakClass::PR | LineBreakClass::PO))
        {
            return (BreakOpportunity::Forbidden, "LB24");
        }

        // LB25: Numbers (CL|CP)×(PO|PR), NU×(PO|PR), (PO|PR)×(OP? NU), (HY|IS|NU|SY)×NU
        if (matches!(
            prev_eff,
            LineBreakClass::CL | LineBreakClass::CP | LineBreakClass::NU
        ) && matches!(curr_eff, LineBreakClass::PO | LineBreakClass::PR))
            || (matches!(prev_eff, LineBreakClass::PO | LineBreakClass::PR)
                && curr_eff == LineBreakClass::NU)
            || (matches!(prev_eff, LineBreakClass::PO | LineBreakClass::PR)
                && curr_eff == LineBreakClass::OP
                && i + 1 < raw_chars.len()
                && effective_cls[i + 1] == LineBreakClass::NU)
            || (matches!(
                prev_eff,
                LineBreakClass::HY | LineBreakClass::IS | LineBreakClass::NU | LineBreakClass::SY
            ) && curr_eff == LineBreakClass::NU)
        {
            return (BreakOpportunity::Forbidden, "LB25");
        }

        // LB28: (AL | HL) × (AL | HL) (unless word-break: break-all is active)
        if !self.options.break_all
            && matches!(prev_eff, LineBreakClass::AL | LineBreakClass::HL)
            && matches!(curr_eff, LineBreakClass::AL | LineBreakClass::HL)
        {
            return (BreakOpportunity::Forbidden, "LB28");
        }

        // LB29: IS × (AL | HL)
        if prev_eff == LineBreakClass::IS
            && matches!(curr_eff, LineBreakClass::AL | LineBreakClass::HL)
        {
            return (BreakOpportunity::Forbidden, "LB29");
        }

        // LB30: (AL | HL | NU) × OP ; CP × (AL | HL | NU)
        if (matches!(
            prev_eff,
            LineBreakClass::AL | LineBreakClass::HL | LineBreakClass::NU
        ) && curr_eff == LineBreakClass::OP)
            || (prev_eff == LineBreakClass::CP
                && matches!(
                    curr_eff,
                    LineBreakClass::AL | LineBreakClass::HL | LineBreakClass::NU
                ))
        {
            return (BreakOpportunity::Forbidden, "LB30");
        }

        // LB30a: Odd-count RI × RI (flag pairs stay together, break allowed between consecutive flag pairs)
        if prev_eff == LineBreakClass::RI && curr_eff == LineBreakClass::RI {
            if ri_count[i - 1] % 2 == 1 {
                return (BreakOpportunity::Forbidden, "LB30a");
            }
            return (BreakOpportunity::Allowed, "LB30a");
        }

        // LB30b: EB × EM
        if prev_eff == LineBreakClass::EB && curr_eff == LineBreakClass::EM {
            return (BreakOpportunity::Forbidden, "LB30b");
        }

        // Dictionary-assisted Thai/Lao (SA) segmentation:
        // Within an SA span (using effective classes so combining marks stay attached to base),
        // permit breaks ONLY at dictionary/syllable boundaries!
        if prev_eff == LineBreakClass::SA && curr_eff == LineBreakClass::SA {
            if self.options.enable_thai_lao_dict {
                if sa_allowed_bytes.contains(&byte_off) {
                    return (BreakOpportunity::Allowed, "SA-Dict");
                }
                return (BreakOpportunity::Forbidden, "SA-Join");
            }
            return (BreakOpportunity::Forbidden, "SA");
        }

        // CSS word-break: keep-all inhibits breaks between adjacent ID characters
        if self.options.keep_all
            && prev_eff == LineBreakClass::ID
            && curr_eff == LineBreakClass::ID
        {
            return (BreakOpportunity::Forbidden, "KeepAll");
        }

        if cjk_protected_bytes.contains(&byte_off) {
            return (BreakOpportunity::Forbidden, "CJK-Phrase");
        }

        // Kinsoku fallback safety: never allow line-end-prohibited opener to break right after,
        // or line-start-prohibited closer to break right before.
        let prev_ch = raw_chars[i - 1].2;
        let curr_ch = raw_chars[i].2;
        if KinsokuRules::is_line_end_prohibited(prev_ch, self.options.kinsoku_level)
            || KinsokuRules::is_line_start_prohibited(curr_ch, self.options.kinsoku_level)
        {
            return (BreakOpportunity::Forbidden, "Kinsoku");
        }

        // LB31: ALL ÷
        (BreakOpportunity::Allowed, "LB31")
    }

    fn preceded_by_ignoring_sp(
        &self,
        i: usize,
        raw_chars: &[(usize, usize, char, LineBreakClass)],
        target: LineBreakClass,
    ) -> bool {
        let mut j = i;
        while j > 0 {
            j -= 1;
            if raw_chars[j].3 == LineBreakClass::SP {
                continue;
            }
            return raw_chars[j].3 == target;
        }
        false
    }

    fn preceded_by_ignoring_sp_eff(
        &self,
        i: usize,
        raw_chars: &[(usize, usize, char, LineBreakClass)],
        effective_cls: &[LineBreakClass],
        target: LineBreakClass,
    ) -> bool {
        let mut j = i;
        while j > 0 {
            j -= 1;
            if raw_chars[j].3 == LineBreakClass::SP {
                continue;
            }
            return effective_cls[j] == target;
        }
        false
    }

    fn preceded_by_cl_or_cp_sp(
        &self,
        i: usize,
        raw_chars: &[(usize, usize, char, LineBreakClass)],
        effective_cls: &[LineBreakClass],
    ) -> bool {
        let mut j = i;
        while j > 0 {
            j -= 1;
            if raw_chars[j].3 == LineBreakClass::SP {
                continue;
            }
            return matches!(effective_cls[j], LineBreakClass::CL | LineBreakClass::CP);
        }
        false
    }

    /// Returns the [`BreakOpportunity`] at a specific byte boundary inside `text`.
    pub fn opportunity_at(&self, text: &str, byte_offset: usize) -> BreakOpportunity {
        if byte_offset == 0 {
            return BreakOpportunity::Forbidden;
        }
        for pt in self.breaks(text) {
            if pt.byte_offset == byte_offset {
                return pt.opportunity;
            }
        }
        BreakOpportunity::Forbidden
    }

    /// Finds the next allowed or mandatory break point strictly after `from_byte`.
    pub fn next_break(&self, text: &str, from_byte: usize) -> Option<LineBreakPoint> {
        self.breaks(text)
            .into_iter()
            .find(|pt| pt.byte_offset > from_byte && pt.opportunity != BreakOpportunity::Forbidden)
    }

    /// Splits `text` into segments at all [`BreakOpportunity::Mandatory`] boundaries.
    pub fn split_hard_lines<'a>(&self, text: &'a str) -> Vec<&'a str> {
        let mut out = Vec::new();
        let mut start = 0usize;
        for pt in self.breaks(text) {
            if pt.opportunity == BreakOpportunity::Mandatory {
                out.push(&text[start..pt.byte_offset]);
                start = pt.byte_offset;
            }
        }
        if start < text.len() {
            out.push(&text[start..]);
        }
        out
    }
}

// ============================================================================
// SECTION 3: SCRIPT RUN SEGMENTATION (UAX #24) & LIANG PATTERN HYPHENATION
// ============================================================================

/// Unicode Script property values per UAX #24 (`Scripts.txt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UnicodeScript {
    Common,
    Inherited,
    Unknown,
    Latin,
    Greek,
    Cyrillic,
    Armenian,
    Hebrew,
    Arabic,
    Syriac,
    Thaana,
    Nko,
    Samaritan,
    Mandaic,
    Devanagari,
    Bengali,
    Gurmukhi,
    Gujarati,
    Oriya,
    Tamil,
    Telugu,
    Kannada,
    Malayalam,
    Sinhala,
    Thai,
    Lao,
    Tibetan,
    Myanmar,
    Georgian,
    Hangul,
    Ethiopic,
    Cherokee,
    CanadianAboriginal,
    Ogham,
    Runic,
    Khmer,
    Mongolian,
    Hiragana,
    Katakana,
    Bopomofo,
    Han,
    Yi,
    OldItalic,
    Gothic,
    Deseret,
    Tagalog,
    Hanunoo,
    Buhid,
    Tagbanwa,
    Limbu,
    TaiLe,
    NewTaiLue,
    Buginese,
    Glagolitic,
    Tifinagh,
    SylotiNagri,
    OldPersian,
    Kharoshthi,
    Balinese,
    Cuneiform,
    Phoenician,
    PhagsPa,
    OlChiki,
    Javanese,
    Sundanese,
    Batak,
    Brahmi,
    Adlam,
    Osmanya,
    Braille,
}

impl UnicodeScript {
    /// Returns the primary OpenType 4-byte script tag (e.g., `b"latn"`, `b"arab"`, `b"dev2"`).
    pub const fn opentype_tag(self) -> [u8; 4] {
        match self {
            Self::Common | Self::Inherited | Self::Unknown => *b"DFLT",
            Self::Latin => *b"latn",
            Self::Greek => *b"grek",
            Self::Cyrillic => *b"cyrl",
            Self::Armenian => *b"armn",
            Self::Hebrew => *b"hebr",
            Self::Arabic => *b"arab",
            Self::Syriac => *b"syrc",
            Self::Thaana => *b"thaa",
            Self::Nko => *b"nko ",
            Self::Samaritan => *b"samr",
            Self::Mandaic => *b"mand",
            Self::Devanagari => *b"dev2",
            Self::Bengali => *b"bng2",
            Self::Gurmukhi => *b"gur2",
            Self::Gujarati => *b"gjr2",
            Self::Oriya => *b"ory2",
            Self::Tamil => *b"tml2",
            Self::Telugu => *b"tel2",
            Self::Kannada => *b"knd2",
            Self::Malayalam => *b"mlm2",
            Self::Sinhala => *b"sinh",
            Self::Thai => *b"thai",
            Self::Lao => *b"lao ",
            Self::Tibetan => *b"tibt",
            Self::Myanmar => *b"mym2",
            Self::Georgian => *b"geor",
            Self::Hangul => *b"hang",
            Self::Ethiopic => *b"ethi",
            Self::Cherokee => *b"cher",
            Self::CanadianAboriginal => *b"cans",
            Self::Ogham => *b"ogam",
            Self::Runic => *b"runr",
            Self::Khmer => *b"khmr",
            Self::Mongolian => *b"mong",
            Self::Hiragana | Self::Katakana => *b"kana",
            Self::Bopomofo => *b"bopo",
            Self::Han => *b"hani",
            Self::Yi => *b"yi  ",
            Self::OldItalic => *b"ital",
            Self::Gothic => *b"goth",
            Self::Deseret => *b"dsrt",
            Self::Tagalog => *b"tglg",
            Self::Hanunoo => *b"hano",
            Self::Buhid => *b"buhd",
            Self::Tagbanwa => *b"tagb",
            Self::Limbu => *b"limb",
            Self::TaiLe => *b"tale",
            Self::NewTaiLue => *b"talu",
            Self::Buginese => *b"bugi",
            Self::Glagolitic => *b"glag",
            Self::Tifinagh => *b"tfng",
            Self::SylotiNagri => *b"sylo",
            Self::OldPersian => *b"xpeo",
            Self::Kharoshthi => *b"khar",
            Self::Balinese => *b"bali",
            Self::Cuneiform => *b"xsux",
            Self::Phoenician => *b"phnx",
            Self::PhagsPa => *b"phag",
            Self::OlChiki => *b"olck",
            Self::Javanese => *b"java",
            Self::Sundanese => *b"sund",
            Self::Batak => *b"batk",
            Self::Brahmi => *b"brah",
            Self::Adlam => *b"adlm",
            Self::Osmanya => *b"osma",
            Self::Braille => *b"brai",
        }
    }

    /// Returns `true` if this script is inherently right-to-left.
    #[inline]
    pub const fn is_rtl_default(self) -> bool {
        matches!(
            self,
            Self::Hebrew
                | Self::Arabic
                | Self::Syriac
                | Self::Thaana
                | Self::Nko
                | Self::Samaritan
                | Self::Mandaic
                | Self::Kharoshthi
                | Self::Phoenician
                | Self::Adlam
        )
    }

    /// Returns `true` if this script requires complex shaping (cursive joining or cluster reordering).
    #[inline]
    pub const fn is_complex_shaping(self) -> bool {
        matches!(
            self,
            Self::Arabic
                | Self::Syriac
                | Self::Nko
                | Self::Thaana
                | Self::Devanagari
                | Self::Bengali
                | Self::Gurmukhi
                | Self::Gujarati
                | Self::Oriya
                | Self::Tamil
                | Self::Telugu
                | Self::Kannada
                | Self::Malayalam
                | Self::Sinhala
                | Self::Thai
                | Self::Lao
                | Self::Tibetan
                | Self::Myanmar
                | Self::Khmer
                | Self::Mongolian
                | Self::Hangul
        )
    }

    /// Returns `true` if characters of this script default to upright orientation in vertical CJK layout.
    #[inline]
    pub const fn prefers_vertical_upright(self) -> bool {
        matches!(
            self,
            Self::Han | Self::Hiragana | Self::Katakana | Self::Bopomofo | Self::Hangul | Self::Yi
        )
    }

    /// Returns `true` if the script is concrete (neither `Common`, `Inherited`, nor `Unknown`).
    #[inline]
    pub const fn is_explicit(self) -> bool {
        !matches!(self, Self::Common | Self::Inherited | Self::Unknown)
    }
}

/// Classifies a Unicode scalar value into its UAX #24 [`UnicodeScript`].
pub fn unicode_script(c: char) -> UnicodeScript {
    let cp = c as u32;
    match cp {
        // Common ASCII & Punctuation
        0x0000..=0x0040 | 0x005B..=0x0060 | 0x007B..=0x00A9 | 0x00AB..=0x00B9 | 0x00BB..=0x00BF => {
            UnicodeScript::Common
        }
        0x00D7 | 0x00F7 => UnicodeScript::Common,
        // Latin
        0x0041..=0x005A | 0x0061..=0x007A | 0x00AA | 0x00BA | 0x00C0..=0x00D6 | 0x00D8..=0x00F6 | 0x00F8..=0x02B8 | 0x02E0..=0x02E4 | 0x1D00..=0x1DBF | 0x1E00..=0x1EFF | 0x2071 | 0x207F | 0x2090..=0x209C | 0x212A..=0x212B | 0x2132 | 0x214E | 0x2160..=0x2188 | 0x2C60..=0x2C7F | 0xA722..=0xA787 | 0xA78B..=0xA7CA | 0xA7F2..=0xA7FF | 0xAB30..=0xAB6B | 0xFB00..=0xFB06 | 0xFF21..=0xFF3A | 0xFF41..=0xFF5A => {
            UnicodeScript::Latin
        }
        0x02B9..=0x02DF | 0x02E5..=0x02FF => UnicodeScript::Common,
        // Combining Diacritical Marks -> Inherited
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0xE0100..=0xE01EF => {
            UnicodeScript::Inherited
        }
        // Greek & Coptic
        0x0370..=0x0373 | 0x0375..=0x0377 | 0x037A..=0x037D | 0x037F | 0x0384 | 0x0386 | 0x0388..=0x03FF | 0x1F00..=0x1FFF => {
            UnicodeScript::Greek
        }
        0x0374 | 0x037E | 0x0385 | 0x0387 => UnicodeScript::Common,
        // Cyrillic
        0x0400..=0x0484 | 0x0487..=0x052F | 0x1C80..=0x1C88 | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => {
            UnicodeScript::Cyrillic
        }
        0x0485..=0x0486 => UnicodeScript::Inherited,
        // Armenian
        0x0530..=0x058F | 0xFB13..=0xFB17 => UnicodeScript::Armenian,
        // Hebrew
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => UnicodeScript::Hebrew,
        // Arabic
        0x060C | 0x061B | 0x061C | 0x061F | 0x0640 | 0x066D | 0x06DD => {
            // Note: U+0640, U+060C etc. are Common in UAX #24 with Arabic in Script_Extensions,
            // while core Arabic letters & Presentation Forms are Arabic.
            if cp == 0x061C || cp == 0x066D {
                UnicodeScript::Arabic
            } else {
                UnicodeScript::Common
            }
        }
        0x0600..=0x06FF | 0x0750..=0x077F | 0x0870..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF | 0x1EE00..=0x1EEFF => {
            UnicodeScript::Arabic
        }
        // Syriac, Thaana, N'Ko, Samaritan, Mandaic
        0x0700..=0x074F | 0x0860..=0x086A => UnicodeScript::Syriac,
        0x0780..=0x07BF => UnicodeScript::Thaana,
        0x07C0..=0x07FF => UnicodeScript::Nko,
        0x0800..=0x083F => UnicodeScript::Samaritan,
        0x0840..=0x085F => UnicodeScript::Mandaic,
        // Indic Scripts
        0x0964..=0x0965 => UnicodeScript::Common, // Danda / Double Danda
        0x0900..=0x097F | 0xA8E0..=0xA8FF => UnicodeScript::Devanagari,
        0x0980..=0x09FF => UnicodeScript::Bengali,
        0x0A00..=0x0A7F => UnicodeScript::Gurmukhi,
        0x0A80..=0x0AFF => UnicodeScript::Gujarati,
        0x0B00..=0x0B7F => UnicodeScript::Oriya,
        0x0B80..=0x0BFF => UnicodeScript::Tamil,
        0x0C00..=0x0C7F => UnicodeScript::Telugu,
        0x0C80..=0x0CFF => UnicodeScript::Kannada,
        0x0D00..=0x0D7F => UnicodeScript::Malayalam,
        0x0D80..=0x0DFF => UnicodeScript::Sinhala,
        // Thai, Lao, Tibetan, Myanmar
        0x0E3F => UnicodeScript::Common,
        0x0E00..=0x0E7F => UnicodeScript::Thai,
        0x0E80..=0x0EFF => UnicodeScript::Lao,
        0x0F00..=0x0FFF => UnicodeScript::Tibetan,
        0x1000..=0x109F | 0xAA60..=0xAA7F | 0xA9E0..=0xA9FF => UnicodeScript::Myanmar,
        // Georgian, Hangul Jamo, Ethiopic, Cherokee, Canadian Aboriginal, Ogham, Runic
        0x10A0..=0x10FF | 0x1C90..=0x1CBF | 0x2D00..=0x2D2F => UnicodeScript::Georgian,
        0x1100..=0x11FF | 0x3131..=0x318E | 0xA960..=0xA97C | 0xAC00..=0xD7FB => {
            UnicodeScript::Hangul
        }
        0x1200..=0x139F | 0x2D80..=0x2DDF | 0xAB00..=0xAB2F => UnicodeScript::Ethiopic,
        0x13A0..=0x13FF | 0xAB70..=0xABBF => UnicodeScript::Cherokee,
        0x1400..=0x167F | 0x18B0..=0x18FF => UnicodeScript::CanadianAboriginal,
        0x1680..=0x169F => UnicodeScript::Ogham,
        0x16A0..=0x16FF => UnicodeScript::Runic,
        // Tagalog, Hanunoo, Buhid, Tagbanwa, Khmer, Mongolian
        0x1700..=0x171F => UnicodeScript::Tagalog,
        0x1720..=0x173F => UnicodeScript::Hanunoo,
        0x1740..=0x175F => UnicodeScript::Buhid,
        0x1760..=0x177F => UnicodeScript::Tagbanwa,
        0x1780..=0x17FF | 0x19E0..=0x19FF => UnicodeScript::Khmer,
        0x1800..=0x18AF => UnicodeScript::Mongolian,
        // Limbu, Tai Le, New Tai Lue, Buginese, Ol Chiki, Javanese, Sundanese, Batak
        0x1900..=0x194F => UnicodeScript::Limbu,
        0x1950..=0x197F => UnicodeScript::TaiLe,
        0x1980..=0x19DF => UnicodeScript::NewTaiLue,
        0x1A00..=0x1A1F => UnicodeScript::Buginese,
        0x1C50..=0x1C7F => UnicodeScript::OlChiki,
        0xA980..=0xA9DF => UnicodeScript::Javanese,
        0x1B80..=0x1BBF => UnicodeScript::Sundanese,
        0x1BC0..=0x1BFF => UnicodeScript::Batak,
        // General Punctuation, Symbols, Emoji -> Common (except ZWJ/ZWNJ which are Inherited)
        0x200C..=0x200D => UnicodeScript::Inherited,
        0x2000..=0x27FF | 0x2900..=0x2BFF | 0x1F000..=0x1FAFF => UnicodeScript::Common,
        0x2800..=0x28FF => UnicodeScript::Braille,
        0x2C00..=0x2C5F => UnicodeScript::Glagolitic,
        0x2D30..=0x2D7F => UnicodeScript::Tifinagh,
        // CJK Radicals, Symbols, Hiragana, Katakana, Bopomofo, Han, Yi
        0x2E80..=0x2FDF => UnicodeScript::Han,
        0x3000..=0x3004 | 0x3006 | 0x3008..=0x3020 | 0x3030..=0x3037 | 0x303C..=0x303F | 0x30A0 | 0x30FB | 0x30FC => {
            UnicodeScript::Common
        }
        0x3005 | 0x3007 | 0x3021..=0x3029 | 0x3038..=0x303B | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x323AF => {
            UnicodeScript::Han
        }
        0x302A..=0x302D | 0x3099..=0x309A => UnicodeScript::Inherited,
        0x3041..=0x3096 | 0x309D..=0x309F => UnicodeScript::Hiragana,
        0x309B..=0x309C => UnicodeScript::Common,
        0x30A1..=0x30FA | 0x30FD..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D => {
            UnicodeScript::Katakana
        }
        0x3105..=0x312F | 0x31A0..=0x31BF => UnicodeScript::Bopomofo,
        0xA000..=0xA4CF => UnicodeScript::Yi,
        0xA800..=0xA82F => UnicodeScript::SylotiNagri,
        0xA840..=0xA87F => UnicodeScript::PhagsPa,
        0x1B00..=0x1B7F => UnicodeScript::Balinese,
        // Historic & SMP scripts
        0x10300..=0x1032F => UnicodeScript::OldItalic,
        0x10330..=0x1034F => UnicodeScript::Gothic,
        0x103A0..=0x103DF => UnicodeScript::OldPersian,
        0x10400..=0x1044F => UnicodeScript::Deseret,
        0x10480..=0x104AF => UnicodeScript::Osmanya,
        0x10900..=0x1091F => UnicodeScript::Phoenician,
        0x10A00..=0x10A5F => UnicodeScript::Kharoshthi,
        0x11000..=0x1107F => UnicodeScript::Brahmi,
        0x12000..=0x123FF => UnicodeScript::Cuneiform,
        0x1E900..=0x1E95F => UnicodeScript::Adlam,
        0xFE10..=0xFE1F | 0xFE30..=0xFE6F | 0xFF00..=0xFF20 | 0xFF3B..=0xFF40 | 0xFF5B..=0xFF65 | 0xFFE0..=0xFFFF => {
            UnicodeScript::Common
        }
        _ => UnicodeScript::Unknown,
    }
}

/// Returns the UAX #24 `Script_Extensions` set for shared punctuation, marks, and joiners.
pub fn script_extensions(c: char) -> &'static [UnicodeScript] {
    match c {
        // Arabic comma, semicolon, question mark, tatweel
        '\u{060C}' | '\u{061B}' | '\u{061F}' => &[
            UnicodeScript::Arabic,
            UnicodeScript::Syriac,
            UnicodeScript::Thaana,
            UnicodeScript::Nko,
        ],
        '\u{0640}' => &[
            UnicodeScript::Arabic,
            UnicodeScript::Syriac,
            UnicodeScript::Mandaic,
            UnicodeScript::Adlam,
        ],
        // Devanagari Danda / Double Danda shared across Indic scripts
        '\u{0964}' | '\u{0965}' => &[
            UnicodeScript::Devanagari,
            UnicodeScript::Bengali,
            UnicodeScript::Gurmukhi,
            UnicodeScript::Gujarati,
            UnicodeScript::Oriya,
            UnicodeScript::Tamil,
            UnicodeScript::Telugu,
            UnicodeScript::Kannada,
            UnicodeScript::Malayalam,
            UnicodeScript::Sinhala,
        ],
        // CJK prolonged mark & kana iteration marks
        '\u{30FC}' => &[UnicodeScript::Hiragana, UnicodeScript::Katakana],
        '\u{3001}' | '\u{3002}' | '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301B}' | '\u{30FB}' => &[
            UnicodeScript::Han,
            UnicodeScript::Hiragana,
            UnicodeScript::Katakana,
            UnicodeScript::Hangul,
            UnicodeScript::Bopomofo,
        ],
        _ => &[],
    }
}

/// A homogeneous script run produced by [`ScriptRunIterator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRun<'a> {
    /// Text slice belonging to this script run.
    pub text: &'a str,
    /// Byte start offset in the input string.
    pub byte_start: usize,
    /// Exclusive byte end offset in the input string.
    pub byte_end: usize,
    /// Resolved [`UnicodeScript`] for this run.
    pub script: UnicodeScript,
}

/// UAX #24 / UTR #24 Script Run Segmenter resolving `Common` and `Inherited` across spans
/// and matching paired-bracket scripts.
#[derive(Debug, Clone)]
pub struct ScriptRunIterator<'a> {
    text: &'a str,
    chars: Vec<(usize, usize, char, UnicodeScript)>,
    resolved_scripts: Vec<UnicodeScript>,
    cursor: usize,
}

impl<'a> ScriptRunIterator<'a> {
    /// Constructs a new [`ScriptRunIterator`] over `text`.
    pub fn new(text: &'a str) -> Self {
        let chars: Vec<(usize, usize, char, UnicodeScript)> = text
            .char_indices()
            .map(|(off, ch)| (off, ch.len_utf8(), ch, unicode_script(ch)))
            .collect();
        let resolved_scripts = Self::resolve_all(&chars);
        Self {
            text,
            chars,
            resolved_scripts,
            cursor: 0,
        }
    }

    /// Collects all resolved script runs into a `Vec`.
    pub fn collect_runs(self) -> Vec<ScriptRun<'a>> {
        self.collect()
    }

    fn resolve_all(chars: &[(usize, usize, char, UnicodeScript)]) -> Vec<UnicodeScript> {
        let n = chars.len();
        if n == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(n);
        let mut current = UnicodeScript::Common;
        let mut bracket_stack: Vec<(char, UnicodeScript)> = Vec::new();

        for (i, &(_, _, ch, raw_script)) in chars.iter().enumerate() {
            if raw_script.is_explicit() {
                // If we started with Common/Inherited and now found the first explicit script,
                // retro-assign leading Common/Inherited characters (unless bracketed differently).
                if current == UnicodeScript::Common {
                    for item in out.iter_mut() {
                        if *item == UnicodeScript::Common {
                            *item = raw_script;
                        }
                    }
                    for (_, b_script) in bracket_stack.iter_mut() {
                        if *b_script == UnicodeScript::Common {
                            *b_script = raw_script;
                        }
                    }
                }
                current = raw_script;
                out.push(raw_script);
                continue;
            }

            // Handle paired brackets per UTR #24: closing bracket inherits its opener's script.
            match bidi_paired_bracket(ch) {
                BidiPairedBracketType::Open(expected_close) => {
                    let eff = if current.is_explicit() {
                        current
                    } else {
                        Self::lookahead_explicit(chars, i + 1).unwrap_or(UnicodeScript::Common)
                    };
                    if bracket_stack.len() < 64 {
                        bracket_stack.push((canonical_bracket(expected_close), eff));
                    }
                    current = eff;
                    out.push(eff);
                    continue;
                }
                BidiPairedBracketType::Close(_) => {
                    let canon = canonical_bracket(ch);
                    if let Some(pos) = bracket_stack.iter().rposition(|&(exp, _)| exp == canon) {
                        let (_, open_script) = bracket_stack[pos];
                        bracket_stack.truncate(pos);
                        if open_script.is_explicit() {
                            current = open_script;
                            out.push(open_script);
                            continue;
                        }
                    }
                }
                BidiPairedBracketType::None => {}
            }

            // Check Script_Extensions if current run is incompatible with this shared character.
            let ext = script_extensions(ch);
            if !ext.is_empty()
                && current.is_explicit()
                && !ext.contains(&current)
                && let Some(next_exp) = Self::lookahead_explicit(chars, i + 1)
                && ext.contains(&next_exp)
            {
                current = next_exp;
                out.push(next_exp);
                continue;
            }

            if current.is_explicit() {
                out.push(current);
            } else {
                let la = Self::lookahead_explicit(chars, i + 1).unwrap_or(UnicodeScript::Latin);
                out.push(la);
            }
        }

        // Normalize any leftover Common/Inherited/Unknown to Latin fallback for shaping safety.
        for s in out.iter_mut() {
            if !s.is_explicit() {
                *s = UnicodeScript::Latin;
            }
        }
        out
    }

    fn lookahead_explicit(
        chars: &[(usize, usize, char, UnicodeScript)],
        start: usize,
    ) -> Option<UnicodeScript> {
        chars[start..]
            .iter()
            .map(|&(_, _, _, s)| s)
            .find(|&s| s.is_explicit())
    }
}

impl<'a> Iterator for ScriptRunIterator<'a> {
    type Item = ScriptRun<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.cursor >= self.chars.len() {
            return None;
        }
        let start = self.cursor;
        let run_script = self.resolved_scripts[start];
        let mut end = start + 1;
        while end < self.chars.len() && self.resolved_scripts[end] == run_script {
            end += 1;
        }
        self.cursor = end;
        let byte_start = self.chars[start].0;
        let last = self.chars[end - 1];
        let byte_end = last.0 + last.1;
        Some(ScriptRun {
            text: &self.text[byte_start..byte_end],
            byte_start,
            byte_end,
            script: run_script,
        })
    }
}

/// Built-in language presets for [`LineHyphenator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HyphenationLanguage {
    /// US English (`en-US`) Liang patterns & exception dictionary.
    #[default]
    EnglishUs,
    /// German (`de-1996`) Liang patterns.
    German,
    /// French (`fr`) Liang patterns.
    French,
    /// Empty custom pattern set (populated manually via [`LineHyphenator::load_patterns`]).
    Custom,
}

#[derive(Debug, Clone)]
struct LiangPattern {
    /// Lowercase character sequence without digits (may start/end with `.`).
    letters: String,
    /// Priority levels of length `letters.chars().count() + 1`.
    levels: Vec<u8>,
}

/// Knuth-Liang pattern hyphenation engine.
#[derive(Debug, Clone)]
pub struct LineHyphenator {
    language: HyphenationLanguage,
    /// Patterns indexed by their first character (or `'.'` for start-anchored patterns).
    patterns_by_first: HashMap<char, Vec<LiangPattern>>,
    /// Exact lowercase word -> byte offsets of allowed hyphenation points.
    exceptions: HashMap<String, Vec<usize>>,
    /// Minimum leading characters before first hyphen (`hyphmin` left, default 2).
    pub min_left_chars: usize,
    /// Minimum trailing characters after last hyphen (`hyphmin` right, default 3).
    pub min_right_chars: usize,
}

impl Default for LineHyphenator {
    fn default() -> Self {
        Self::new(HyphenationLanguage::EnglishUs)
    }
}

impl LineHyphenator {
    /// Creates a [`LineHyphenator`] preloaded with patterns for `language`.
    pub fn new(language: HyphenationLanguage) -> Self {
        let mut h = Self {
            language,
            patterns_by_first: HashMap::new(),
            exceptions: HashMap::new(),
            min_left_chars: 2,
            min_right_chars: 2,
        };
        match language {
            HyphenationLanguage::EnglishUs => {
                let _ = h.load_patterns(ENGLISH_US_LIANG_PATTERNS);
                h.load_english_exceptions();
            }
            HyphenationLanguage::German => {
                let _ = h.load_patterns(GERMAN_LIANG_PATTERNS);
            }
            HyphenationLanguage::French => {
                let _ = h.load_patterns(FRENCH_LIANG_PATTERNS);
            }
            HyphenationLanguage::Custom => {}
        }
        h
    }

    /// Returns the configured [`HyphenationLanguage`].
    pub fn language(&self) -> HyphenationLanguage {
        self.language
    }

    /// Parses and inserts a slice of TeX-format Liang patterns (e.g. `".ach4"`, `"hy3p"`, `"3tion."`).
    pub fn load_patterns(&mut self, patterns: &[&str]) -> Result<(), IntlLayoutError> {
        for &raw in patterns {
            let parsed = Self::parse_pattern(raw)?;
            if let Some(first) = parsed.letters.chars().next() {
                self.patterns_by_first
                    .entry(first)
                    .or_default()
                    .push(parsed);
            }
        }
        Ok(())
    }

    /// Adds an explicit hyphenation exception using `'-'` markers (e.g. `"as-so-ciate"` or `"algor-ithm"`).
    pub fn add_exception(&mut self, hyphenated_word: &str) {
        let mut clean = String::new();
        let mut offsets = Vec::new();
        for ch in hyphenated_word.chars() {
            if ch == '-' {
                if !clean.is_empty() {
                    offsets.push(clean.len());
                }
            } else {
                for lc in ch.to_lowercase() {
                    clean.push(lc);
                }
            }
        }
        if !clean.is_empty() {
            self.exceptions.insert(clean, offsets);
        }
    }

    fn load_english_exceptions(&mut self) {
        let exc = [
            "as-so-ciate",
            "as-so-ciates",
            "dec-li-na-tion",
            "oblig-a-tory",
            "phil-an-thropic",
            "present",
            "presents",
            "project",
            "projects",
            "reci-procity",
            "recog-nize",
            "re-form-ing",
            "ta-ble",
            "ta-bles",
            "al-go-rithm",
            "al-go-rithms",
            "hy-phen-a-tion",
            "in-ter-na-tion-al",
            "ty-pog-ra-phy",
            "in-for-ma-tion",
            "com-put-er",
            "com-put-ers",
            "de-vel-op-ment",
            "im-ple-men-ta-tion",
            "ar-chi-tec-ture",
            "doc-u-men-ta-tion",
            "con-fig-u-ra-tion",
            "per-for-mance",
            "uni-code",
            "ren-der-ing",
            "lay-out",
        ];
        for e in exc {
            self.add_exception(e);
        }
    }

    fn parse_pattern(raw: &str) -> Result<LiangPattern, IntlLayoutError> {
        if raw.is_empty() {
            return Err(IntlLayoutError::InvalidHyphenationPattern(raw.to_string()));
        }
        let mut letters = String::new();
        let mut levels: Vec<u8> = Vec::new();
        let mut pending_digit: Option<u8> = None;

        for ch in raw.chars() {
            if let Some(d) = ch.to_digit(10) {
                if pending_digit.is_some() {
                    return Err(IntlLayoutError::InvalidHyphenationPattern(raw.to_string()));
                }
                pending_digit = Some(d as u8);
            } else if ch == '.' || ch.is_alphabetic() {
                levels.push(pending_digit.take().unwrap_or(0));
                for lc in ch.to_lowercase() {
                    letters.push(lc);
                }
            } else {
                return Err(IntlLayoutError::InvalidHyphenationPattern(raw.to_string()));
            }
        }
        levels.push(pending_digit.unwrap_or(0));

        if letters.is_empty() {
            return Err(IntlLayoutError::InvalidHyphenationPattern(raw.to_string()));
        }

        Ok(LiangPattern { letters, levels })
    }

    /// Computes valid UTF-8 byte offsets inside `word` where soft hyphens may be placed.
    pub fn hyphenate_word(&self, word: &str) -> Vec<usize> {
        let orig_chars: Vec<(usize, char)> = word.char_indices().collect();
        let char_count = orig_chars.len();
        if char_count < self.min_left_chars + self.min_right_chars {
            return Vec::new();
        }
        if !word.chars().all(|c| c.is_alphabetic()) {
            return Vec::new();
        }

        let lower: String = word.to_lowercase();
        if let Some(exc_offsets) = self.exceptions.get(&lower) {
            // Map exception byte offsets safely (works identically for ASCII & matching lengths)
            if lower.len() == word.len() {
                return exc_offsets
                    .iter()
                    .copied()
                    .filter(|&off| {
                        let left_chars = word[..off].chars().count();
                        let right_chars = char_count.saturating_sub(left_chars);
                        left_chars >= self.min_left_chars && right_chars >= self.min_right_chars
                    })
                    .collect();
            }
        }

        // Build `.word.` delimited lowercase char slice.
        let mut padded_chars: Vec<char> = Vec::with_capacity(char_count + 2);
        padded_chars.push('.');
        for ch in lower.chars() {
            padded_chars.push(ch);
        }
        padded_chars.push('.');

        let m = padded_chars.len();
        let mut scores = vec![0u8; m + 1];

        for start in 0..m {
            let first = padded_chars[start];
            if let Some(pats) = self.patterns_by_first.get(&first) {
                for pat in pats {
                    let pat_len = pat.letters.chars().count();
                    if start + pat_len > m {
                        continue;
                    }
                    let mut matches = true;
                    for (k, p_ch) in pat.letters.chars().enumerate() {
                        if padded_chars[start + k] != p_ch {
                            matches = false;
                            break;
                        }
                    }
                    if matches {
                        for (k, &lvl) in pat.levels.iter().enumerate() {
                            if lvl > scores[start + k] {
                                scores[start + k] = lvl;
                            }
                        }
                    }
                }
            }
        }

        // Boundary k inside `word` (1..char_count) corresponds to `padded_chars` index `k + 1`.
        let mut points = Vec::new();
        for char_idx in self.min_left_chars..=(char_count - self.min_right_chars) {
            let score = scores[char_idx + 1];
            if score & 1 == 1 {
                points.push(orig_chars[char_idx].0);
            }
        }
        points
    }

    /// Splits `word` into hyphenation segments at all permitted hyphenation points.
    pub fn hyphenate_segments<'a>(&self, word: &'a str) -> Vec<&'a str> {
        let pts = self.hyphenate_word(word);
        if pts.is_empty() {
            return vec![word];
        }
        let mut out = Vec::with_capacity(pts.len() + 1);
        let mut prev = 0usize;
        for pt in pts {
            out.push(&word[prev..pt]);
            prev = pt;
        }
        out.push(&word[prev..]);
        out
    }

    /// Scans `text` for alphabetic word tokens and returns all hyphenation byte offsets in `text`.
    pub fn hyphenation_points_in_text(&self, text: &str) -> Vec<usize> {
        let mut out = Vec::new();
        let mut word_start: Option<usize> = None;

        for (byte_off, ch) in text.char_indices() {
            if ch.is_alphabetic() {
                if word_start.is_none() {
                    word_start = Some(byte_off);
                }
            } else if let Some(ws) = word_start.take() {
                let word = &text[ws..byte_off];
                for rel in self.hyphenate_word(word) {
                    out.push(ws + rel);
                }
            }
        }
        if let Some(ws) = word_start {
            let word = &text[ws..];
            for rel in self.hyphenate_word(word) {
                out.push(ws + rel);
            }
        }
        out
    }
}

/// Curated US English (`en-US`) Knuth-Liang hyphenation patterns.
const ENGLISH_US_LIANG_PATTERNS: &[&str] = &[
    ".ab3ol", ".ac4a", ".ach4", ".ad4der", ".af1t", ".al3t", ".am5at", ".an5c", ".ang4",
    ".anti1", ".ar5s", ".as5c", ".auto1", ".ba4l", ".be3h", ".bi2", ".bio1", ".br4",
    ".ca4b", ".ce4", ".ch4", ".co2", ".com5p", ".con3", ".cu4", ".de4c", ".de5f", ".di4a",
    ".dis1", ".do4", ".du4", ".dy5n", ".ec5o", ".ef4", ".el3e", ".em3p", ".en1", ".ex1",
    ".fa4", ".fi4", ".fo4", ".fr4", ".fu4", ".ga4", ".ge4", ".go4", ".gr4", ".ha4",
    ".he4l", ".hi4", ".ho4", ".hy3p", ".il4", ".im1", ".in1", ".inter1", ".ir4", ".is4",
    ".ja4", ".ju4", ".ke4", ".ki4", ".kn4", ".la4", ".le4", ".li4", ".lo4", ".ma4",
    ".me4", ".mi4", ".micro1", ".mid1", ".mis1", ".mo4", ".mu4", ".multi1", ".na4", ".ne4",
    ".ni4", ".no4", ".non1", ".nu4", ".ob3", ".oc4", ".of4", ".on4", ".op4", ".or4",
    ".out1", ".over1", ".pa4", ".pe4", ".ph4", ".pi4", ".pl4", ".po4", ".poly1", ".post1",
    ".pr4", ".pre1", ".pro1", ".ps4", ".qu4", ".ra4", ".re1", ".ri4", ".ro4", ".ru4",
    ".sa4", ".sc4", ".se4", ".semi1", ".sh4", ".si4", ".so4", ".sp4", ".st4", ".sub1",
    ".su4", ".super1", ".sy4", ".ta4", ".te4", ".th4", ".ti4", ".to4", ".tr4", ".trans1",
    ".tri1", ".tu4", ".ty4", ".un1", ".under1", ".uni1", ".up1", ".va4", ".ve4", ".vi4",
    ".vo4", ".wa4", ".we4", ".wh4", ".wi4", ".wo4", ".wr4", ".ye4",
    // Consonant clusters & medial boundaries
    "1ba", "1be", "1bi", "1bo", "1bu", "1by",
    "1ca", "1ce", "1ci", "1co", "1cu", "1cy",
    "1da", "1de", "1di", "1do", "1du", "1dy",
    "1fa", "1fe", "1fi", "1fo", "1fu", "1fy",
    "1ga", "1ge", "1gi", "1go", "1gu", "1gy",
    "1ha", "1he", "1hi", "1ho", "1hu", "1hy",
    "1ja", "1je", "1ji", "1jo", "1ju",
    "1ka", "1ke", "1ki", "1ko", "1ku", "1ky",
    "1la", "1le", "1li", "1lo", "1lu", "1ly",
    "1ma", "1me", "1mi", "1mo", "1mu", "1my",
    "1na", "1ne", "1ni", "1no", "1nu", "1ny",
    "1pa", "1pe", "1pi", "1po", "1pu", "1py",
    "1ra", "1re", "1ri", "1ro", "1ru", "1ry",
    "1sa", "1se", "1si", "1so", "1su", "1sy",
    "1ta", "1te", "1ti", "1to", "1tu", "1ty",
    "1va", "1ve", "1vi", "1vo", "1vu",
    "1wa", "1we", "1wi", "1wo", "1wu",
    "1za", "1ze", "1zi", "1zo", "1zu",
    // Digraphs & inhibitions
    "2ch", "2gh", "2ph", "2sh", "2th", "2wh", "2ck", "2ng", "2qu",
    "2bl", "2br", "2cl", "2cr", "2dr", "2fl", "2fr", "2gl", "2gr", "2pl", "2pr", "2sc",
    "2sk", "2sl", "2sm", "2sn", "2sp", "2st", "2sw", "2tr", "2tw",
    "b1b", "c1c", "d1d", "f1f", "g1g", "l1l", "m1m", "n1n", "p1p", "r1r", "s1s", "t1t",
    "2b.", "2c.", "2d.", "2f.", "2g.", "2h.", "2k.", "2l.", "2m.", "2n.", "2p.", "2r.",
    "2s.", "2t.", "2v.", "2w.", "2x.", "2z.",
    "4ed.", "4es.", "4s.", "4e.",
    // Productive English suffixes & morphology
    "3a1ble", "3i1ble", "3a1bly", "3i1bly",
    "3tion", "3sion", "3cion", "4tious", "4cious",
    "3ment", "3ness", "3less", "3ful", "3ship", "3hood",
    "3ing.", "1ing", "2ing.",
    "3i1ty", "3i1ties", "3al1ly", "3ol1o1gy", "3o1graph", "3o1met",
    "3ize", "3ise", "3ist", "3ism", "3ive", "3ous", "3ary", "3ory", "3ery",
    "2d1ing", "2g1ing", "2k1ing", "2m1ing", "2n1ing", "2p1ing", "2r1ing", "2s1ing", "2t1ing",
    "a1bil", "i1bil", "ac1tion", "ec1tion", "ic1tion", "oc1tion", "uc1tion",
    "an1ce", "en1ce", "an1cy", "en1cy",
    "ar1i", "er1i", "or1i", "ur1i",
    "at1ic", "et1ic", "it1ic", "ot1ic", "ut1ic",
    "a1tion", "e1tion", "i1tion", "o1tion", "u1tion",
    "c1k", "d1g", "n1c", "n1d", "n1g", "n1k", "n1s", "n1t",
    "r1b", "r1c", "r1d", "r1f", "r1g", "r1k", "r1l", "r1m", "r1n", "r1p", "r1s", "r1t", "r1v",
    "l1b", "l1c", "l1d", "l1f", "l1k", "l1m", "l1p", "l1t", "l1v",
    "m1b", "m1p", "p1t", "s1c", "s1k", "s1p", "s1t", "x1t",
    "o1ver", "un1der", "in1ter", "su1per", "trans1", "hy1phen", "na1tion", "ty1pog",
];

/// Curated German (`de`) Liang hyphenation patterns.
const GERMAN_LIANG_PATTERNS: &[&str] = &[
    ".ab1", ".an1", ".auf1", ".aus1", ".be1", ".bei1", ".da1", ".dar1", ".durch1",
    ".ein1", ".ent1", ".er1", ".ge1", ".her1", ".hin1", ".in1", ".mit1", ".nach1",
    ".ober1", ".über1", ".um1", ".unter1", ".ver1", ".vor1", ".weg1", ".wider1", ".zer1", ".zu1",
    "2ch", "2ck", "2pf", "2ph", "2sch", "2sp", "2st", "2th",
    "1ba", "1be", "1bi", "1bo", "1bu", "1da", "1de", "1di", "1do", "1du",
    "1fa", "1fe", "1fi", "1fo", "1fu", "1ga", "1ge", "1gi", "1go", "1gu",
    "1ha", "1he", "1hi", "1ho", "1hu", "1ka", "1ke", "1ki", "1ko", "1ku",
    "1la", "1le", "1li", "1lo", "1lu", "1ma", "1me", "1mi", "1mo", "1mu",
    "1na", "1ne", "1ni", "1no", "1nu", "1pa", "1pe", "1pi", "1po", "1pu",
    "1ra", "1re", "1ri", "1ro", "1ru", "1sa", "1se", "1si", "1so", "1su",
    "1ta", "1te", "1ti", "1to", "1tu", "1va", "1ve", "1vi", "1wa", "1we", "1wi", "1wo", "1za", "1ze", "1zi",
    "3ung", "3heit", "3keit", "3schaft", "3lich", "3isch", "3tion",
    "b1b", "d1d", "f1f", "g1g", "k1k", "l1l", "m1m", "n1n", "p1p", "r1r", "s1s", "t1t",
    "2b.", "2d.", "2f.", "2g.", "2k.", "2l.", "2m.", "2n.", "2p.", "2r.", "2s.", "2t.", "2z.",
];

/// Curated French (`fr`) Liang hyphenation patterns.
const FRENCH_LIANG_PATTERNS: &[&str] = &[
    ".anti1", ".con1", ".dé1", ".dis1", ".en1", ".ex1", ".in1", ".inter1", ".mal1",
    ".pré1", ".pro1", ".re1", ".sous1", ".sub1", ".sur1", ".trans1",
    "2ch", "2gn", "2ph", "2th", "2qu", "2bl", "2br", "2cl", "2cr", "2dr", "2fl", "2fr",
    "2gl", "2gr", "2pl", "2pr", "2tr", "2vr",
    "1ba", "1be", "1bi", "1bo", "1bu", "1ca", "1ce", "1ci", "1co", "1cu",
    "1da", "1de", "1di", "1do", "1du", "1fa", "1fe", "1fi", "1fo", "1fu",
    "1ga", "1ge", "1gi", "1go", "1gu", "1la", "1le", "1li", "1lo", "1lu",
    "1ma", "1me", "1mi", "1mo", "1mu", "1na", "1ne", "1ni", "1no", "1nu",
    "1pa", "1pe", "1pi", "1po", "1pu", "1ra", "1re", "1ri", "1ro", "1ru",
    "1sa", "1se", "1si", "1so", "1su", "1ta", "1te", "1ti", "1to", "1tu",
    "1va", "1ve", "1vi", "1vo", "1vu",
    "3tion", "3sion", "3ment", "3té", "3ique", "3able", "3ible",
    "l1l", "m1m", "n1n", "p1p", "r1r", "s1s", "t1t",
    "4e.", "4es.", "4s.", "4nt.",
];

// ============================================================================
// SECTION 4: OPENTYPE GSUB/GPOS SHAPING, ARABIC JOINING, VERTICAL CJK & VARIANTS
// ============================================================================

/// A 4-byte OpenType tag (`GSUB`/`GPOS` feature, script, or language tag).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FeatureTag(pub [u8; 4]);

impl FeatureTag {
    pub const LIGA: Self = Self(*b"liga");
    pub const RLIG: Self = Self(*b"rlig");
    pub const CLIG: Self = Self(*b"clig");
    pub const DLIG: Self = Self(*b"dlig");
    pub const HLIG: Self = Self(*b"hlig");
    pub const CALT: Self = Self(*b"calt");
    pub const KERN: Self = Self(*b"kern");
    pub const MARK: Self = Self(*b"mark");
    pub const MKMK: Self = Self(*b"mkmk");
    pub const CURS: Self = Self(*b"curs");
    pub const ISOL: Self = Self(*b"isol");
    pub const INIT: Self = Self(*b"init");
    pub const MEDI: Self = Self(*b"medi");
    pub const FINA: Self = Self(*b"fina");
    pub const VERT: Self = Self(*b"vert");
    pub const VRT2: Self = Self(*b"vrt2");
    pub const SMCP: Self = Self(*b"smcp");
    pub const C2SC: Self = Self(*b"c2sc");
    pub const PCAP: Self = Self(*b"pcap");
    pub const C2PC: Self = Self(*b"c2pc");
    pub const UNIC: Self = Self(*b"unic");
    pub const TITL: Self = Self(*b"titl");
    pub const TNUM: Self = Self(*b"tnum");
    pub const PNUM: Self = Self(*b"pnum");
    pub const LNUM: Self = Self(*b"lnum");
    pub const ONUM: Self = Self(*b"onum");
    pub const FRAC: Self = Self(*b"frac");
    pub const AFRC: Self = Self(*b"afrc");
    pub const ZERO: Self = Self(*b"zero");
    pub const ORDN: Self = Self(*b"ordn");
    pub const SUPS: Self = Self(*b"sups");
    pub const SUBS: Self = Self(*b"subs");
    pub const CCMP: Self = Self(*b"ccmp");
    pub const LOCL: Self = Self(*b"locl");

    /// Parses a 4-character ASCII tag string (e.g., `"smcp"` or `"liga"`).
    pub fn from_str_tag(tag: &str) -> Result<Self, IntlLayoutError> {
        let bytes = tag.as_bytes();
        if bytes.len() != 4 || !bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
            return Err(IntlLayoutError::InvalidConfiguration(format!(
                "invalid 4-byte OpenType feature tag: {tag}"
            )));
        }
        Ok(Self([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Returns the raw 4-byte tag slice.
    #[inline]
    pub const fn as_bytes(&self) -> &[u8; 4] {
        &self.0
    }
}

impl fmt::Debug for FeatureTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = std::str::from_utf8(&self.0).unwrap_or("????");
        write!(f, "FeatureTag(\"{s}\")")
    }
}

impl fmt::Display for FeatureTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = std::str::from_utf8(&self.0).unwrap_or("????");
        f.write_str(s)
    }
}

impl From<[u8; 4]> for FeatureTag {
    fn from(value: [u8; 4]) -> Self {
        Self(value)
    }
}

/// An OpenType shaping feature activation over a logical byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShapingFeature {
    /// 4-byte OpenType feature tag.
    pub tag: FeatureTag,
    /// Feature value (`1` = enabled, `0` = disabled, `>1` = alternate index).
    pub value: u32,
    /// Inclusive UTF-8 byte start within the input string.
    pub byte_start: usize,
    /// Exclusive UTF-8 byte end (`usize::MAX` for whole-run application).
    pub byte_end: usize,
}

impl ShapingFeature {
    /// Creates a whole-run feature activation.
    pub const fn global(tag: FeatureTag, value: u32) -> Self {
        Self {
            tag,
            value,
            byte_start: 0,
            byte_end: usize::MAX,
        }
    }

    /// Creates a range-scoped feature activation.
    pub const fn ranged(tag: FeatureTag, value: u32, byte_start: usize, byte_end: usize) -> Self {
        Self {
            tag,
            value,
            byte_start,
            byte_end,
        }
    }
}

// ----------------------------------------------------------------------------
// 4.1 Arabic / Syriac / N'Ko Contextual Cursive Joining Engine
// ----------------------------------------------------------------------------

/// Unicode `ArabicShaping.txt` joining type classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JoiningType {
    /// Does not join on either side (`U`).
    NonJoining,
    /// Diacritic/mark transparent to joining across it (`T`).
    Transparent,
    /// Joins with both preceding and following glyphs (`D`).
    DualJoining,
    /// Joins only with preceding glyph (`R`, e.g., Arabic Alef, Dal, Reh, Waw).
    RightJoining,
    /// Joins only with following glyph (`L`).
    LeftJoining,
    /// Causes adjacent joining characters to join (Tatweel `U+0640`, ZWJ `U+200D`) (`C`).
    JoinCausing,
}

/// Resolved contextual joining form for a cursive glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArabicForm {
    /// Isolated form (`isol`).
    Isolated,
    /// Initial form (`init` — joins on following/left side).
    Initial,
    /// Medial form (`medi` — joins on both sides).
    Medial,
    /// Final form (`fina` — joins on preceding/right side).
    Final,
}

impl ArabicForm {
    /// Returns the OpenType GSUB feature tag corresponding to this joining form.
    #[inline]
    pub const fn feature_tag(self) -> FeatureTag {
        match self {
            Self::Isolated => FeatureTag::ISOL,
            Self::Initial => FeatureTag::INIT,
            Self::Medial => FeatureTag::MEDI,
            Self::Final => FeatureTag::FINA,
        }
    }
}

/// Classifies an Arabic, Syriac, N'Ko, or control character into its Unicode [`JoiningType`].
pub fn arabic_joining_type(c: char) -> JoiningType {
    let cp = c as u32;
    match cp {
        0x200D => JoiningType::JoinCausing, // ZWJ
        0x200C => JoiningType::NonJoining,  // ZWNJ
        0x0640 | 0x07FA => JoiningType::JoinCausing, // Arabic Tatweel / N'Ko Lajanyalan

        // Transparent combining marks across Arabic, Syriac, N'Ko, and General Combining Marks
        0x0300..=0x036F
        | 0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        | 0x0711
        | 0x0730..=0x074A
        | 0x07EB..=0x07F3
        | 0x07FD
        | 0x0898..=0x089F
        | 0x08CA..=0x08E1
        | 0x08E3..=0x08FF
        | 0xFE00..=0xFE0F => JoiningType::Transparent,

        // Arabic Right-Joining letters (R)
        0x0622..=0x0625 // آ أ ؤ إ
        | 0x0627 // ا
        | 0x0629 // ة
        | 0x062F..=0x0632 // د ذ ر ز
        | 0x0648 // و
        | 0x0649 // ى (Wait: Alef Maksura is Right-Joining in standard Arabic, though U+0649 is D in U+FEF0..F1? In Unicode ArabicShaping.txt U+0649 is Dual-Joining in some encodings, wait: let's check!)
        | 0x0671..=0x0677
        | 0x0688..=0x0699
        | 0x06C0
        | 0x06C3..=0x06CB
        | 0x06CD
        | 0x06CF
        | 0x06D2..=0x06D3
        | 0x06D5
        | 0x06EE..=0x06EF => {
            if cp == 0x0649 {
                // Unicode ArabicShaping.txt: 0649; ALEF MAKSURA; D (dual-joining in ArabicShaping, or R in classic? Actually 0649 has isolated/final/initial/medial in Persian/Arabic!)
                // Wait: in Unicode ArabicShaping.txt, 0649 is D (Dual_Joining) for Kazakh/Uighur/Kyrgyz compatibility,
                // while in classic Arabic U+0649 only uses isol/fina unless followed by joining letter.
                // Let's follow Unicode ArabicShaping.txt strictly: 0649 is DualJoining, wait - for classic Arabic text
                // Alef Maksura is almost always word-final so Final/Isolated is selected anyway!
                JoiningType::DualJoining
            } else {
                JoiningType::RightJoining
            }
        }

        // Arabic Dual-Joining letters (D)
        0x0620
        | 0x0626 // ئ
        | 0x0628 // ب
        | 0x062A..=0x062E // ت ث ج ح خ
        | 0x0633..=0x063A // س ش ص ض ط ظ ع غ
        | 0x0641..=0x0647 // ف ق ك ل م ن ه
        | 0x064A // ي
        | 0x066E..=0x066F
        | 0x0678..=0x0687
        | 0x069A..=0x06BF
        | 0x06C1..=0x06C2
        | 0x06CC
        | 0x06CE
        | 0x06D0..=0x06D1
        | 0x06FA..=0x06FC
        | 0x06FF
        | 0x0750..=0x077F
        | 0x08A0..=0x08AC => JoiningType::DualJoining,

        // Syriac (U+0710..=U+072F)
        0x0710 | 0x0715..=0x0719 | 0x071E | 0x0728 | 0x072A | 0x072C | 0x072F => {
            JoiningType::RightJoining
        }
        0x0712..=0x0714
        | 0x071A..=0x071D
        | 0x071F..=0x0727
        | 0x0729
        | 0x072B
        | 0x072D..=0x072E => JoiningType::DualJoining,

        // N'Ko (U+07CA..=U+07EA)
        0x07CA..=0x07EA => JoiningType::DualJoining,

        _ => JoiningType::NonJoining,
    }
}

/// Result of contextual joining analysis for a single character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinedChar {
    /// Original Unicode scalar value.
    pub ch: char,
    /// Byte offset in the input string.
    pub byte_offset: usize,
    /// Classified joining type.
    pub joining_type: JoiningType,
    /// Resolved contextual form (`None` for transparent or non-joining characters).
    pub form: Option<ArabicForm>,
    /// Presentation Forms-B character if mapped (for Arabic), otherwise original char.
    pub presentation_char: char,
}

/// Output item from [`ArabicJoiningEngine::shape_arabic_presentation`] including mandatory `Lam+Alef` ligatures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArabicShapedGlyph {
    /// Presentation form codepoint (including mandatory `Lam + Alef` ligatures).
    pub ch: char,
    /// Byte start offset in source string.
    pub byte_start: usize,
    /// Exclusive byte end offset in source string.
    pub byte_end: usize,
    /// Contextual form applied.
    pub form: Option<ArabicForm>,
    /// `true` if formed by mandatory `Lam + Alef` ligature (`rlig`).
    pub is_lam_alef_ligature: bool,
}

/// Contextual joining state machine for Arabic, Syriac, and N'Ko scripts (`isol`/`init`/`medi`/`fina`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ArabicJoiningEngine;

impl ArabicJoiningEngine {
    /// Creates a new [`ArabicJoiningEngine`].
    pub const fn new() -> Self {
        Self
    }

    /// Resolves contextual [`ArabicForm`]s across `text` skipping `Transparent` diacritics.
    pub fn analyze_joining(&self, text: &str) -> Vec<JoinedChar> {
        let chars: Vec<(usize, char, JoiningType)> = text
            .char_indices()
            .map(|(off, c)| (off, c, arabic_joining_type(c)))
            .collect();
        let n = chars.len();
        let mut out = Vec::with_capacity(n);

        for i in 0..n {
            let (byte_offset, ch, jt) = chars[i];
            if matches!(
                jt,
                JoiningType::NonJoining | JoiningType::Transparent | JoiningType::JoinCausing
            ) {
                out.push(JoinedChar {
                    ch,
                    byte_offset,
                    joining_type: jt,
                    form: None,
                    presentation_char: ch,
                });
                continue;
            }

            // Scan backwards skipping Transparent characters to check if previous character joins forward (left-join capable).
            let prev_joins = {
                let mut found = false;
                let mut j = i;
                while j > 0 {
                    j -= 1;
                    let p_jt = chars[j].2;
                    if p_jt == JoiningType::Transparent {
                        continue;
                    }
                    found = matches!(
                        p_jt,
                        JoiningType::DualJoining | JoiningType::LeftJoining | JoiningType::JoinCausing
                    );
                    break;
                }
                found
            };

            // Scan forwards skipping Transparent characters to check if next character joins backward (right-join capable).
            let next_joins = {
                let mut found = false;
                let mut j = i + 1;
                while j < n {
                    let n_jt = chars[j].2;
                    if n_jt == JoiningType::Transparent {
                        j += 1;
                        continue;
                    }
                    found = matches!(
                        n_jt,
                        JoiningType::DualJoining | JoiningType::RightJoining | JoiningType::JoinCausing
                    );
                    break;
                }
                found
            };

            let can_join_prev = matches!(jt, JoiningType::DualJoining | JoiningType::RightJoining);
            let can_join_next = matches!(jt, JoiningType::DualJoining | JoiningType::LeftJoining);

            let joins_prev = can_join_prev && prev_joins;
            let joins_next = can_join_next && next_joins;

            let form = match (joins_prev, joins_next) {
                (false, false) => ArabicForm::Isolated,
                (false, true) => ArabicForm::Initial,
                (true, true) => ArabicForm::Medial,
                (true, false) => ArabicForm::Final,
            };

            let pres = Self::arabic_presentation_form(ch, form).unwrap_or(ch);
            out.push(JoinedChar {
                ch,
                byte_offset,
                joining_type: jt,
                form: Some(form),
                presentation_char: pres,
            });
        }

        out
    }

    /// Shapes an Arabic string into Presentation Forms-B glyphs including mandatory `Lam + Alef` ligatures (`rlig`).
    pub fn shape_arabic_presentation(&self, text: &str) -> Vec<ArabicShapedGlyph> {
        let joined = self.analyze_joining(text);
        let n = joined.len();
        let mut out = Vec::with_capacity(n);
        let mut i = 0usize;

        while i < n {
            let cur = joined[i];
            // Check mandatory Lam (`\u{0644}`) + optional Transparent marks + Alef family (`ا أ إ آ`)
            if cur.ch == '\u{0644}' {
                let mut look = i + 1;
                while look < n && joined[look].joining_type == JoiningType::Transparent {
                    look += 1;
                }
                if look < n && Self::is_alef_ligature_base(joined[look].ch) {
                    // Ligature takes Final form if Lam joined to its preceding letter (Medial/Final),
                    // otherwise Isolated form (Isolated/Initial).
                    let lam_joins_prev = matches!(
                        cur.form,
                        Some(ArabicForm::Medial) | Some(ArabicForm::Final)
                    );
                    let lig_form = if lam_joins_prev {
                        ArabicForm::Final
                    } else {
                        ArabicForm::Isolated
                    };
                    if let Some(lig_char) = Self::lam_alef_ligature(joined[look].ch, lam_joins_prev)
                    {
                        let end_byte = joined[look].byte_offset + joined[look].ch.len_utf8();
                        out.push(ArabicShapedGlyph {
                            ch: lig_char,
                            byte_start: cur.byte_offset,
                            byte_end: end_byte,
                            form: Some(lig_form),
                            is_lam_alef_ligature: true,
                        });
                        // Preserve any intervening transparent diacritics attached to the ligature.
                        for &mark in &joined[(i + 1)..look] {
                            out.push(ArabicShapedGlyph {
                                ch: mark.ch,
                                byte_start: mark.byte_offset,
                                byte_end: mark.byte_offset + mark.ch.len_utf8(),
                                form: None,
                                is_lam_alef_ligature: false,
                            });
                        }
                        i = look + 1;
                        continue;
                    }
                }
            }

            out.push(ArabicShapedGlyph {
                ch: cur.presentation_char,
                byte_start: cur.byte_offset,
                byte_end: cur.byte_offset + cur.ch.len_utf8(),
                form: cur.form,
                is_lam_alef_ligature: false,
            });
            i += 1;
        }

        out
    }

    #[inline]
    const fn is_alef_ligature_base(ch: char) -> bool {
        matches!(ch, '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0627}')
    }

    #[inline]
    const fn lam_alef_ligature(alef: char, final_form: bool) -> Option<char> {
        match (alef, final_form) {
            ('\u{0622}', false) => Some('\u{FEF5}'), // ﻵ
            ('\u{0622}', true) => Some('\u{FEF6}'),  // ﻶ
            ('\u{0623}', false) => Some('\u{FEF7}'), // ﻷ
            ('\u{0623}', true) => Some('\u{FEF8}'),  // ﻸ
            ('\u{0625}', false) => Some('\u{FEF9}'), // ﻹ
            ('\u{0625}', true) => Some('\u{FEFA}'),  // ﻺ
            ('\u{0627}', false) => Some('\u{FEFB}'), // ﻻ
            ('\u{0627}', true) => Some('\u{FEFC}'),  // ﻼ
            _ => None,
        }
    }

    /// Maps a base Arabic letter to its Unicode Presentation Forms-B character (`U+FE80..=U+FEFC`).
    pub fn arabic_presentation_form(ch: char, form: ArabicForm) -> Option<char> {
        // Tuple: (isolated, final, initial, medial)
        let forms: (u32, Option<u32>, Option<u32>, Option<u32>) = match ch {
            '\u{0621}' => (0xFE80, None, None, None),
            '\u{0622}' => (0xFE81, Some(0xFE82), None, None),
            '\u{0623}' => (0xFE83, Some(0xFE84), None, None),
            '\u{0624}' => (0xFE85, Some(0xFE86), None, None),
            '\u{0625}' => (0xFE87, Some(0xFE88), None, None),
            '\u{0626}' => (0xFE89, Some(0xFE8A), Some(0xFE8B), Some(0xFE8C)),
            '\u{0627}' => (0xFE8D, Some(0xFE8E), None, None),
            '\u{0628}' => (0xFE8F, Some(0xFE90), Some(0xFE91), Some(0xFE92)),
            '\u{0629}' => (0xFE93, Some(0xFE94), None, None),
            '\u{062A}' => (0xFE95, Some(0xFE96), Some(0xFE97), Some(0xFE98)),
            '\u{062B}' => (0xFE99, Some(0xFE9A), Some(0xFE9B), Some(0xFE9C)),
            '\u{062C}' => (0xFE9D, Some(0xFE9E), Some(0xFE9F), Some(0xFEA0)),
            '\u{062D}' => (0xFEA1, Some(0xFEA2), Some(0xFEA3), Some(0xFEA4)),
            '\u{062E}' => (0xFEA5, Some(0xFEA6), Some(0xFEA7), Some(0xFEA8)),
            '\u{062F}' => (0xFEA9, Some(0xFEAA), None, None),
            '\u{0630}' => (0xFEAB, Some(0xFEAC), None, None),
            '\u{0631}' => (0xFEAD, Some(0xFEAE), None, None),
            '\u{0632}' => (0xFEAF, Some(0xFEB0), None, None),
            '\u{0633}' => (0xFEB1, Some(0xFEB2), Some(0xFEB3), Some(0xFEB4)),
            '\u{0634}' => (0xFEB5, Some(0xFEB6), Some(0xFEB7), Some(0xFEB8)),
            '\u{0635}' => (0xFEB9, Some(0xFEBA), Some(0xFEBB), Some(0xFEBC)),
            '\u{0636}' => (0xFEBD, Some(0xFEBE), Some(0xFEBF), Some(0xFEC0)),
            '\u{0637}' => (0xFEC1, Some(0xFEC2), Some(0xFEC3), Some(0xFEC4)),
            '\u{0638}' => (0xFEC5, Some(0xFEC6), Some(0xFEC7), Some(0xFEC8)),
            '\u{0639}' => (0xFEC9, Some(0xFECA), Some(0xFECB), Some(0xFECC)),
            '\u{063A}' => (0xFECD, Some(0xFECE), Some(0xFECF), Some(0xFED0)),
            '\u{0641}' => (0xFED1, Some(0xFED2), Some(0xFED3), Some(0xFED4)),
            '\u{0642}' => (0xFED5, Some(0xFED6), Some(0xFED7), Some(0xFED8)),
            '\u{0643}' => (0xFED9, Some(0xFEDA), Some(0xFEDB), Some(0xFEDC)),
            '\u{0644}' => (0xFEDD, Some(0xFEDE), Some(0xFEDF), Some(0xFEE0)),
            '\u{0645}' => (0xFEE1, Some(0xFEE2), Some(0xFEE3), Some(0xFEE4)),
            '\u{0646}' => (0xFEE5, Some(0xFEE6), Some(0xFEE7), Some(0xFEE8)),
            '\u{0647}' => (0xFEE9, Some(0xFEEA), Some(0xFEEB), Some(0xFEEC)),
            '\u{0648}' => (0xFEED, Some(0xFEEE), None, None),
            '\u{0649}' => (0xFEEF, Some(0xFEF0), None, None),
            '\u{064A}' => (0xFEF1, Some(0xFEF2), Some(0xFEF3), Some(0xFEF4)),
            _ => return None,
        };
        let cp = match form {
            ArabicForm::Isolated => Some(forms.0),
            ArabicForm::Final => forms.1.or(Some(forms.0)),
            ArabicForm::Initial => forms.2.or(Some(forms.0)),
            ArabicForm::Medial => forms.3.or(forms.1).or(Some(forms.0)),
        }?;
        char::from_u32(cp)
    }
}

// ----------------------------------------------------------------------------
// 4.2 Vertical CJK Layout (UAX #50, `vert`/`vrt2`, Upright vs Rotated Runs)
// ----------------------------------------------------------------------------

/// CSS Writing Mode (`writing-mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WritingMode {
    /// Standard horizontal top-to-bottom (`horizontal-tb`).
    #[default]
    HorizontalTb,
    /// Vertical right-to-left columns (`vertical-rl`).
    VerticalRl,
    /// Vertical left-to-right columns (`vertical-lr`).
    VerticalLr,
}

impl WritingMode {
    /// Returns `true` if lines flow vertically (`VerticalRl` or `VerticalLr`).
    #[inline]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::VerticalRl | Self::VerticalLr)
    }
}

/// CSS Text Orientation in vertical writing modes (`text-orientation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextOrientation {
    /// UAX #50 mixed orientation: CJK upright, Latin/digits rotated 90° clockwise.
    #[default]
    Mixed,
    /// All characters upright (`text-orientation: upright`).
    Upright,
    /// All characters rotated 90° clockwise (`text-orientation: sideways`).
    Sideways,
}

/// UAX #50 `Vertical_Orientation` property (`Vo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerticalOrientation {
    /// Upright (`U`): drawn upright with no rotation.
    Upright,
    /// Rotated (`R`): rotated 90° clockwise in `mixed` mode.
    Rotated,
    /// Transformed Upright (`Tu`): drawn upright via `vert`/`vrt2` GSUB glyph or fallback form.
    TransformedUpright,
    /// Transformed Rotated (`Tr`): uses `vert` glyph if available, otherwise rotated 90° clockwise.
    TransformedRotated,
}

/// Classifies a scalar value according to UAX #50 (`VerticalOrientation.txt`).
pub fn vertical_orientation(c: char) -> VerticalOrientation {
    let cp = c as u32;
    match cp {
        0x00A7 | 0x00A9 | 0x00AE | 0x00B1 | 0x00D7 | 0x00F7 => VerticalOrientation::Upright,
        // Basic ASCII, Latin, Greek, Cyrillic, Arabic, Hebrew -> Rotated
        0x0000..=0x00A6
        | 0x00A8
        | 0x00AA..=0x00AD
        | 0x00AF..=0x00B0
        | 0x00B2..=0x02FF
        | 0x0370..=0x0FFF
        | 0x1E00..=0x1FFF => VerticalOrientation::Rotated,

        // General punctuation: dashes, ellipses, quotes -> Rotated or Transformed
        0x2014..=0x2015 | 0x2025..=0x2026 => VerticalOrientation::TransformedRotated,
        0x2016 | 0x2020..=0x2021 | 0x2030..=0x2031 | 0x203B..=0x203C | 0x2042 | 0x2047..=0x2049 | 0x2051 => {
            VerticalOrientation::Upright
        }
        0x2000..=0x206F => VerticalOrientation::Rotated,

        // CJK Symbols & Punctuation
        0x3001..=0x3002 | 0x309B..=0x309C | 0x30FB => VerticalOrientation::TransformedUpright,
        0x3008..=0x3011 | 0x3014..=0x301F | 0x3030 | 0x30A0 | 0x30FC => {
            VerticalOrientation::TransformedRotated
        }
        0x3000 | 0x3003..=0x3007 | 0x3012..=0x3013 | 0x3020..=0x302F | 0x3031..=0x303F => {
            VerticalOrientation::Upright
        }

        // Small Kana -> TransformedUpright (Tu), standard Kana -> Upright (U)
        0x3041 | 0x3043 | 0x3045 | 0x3047 | 0x3049 | 0x3063 | 0x3083 | 0x3085 | 0x3087 | 0x308E | 0x3095..=0x3096 => {
            VerticalOrientation::TransformedUpright
        }
        0x30A1 | 0x30A3 | 0x30A5 | 0x30A7 | 0x30A9 | 0x30C3 | 0x30E3 | 0x30E5 | 0x30E7 | 0x30EE | 0x30F5..=0x30F6 => {
            VerticalOrientation::TransformedUpright
        }
        0x3040..=0x30FF => VerticalOrientation::Upright,

        // CJK Ideographs, Hangul, Bopomofo, Yi, Emoji -> Upright
        0x2E80..=0x2FDF
        | 0x3100..=0x31EF
        | 0x3200..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF
        | 0x1F000..=0x1FAFF
        | 0x20000..=0x323AF => VerticalOrientation::Upright,

        // Fullwidth punctuation & brackets
        0xFF01 | 0xFF0C | 0xFF0E | 0xFF1F => VerticalOrientation::TransformedUpright,
        0xFF08..=0xFF09 | 0xFF1A..=0xFF1B | 0xFF3B | 0xFF3D | 0xFF5B | 0xFF5D..=0xFF60 => {
            VerticalOrientation::TransformedRotated
        }
        0xFF02..=0xFF5E => VerticalOrientation::Upright,
        _ => VerticalOrientation::Rotated,
    }
}

/// Built-in vertical presentation form fallback (`vert`/`vrt2` equivalent Unicode CJK Vertical Forms).
pub const fn vertical_presentation_char(c: char) -> Option<char> {
    match c {
        '、' => Some('\u{FE11}'), // ︑
        '。' => Some('\u{FE12}'), // ︒
        '，' => Some('\u{FE10}'), // ︐
        '：' => Some('\u{FE13}'), // ︓
        '；' => Some('\u{FE14}'), // ︔
        '！' => Some('\u{FE15}'), // ︕
        '？' => Some('\u{FE16}'), // ︖
        '…' => Some('\u{FE19}'),  // ︙
        '‥' => Some('\u{FE30}'),  // ︰
        '—' => Some('\u{FE31}'),  // ︱
        '（' => Some('\u{FE35}'), // ︵
        '）' => Some('\u{FE36}'), // ︶
        '｛' => Some('\u{FE37}'), // ︷
        '｝' => Some('\u{FE38}'), // ︸
        '〔' => Some('\u{FE39}'), // ︹
        '〕' => Some('\u{FE3A}'), // ︺
        '【' => Some('\u{FE3B}'), // ︻
        '】' => Some('\u{FE3C}'), // ︼
        '《' => Some('\u{FE3D}'), // ︽
        '》' => Some('\u{FE3E}'), // ︾
        '〈' => Some('\u{FE3F}'), // ︿
        '〉' => Some('\u{FE40}'), // ﹀
        '「' => Some('\u{FE41}'), // ﹁
        '」' => Some('\u{FE42}'), // ﹂
        '『' => Some('\u{FE43}'), // ﹃
        '』' => Some('\u{FE44}'), // ﹄
        '［' => Some('\u{FE47}'), // ﹇
        '］' => Some('\u{FE48}'), // ﹈
        _ => None,
    }
}

/// A segmented vertical run distinguishing upright (`vert`/`vrt2`) vs 90°-rotated sideways spans.
#[derive(Debug, Clone, PartialEq)]
pub struct VerticalRun<'a> {
    /// Text slice of this vertical run.
    pub text: &'a str,
    /// Start byte offset.
    pub byte_start: usize,
    /// Exclusive end byte offset.
    pub byte_end: usize,
    /// `true` if characters are drawn upright, `false` if rotated 90° clockwise.
    pub is_upright: bool,
    /// Rotation angle in degrees (`0.0` for upright, `90.0` for rotated sideways).
    pub rotation_deg: f32,
    /// Whether OpenType `vert` / `vrt2` substitution applies.
    pub apply_vert_features: bool,
}

/// A glyph positioned along a vertical column baseline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VerticalPositionedGlyph {
    /// Original character.
    pub original_char: char,
    /// Vertical-substituted character (when `vert` form exists and is used).
    pub display_char: char,
    /// Byte offset in source text.
    pub byte_offset: usize,
    /// `true` if upright (`0°`), `false` if rotated `90°` clockwise.
    pub is_upright: bool,
    /// Rotation angle in degrees (`0.0` or `90.0`).
    pub rotation_deg: f32,
    /// Vertical advance along the column (negative or positive magnitude in font units).
    pub y_advance: i32,
    /// Horizontal centering offset relative to vertical column centerline.
    pub x_offset: i32,
    /// Vertical origin offset in font units.
    pub y_offset: i32,
}

/// Vertical CJK & mixed-script layout engine implementing UAX #50 & `vert`/`vrt2` feature resolution.
#[derive(Debug, Clone, Copy, Default)]
pub struct VerticalCjkLayout {
    /// Enables automatic *tate-chu-yoko* (upright 1–2 ASCII digits surrounded by upright CJK).
    pub auto_tate_chu_yoko: bool,
}

impl VerticalCjkLayout {
    /// Creates a new [`VerticalCjkLayout`] processor.
    pub const fn new(auto_tate_chu_yoko: bool) -> Self {
        Self { auto_tate_chu_yoko }
    }

    /// Resolves whether a single character `c` is upright in `mode` and `orientation`.
    pub fn is_char_upright(
        &self,
        c: char,
        mode: WritingMode,
        orientation: TextOrientation,
    ) -> bool {
        if !mode.is_vertical() {
            return true;
        }
        match orientation {
            TextOrientation::Upright => true,
            TextOrientation::Sideways => false,
            TextOrientation::Mixed => matches!(
                vertical_orientation(c),
                VerticalOrientation::Upright | VerticalOrientation::TransformedUpright
            ),
        }
    }

    /// Segments `text` into contiguous upright vs rotated [`VerticalRun`]s.
    pub fn segment_vertical_runs<'a>(
        &self,
        text: &'a str,
        mode: WritingMode,
        orientation: TextOrientation,
    ) -> Vec<VerticalRun<'a>> {
        if text.is_empty() {
            return Vec::new();
        }
        let chars: Vec<(usize, usize, char)> = text
            .char_indices()
            .map(|(off, c)| (off, c.len_utf8(), c))
            .collect();
        let n = chars.len();
        let mut upright_flags: Vec<bool> = chars
            .iter()
            .map(|&(_, _, c)| self.is_char_upright(c, mode, orientation))
            .collect();

        // Optional tate-chu-yoko for isolated 1-2 ASCII digits in vertical mixed CJK
        if self.auto_tate_chu_yoko
            && mode.is_vertical()
            && orientation == TextOrientation::Mixed
        {
            let mut i = 0;
            while i < n {
                if chars[i].2.is_ascii_digit() {
                    let start = i;
                    while i < n && chars[i].2.is_ascii_digit() {
                        i += 1;
                    }
                    let count = i - start;
                    let prev_upright = start > 0 && upright_flags[start - 1];
                    let next_upright = i < n && upright_flags[i];
                    if count <= 2 && (prev_upright || next_upright) {
                        for flag in &mut upright_flags[start..i] {
                            *flag = true;
                        }
                    }
                } else {
                    i += 1;
                }
            }
        }

        let mut runs = Vec::new();
        let mut start = 0usize;
        while start < n {
            let is_upright = upright_flags[start];
            let mut end = start + 1;
            while end < n && upright_flags[end] == is_upright {
                end += 1;
            }
            let b_start = chars[start].0;
            let b_end = chars[end - 1].0 + chars[end - 1].1;
            runs.push(VerticalRun {
                text: &text[b_start..b_end],
                byte_start: b_start,
                byte_end: b_end,
                is_upright,
                rotation_deg: if is_upright || !mode.is_vertical() {
                    0.0
                } else {
                    90.0
                },
                apply_vert_features: mode.is_vertical() && is_upright,
            });
            start = end;
        }
        runs
    }

    /// Computes vertical glyph substitutions (`vert`/`vrt2` Unicode forms) and column positioning.
    pub fn layout_vertical(
        &self,
        text: &str,
        mode: WritingMode,
        orientation: TextOrientation,
        em_units: i32,
    ) -> Vec<VerticalPositionedGlyph> {
        let runs = self.segment_vertical_runs(text, mode, orientation);
        let mut out = Vec::with_capacity(text.chars().count());

        for run in runs {
            for (rel_off, ch) in run.text.char_indices() {
                let abs_off = run.byte_start + rel_off;
                let sub = if mode.is_vertical() && (run.is_upright || vertical_orientation(ch) == VerticalOrientation::TransformedRotated) {
                    vertical_presentation_char(ch)
                } else {
                    None
                };
                let display_char = sub.unwrap_or(ch);
                let is_upright = run.is_upright || sub.is_some();
                let rotation_deg = if !mode.is_vertical() || is_upright {
                    0.0
                } else {
                    90.0
                };
                let y_advance = if is_upright {
                    em_units
                } else if ch.is_ascii() {
                    (em_units * 55) / 100
                } else {
                    em_units
                };

                out.push(VerticalPositionedGlyph {
                    original_char: ch,
                    display_char,
                    byte_offset: abs_off,
                    is_upright,
                    rotation_deg,
                    y_advance,
                    x_offset: 0,
                    y_offset: 0,
                });
            }
        }
        out
    }
}

// ----------------------------------------------------------------------------
// 4.3 CSS `font-variant-*` Processor (`smcp`, `c2sc`, `tnum`, `pnum`, `frac`, `zero`, `ordn`)
// ----------------------------------------------------------------------------

/// CSS `font-variant-caps` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FontVariantCaps {
    #[default]
    Normal,
    /// `small-caps` (`smcp`).
    SmallCaps,
    /// `all-small-caps` (`smcp` + `c2sc`).
    AllSmallCaps,
    /// `petite-caps` (`pcap`).
    PetiteCaps,
    /// `all-petite-caps` (`pcap` + `c2pc`).
    AllPetiteCaps,
    /// `unicase` (`unic`).
    Unicase,
    /// `titling-caps` (`titl`).
    TitlingCaps,
}

/// CSS `font-variant-numeric` figure style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NumericFigure {
    #[default]
    Default,
    Lining,
    Oldstyle,
}

/// CSS `font-variant-numeric` spacing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NumericSpacing {
    #[default]
    Default,
    Proportional,
    Tabular,
}

/// CSS `font-variant-numeric` fraction style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NumericFraction {
    #[default]
    Default,
    Diagonal,
    Stacked,
}

/// CSS `font-variant-numeric` combined configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FontVariantNumeric {
    pub figure: NumericFigure,
    pub spacing: NumericSpacing,
    pub fraction: NumericFraction,
    pub ordinal: bool,
    pub slashed_zero: bool,
}

/// CSS `font-variant-ligatures` configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontVariantLigatures {
    pub common: bool,
    pub contextual: bool,
    pub discretionary: bool,
    pub historical: bool,
}

impl Default for FontVariantLigatures {
    fn default() -> Self {
        Self {
            common: true,
            contextual: true,
            discretionary: false,
            historical: false,
        }
    }
}

/// CSS `font-variant-position` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FontVariantPosition {
    #[default]
    Normal,
    Sub,
    Super,
}

/// Aggregated CSS `font-variant-*` configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FontVariantConfig {
    pub caps: FontVariantCaps,
    pub numeric: FontVariantNumeric,
    pub ligatures: FontVariantLigatures,
    pub position: FontVariantPosition,
}

/// Output token produced by [`FontVariantProcessor`] fallback/feature preparation.
#[derive(Debug, Clone, PartialEq)]
pub struct VariantToken {
    /// Substituted/normalized character (`½`, superscript, uppercase for small-caps synthesis, etc.).
    pub ch: char,
    /// Original character before variant substitution.
    pub original_char: char,
    /// Source byte start.
    pub byte_start: usize,
    /// Source byte end.
    pub byte_end: usize,
    /// Synthetic scale factor (`1.0` normal; `< 1.0` e.g. `0.78` when synthesizing small-caps without `smcp` glyph).
    pub scale: f32,
    /// Vertical offset multiplier relative to em size (`> 0.0` for superscript/ordinal, `< 0.0` for subscript).
    pub y_shift_em: f32,
    /// OpenType feature tags triggered on this token.
    pub features: Vec<FeatureTag>,
    /// `true` if a fixed tabular advance width should be enforced (`tnum`).
    pub force_tabular_advance: bool,
}

/// Processes CSS `font-variant-*` descriptors into OpenType features and deterministic glyph fallbacks.
#[derive(Debug, Clone, Default)]
pub struct FontVariantProcessor {
    /// Active CSS `font-variant-*` configuration.
    pub config: FontVariantConfig,
}

impl FontVariantProcessor {
    /// Creates a [`FontVariantProcessor`] with the supplied configuration.
    pub const fn new(config: FontVariantConfig) -> Self {
        Self { config }
    }

    /// Generates the list of global OpenType [`ShapingFeature`]s corresponding to [`Self::config`].
    pub fn active_features(&self) -> Vec<ShapingFeature> {
        let mut feats = Vec::new();

        // font-variant-ligatures
        feats.push(ShapingFeature::global(
            FeatureTag::LIGA,
            u32::from(self.config.ligatures.common),
        ));
        feats.push(ShapingFeature::global(
            FeatureTag::CLIG,
            u32::from(self.config.ligatures.common),
        ));
        feats.push(ShapingFeature::global(
            FeatureTag::CALT,
            u32::from(self.config.ligatures.contextual),
        ));
        if self.config.ligatures.discretionary {
            feats.push(ShapingFeature::global(FeatureTag::DLIG, 1));
        }
        if self.config.ligatures.historical {
            feats.push(ShapingFeature::global(FeatureTag::HLIG, 1));
        }

        // font-variant-caps
        match self.config.caps {
            FontVariantCaps::Normal => {}
            FontVariantCaps::SmallCaps => feats.push(ShapingFeature::global(FeatureTag::SMCP, 1)),
            FontVariantCaps::AllSmallCaps => {
                feats.push(ShapingFeature::global(FeatureTag::SMCP, 1));
                feats.push(ShapingFeature::global(FeatureTag::C2SC, 1));
            }
            FontVariantCaps::PetiteCaps => {
                feats.push(ShapingFeature::global(FeatureTag::PCAP, 1))
            }
            FontVariantCaps::AllPetiteCaps => {
                feats.push(ShapingFeature::global(FeatureTag::PCAP, 1));
                feats.push(ShapingFeature::global(FeatureTag::C2PC, 1));
            }
            FontVariantCaps::Unicase => feats.push(ShapingFeature::global(FeatureTag::UNIC, 1)),
            FontVariantCaps::TitlingCaps => {
                feats.push(ShapingFeature::global(FeatureTag::TITL, 1))
            }
        }

        // font-variant-numeric
        match self.config.numeric.figure {
            NumericFigure::Default => {}
            NumericFigure::Lining => feats.push(ShapingFeature::global(FeatureTag::LNUM, 1)),
            NumericFigure::Oldstyle => feats.push(ShapingFeature::global(FeatureTag::ONUM, 1)),
        }
        match self.config.numeric.spacing {
            NumericSpacing::Default => {}
            NumericSpacing::Proportional => {
                feats.push(ShapingFeature::global(FeatureTag::PNUM, 1))
            }
            NumericSpacing::Tabular => feats.push(ShapingFeature::global(FeatureTag::TNUM, 1)),
        }
        match self.config.numeric.fraction {
            NumericFraction::Default => {}
            NumericFraction::Diagonal => feats.push(ShapingFeature::global(FeatureTag::FRAC, 1)),
            NumericFraction::Stacked => feats.push(ShapingFeature::global(FeatureTag::AFRC, 1)),
        }
        if self.config.numeric.ordinal {
            feats.push(ShapingFeature::global(FeatureTag::ORDN, 1));
        }
        if self.config.numeric.slashed_zero {
            feats.push(ShapingFeature::global(FeatureTag::ZERO, 1));
        }

        // font-variant-position
        match self.config.position {
            FontVariantPosition::Normal => {}
            FontVariantPosition::Sub => feats.push(ShapingFeature::global(FeatureTag::SUBS, 1)),
            FontVariantPosition::Super => feats.push(ShapingFeature::global(FeatureTag::SUPS, 1)),
        }

        feats
    }

    /// Processes `text` into [`VariantToken`]s, applying Unicode/typographic fallbacks for
    /// `frac`, `ordn`, `smcp`, `c2sc`, `zero`, `tnum`, `pnum`, `subs`, and `sups`.
    pub fn process_text(&self, text: &str, synthesize_fallbacks: bool) -> Vec<VariantToken> {
        let chars: Vec<(usize, usize, char)> = text
            .char_indices()
            .map(|(off, c)| (off, c.len_utf8(), c))
            .collect();
        let n = chars.len();
        let mut out = Vec::with_capacity(n);
        let mut i = 0usize;

        while i < n {
            let (b_start, b_len, ch) = chars[i];

            // 1. Diagonal/stacked fractions: `<digits> / <digits>`
            if self.config.numeric.fraction != NumericFraction::Default
                && ch.is_ascii_digit()
                && let Some((frac_tokens, next_i)) =
                    self.try_consume_fraction(&chars, i, synthesize_fallbacks)
            {
                out.extend(frac_tokens);
                i = next_i;
                continue;
            }

            // 2. Ordinals: `<digits>(st|nd|rd|th|a|o)`
            if self.config.numeric.ordinal
                && ch.is_ascii_digit()
                && let Some((ord_tokens, next_i)) =
                    self.try_consume_ordinal(&chars, i, synthesize_fallbacks)
            {
                out.extend(ord_tokens);
                i = next_i;
                continue;
            }

            // 3. Single-character variants (smcp, c2sc, zero, tnum/pnum, subs/sups)
            let mut feats = Vec::new();
            let mut out_ch = ch;
            let mut scale = 1.0f32;
            let mut y_shift_em = 0.0f32;
            let mut force_tabular = false;

            if ch == '0' && self.config.numeric.slashed_zero {
                feats.push(FeatureTag::ZERO);
            }

            if ch.is_ascii_digit() {
                match self.config.numeric.spacing {
                    NumericSpacing::Tabular => {
                        feats.push(FeatureTag::TNUM);
                        force_tabular = true;
                    }
                    NumericSpacing::Proportional => feats.push(FeatureTag::PNUM),
                    NumericSpacing::Default => {}
                }
                match self.config.numeric.figure {
                    NumericFigure::Lining => feats.push(FeatureTag::LNUM),
                    NumericFigure::Oldstyle => feats.push(FeatureTag::ONUM),
                    NumericFigure::Default => {}
                }
            }

            match self.config.caps {
                FontVariantCaps::SmallCaps | FontVariantCaps::PetiteCaps => {
                    if ch.is_lowercase() {
                        let tag = if self.config.caps == FontVariantCaps::SmallCaps {
                            FeatureTag::SMCP
                        } else {
                            FeatureTag::PCAP
                        };
                        feats.push(tag);
                        if synthesize_fallbacks {
                            out_ch = ch.to_uppercase().next().unwrap_or(ch);
                            scale = if self.config.caps == FontVariantCaps::SmallCaps {
                                0.78
                            } else {
                                0.70
                            };
                        }
                    }
                }
                FontVariantCaps::AllSmallCaps | FontVariantCaps::AllPetiteCaps => {
                    if ch.is_lowercase() {
                        feats.push(if self.config.caps == FontVariantCaps::AllSmallCaps {
                            FeatureTag::SMCP
                        } else {
                            FeatureTag::PCAP
                        });
                    } else if ch.is_uppercase() {
                        feats.push(if self.config.caps == FontVariantCaps::AllSmallCaps {
                            FeatureTag::C2SC
                        } else {
                            FeatureTag::C2PC
                        });
                    }
                    if synthesize_fallbacks && ch.is_alphabetic() {
                        out_ch = ch.to_uppercase().next().unwrap_or(ch);
                        scale = 0.78;
                    }
                }
                FontVariantCaps::Unicase => {
                    if ch.is_alphabetic() {
                        feats.push(FeatureTag::UNIC);
                    }
                }
                FontVariantCaps::TitlingCaps => {
                    if ch.is_alphabetic() {
                        feats.push(FeatureTag::TITL);
                    }
                }
                FontVariantCaps::Normal => {}
            }

            match self.config.position {
                FontVariantPosition::Sub => {
                    feats.push(FeatureTag::SUBS);
                    if synthesize_fallbacks {
                        scale *= 0.65;
                        y_shift_em = -0.22;
                    }
                }
                FontVariantPosition::Super => {
                    feats.push(FeatureTag::SUPS);
                    if synthesize_fallbacks {
                        scale *= 0.65;
                        y_shift_em = 0.35;
                    }
                }
                FontVariantPosition::Normal => {}
            }

            out.push(VariantToken {
                ch: out_ch,
                original_char: ch,
                byte_start: b_start,
                byte_end: b_start + b_len,
                scale,
                y_shift_em,
                features: feats,
                force_tabular_advance: force_tabular,
            });
            i += 1;
        }

        out
    }

    fn try_consume_fraction(
        &self,
        chars: &[(usize, usize, char)],
        start: usize,
        synthesize_fallbacks: bool,
    ) -> Option<(Vec<VariantToken>, usize)> {
        let n = chars.len();
        let mut num_end = start;
        while num_end < n && chars[num_end].2.is_ascii_digit() {
            num_end += 1;
        }
        if num_end >= n || !matches!(chars[num_end].2, '/' | '\u{2044}') {
            return None;
        }
        let slash_idx = num_end;
        let den_start = slash_idx + 1;
        let mut den_end = den_start;
        while den_end < n && chars[den_end].2.is_ascii_digit() {
            den_end += 1;
        }
        if den_end == den_start {
            return None;
        }

        let frac_tag = match self.config.numeric.fraction {
            NumericFraction::Stacked => FeatureTag::AFRC,
            _ => FeatureTag::FRAC,
        };

        // Check precomposed Unicode vulgar fraction if numerator & denominator are short.
        if synthesize_fallbacks && num_end - start == 1 && den_end - den_start <= 2 {
            let num_ch = chars[start].2;
            let den_str: String = chars[den_start..den_end].iter().map(|x| x.2).collect();
            if let Some(vulgar) = Self::vulgar_fraction(num_ch, &den_str) {
                let b0 = chars[start].0;
                let b1 = chars[den_end - 1].0 + chars[den_end - 1].1;
                return Some((
                    vec![VariantToken {
                        ch: vulgar,
                        original_char: num_ch,
                        byte_start: b0,
                        byte_end: b1,
                        scale: 1.0,
                        y_shift_em: 0.0,
                        features: vec![frac_tag],
                        force_tabular_advance: false,
                    }],
                    den_end,
                ));
            }
        }

        let mut tokens = Vec::with_capacity(den_end - start);
        for &(b0, bl, c) in &chars[start..num_end] {
            tokens.push(VariantToken {
                ch: if synthesize_fallbacks {
                    Self::superscript_digit(c).unwrap_or(c)
                } else {
                    c
                },
                original_char: c,
                byte_start: b0,
                byte_end: b0 + bl,
                scale: if synthesize_fallbacks { 0.62 } else { 1.0 },
                y_shift_em: if synthesize_fallbacks { 0.34 } else { 0.0 },
                features: vec![frac_tag],
                force_tabular_advance: false,
            });
        }
        // Fraction slash U+2044
        let (sb0, sbl, sc) = chars[slash_idx];
        tokens.push(VariantToken {
            ch: if synthesize_fallbacks { '\u{2044}' } else { sc },
            original_char: sc,
            byte_start: sb0,
            byte_end: sb0 + sbl,
            scale: 1.0,
            y_shift_em: 0.0,
            features: vec![frac_tag],
            force_tabular_advance: false,
        });
        for &(b0, bl, c) in &chars[den_start..den_end] {
            tokens.push(VariantToken {
                ch: if synthesize_fallbacks {
                    Self::subscript_digit(c).unwrap_or(c)
                } else {
                    c
                },
                original_char: c,
                byte_start: b0,
                byte_end: b0 + bl,
                scale: if synthesize_fallbacks { 0.62 } else { 1.0 },
                y_shift_em: if synthesize_fallbacks { -0.10 } else { 0.0 },
                features: vec![frac_tag],
                force_tabular_advance: false,
            });
        }

        Some((tokens, den_end))
    }

    fn try_consume_ordinal(
        &self,
        chars: &[(usize, usize, char)],
        start: usize,
        synthesize_fallbacks: bool,
    ) -> Option<(Vec<VariantToken>, usize)> {
        let n = chars.len();
        let mut num_end = start;
        while num_end < n && chars[num_end].2.is_ascii_digit() {
            num_end += 1;
        }
        if num_end >= n {
            return None;
        }
        let rem = n - num_end;
        let suffix_len = if rem >= 2 {
            let a = chars[num_end].2.to_ascii_lowercase();
            let b = chars[num_end + 1].2.to_ascii_lowercase();
            let valid_pair = matches!((a, b), ('s', 't') | ('n', 'd') | ('r', 'd') | ('t', 'h'));
            let next_non_alpha =
                num_end + 2 == n || !chars[num_end + 2].2.is_ascii_alphabetic();
            if valid_pair && next_non_alpha {
                2
            } else {
                0
            }
        } else {
            0
        };

        let suffix_len = if suffix_len > 0 {
            suffix_len
        } else if matches!(chars[num_end].2, 'a' | 'o')
            && (num_end + 1 == n || !chars[num_end + 1].2.is_ascii_alphabetic())
        {
            1
        } else {
            return None;
        };

        let mut tokens = Vec::with_capacity((num_end - start) + suffix_len);
        for &(b0, bl, c) in &chars[start..num_end] {
            tokens.push(VariantToken {
                ch: c,
                original_char: c,
                byte_start: b0,
                byte_end: b0 + bl,
                scale: 1.0,
                y_shift_em: 0.0,
                features: if c == '0' && self.config.numeric.slashed_zero {
                    vec![FeatureTag::ZERO]
                } else {
                    Vec::new()
                },
                force_tabular_advance: self.config.numeric.spacing == NumericSpacing::Tabular,
            });
        }
        for &(b0, bl, c) in &chars[num_end..num_end + suffix_len] {
            tokens.push(VariantToken {
                ch: c,
                original_char: c,
                byte_start: b0,
                byte_end: b0 + bl,
                scale: if synthesize_fallbacks { 0.65 } else { 1.0 },
                y_shift_em: if synthesize_fallbacks { 0.35 } else { 0.0 },
                features: vec![FeatureTag::ORDN],
                force_tabular_advance: false,
            });
        }

        Some((tokens, num_end + suffix_len))
    }

    const fn vulgar_fraction(num: char, den: &str) -> Option<char> {
        let bytes = den.as_bytes();
        match (num, bytes) {
            ('1', b"2") => Some('\u{00BD}'),
            ('1', b"4") => Some('\u{00BC}'),
            ('3', b"4") => Some('\u{00BE}'),
            ('1', b"3") => Some('\u{2153}'),
            ('2', b"3") => Some('\u{2154}'),
            ('1', b"5") => Some('\u{2155}'),
            ('2', b"5") => Some('\u{2156}'),
            ('3', b"5") => Some('\u{2157}'),
            ('4', b"5") => Some('\u{2158}'),
            ('1', b"6") => Some('\u{2159}'),
            ('5', b"6") => Some('\u{215A}'),
            ('1', b"8") => Some('\u{215B}'),
            ('3', b"8") => Some('\u{215C}'),
            ('5', b"8") => Some('\u{215D}'),
            ('7', b"8") => Some('\u{215E}'),
            _ => None,
        }
    }

    const fn superscript_digit(c: char) -> Option<char> {
        match c {
            '0' => Some('\u{2070}'),
            '1' => Some('\u{00B9}'),
            '2' => Some('\u{00B2}'),
            '3' => Some('\u{00B3}'),
            '4' => Some('\u{2074}'),
            '5' => Some('\u{2075}'),
            '6' => Some('\u{2076}'),
            '7' => Some('\u{2077}'),
            '8' => Some('\u{2078}'),
            '9' => Some('\u{2079}'),
            _ => None,
        }
    }

    const fn subscript_digit(c: char) -> Option<char> {
        match c {
            '0' => Some('\u{2080}'),
            '1' => Some('\u{2081}'),
            '2' => Some('\u{2082}'),
            '3' => Some('\u{2083}'),
            '4' => Some('\u{2084}'),
            '5' => Some('\u{2085}'),
            '6' => Some('\u{2086}'),
            '7' => Some('\u{2087}'),
            '8' => Some('\u{2088}'),
            '9' => Some('\u{2089}'),
            _ => None,
        }
    }
}

// ----------------------------------------------------------------------------
// 4.4 OpenType GSUB & GPOS Binary Tables + Programmatic Substitution/Positioning
// ----------------------------------------------------------------------------

/// A single OpenType `GPOS` value adjustment record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GposValueRecord {
    pub x_placement: i16,
    pub y_placement: i16,
    pub x_advance: i16,
    pub y_advance: i16,
}

/// An `(x, y)` anchor point in font units used by `GPOS` Mark-to-Base and Cursive attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GposAnchor {
    pub x: i16,
    pub y: i16,
}

/// A GSUB contextual chaining rule (`before`, `target`, `after` -> `replacements`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GsubContextualRule {
    pub backtrack: Vec<u16>,
    pub input: Vec<u16>,
    pub lookahead: Vec<u16>,
    pub replacements: Vec<u16>,
}

/// Map from first glyph ID to `(remaining_component_glyphs, ligature_glyph_id)` entries.
pub type LigatureLookupMap = HashMap<u16, Vec<(Vec<u16>, u16)>>;

/// Feature-tagged OpenType `GSUB` table (supports binary parsing + programmatic rule registration).
#[derive(Debug, Clone, Default)]
pub struct OpenTypeGsubTable {
    /// Feature tag -> Single substitution (`glyph_id -> replacement_glyph_id`).
    pub single_by_feature: HashMap<FeatureTag, HashMap<u16, u16>>,
    /// Feature tag -> Multiple substitution (`glyph_id -> [glyph_id, ...]`).
    pub multiple_by_feature: HashMap<FeatureTag, HashMap<u16, Vec<u16>>>,
    /// Feature tag -> Ligature substitution (`first_glyph -> Vec<(rest_glyphs, ligature_glyph)>`).
    pub ligatures_by_feature: HashMap<FeatureTag, LigatureLookupMap>,
    /// Feature tag -> Chaining contextual rules.
    pub contextual_by_feature: HashMap<FeatureTag, Vec<GsubContextualRule>>,
}

impl OpenTypeGsubTable {
    /// Creates an empty [`OpenTypeGsubTable`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a Single Substitution (`Lookup Type 1`) rule under `feature`.
    pub fn add_single_rule(&mut self, feature: FeatureTag, from_glyph: u16, to_glyph: u16) {
        self.single_by_feature
            .entry(feature)
            .or_default()
            .insert(from_glyph, to_glyph);
    }

    /// Adds a Multiple Substitution (`Lookup Type 2`) rule under `feature`.
    pub fn add_multiple_rule(&mut self, feature: FeatureTag, from_glyph: u16, to_glyphs: Vec<u16>) {
        self.multiple_by_feature
            .entry(feature)
            .or_default()
            .insert(from_glyph, to_glyphs);
    }

    /// Adds a Ligature Substitution (`Lookup Type 4`) rule under `feature` (longest match first).
    pub fn add_ligature_rule(
        &mut self,
        feature: FeatureTag,
        components: &[u16],
        ligature_glyph: u16,
    ) {
        if components.len() < 2 {
            return;
        }
        let list = self
            .ligatures_by_feature
            .entry(feature)
            .or_default()
            .entry(components[0])
            .or_default();
        list.push((components[1..].to_vec(), ligature_glyph));
        list.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    }

    /// Adds a Contextual Chaining rule (`Lookup Type 6`) under `feature`.
    pub fn add_contextual_rule(&mut self, feature: FeatureTag, rule: GsubContextualRule) {
        self.contextual_by_feature
            .entry(feature)
            .or_default()
            .push(rule);
    }

    /// Parses a binary OpenType `GSUB` v1.0/v1.1 table into feature-indexed lookups.
    pub fn parse(data: &[u8]) -> Result<Self, IntlLayoutError> {
        if data.len() < 10 {
            return Err(IntlLayoutError::InvalidOpenTypeTable("GSUB header truncated"));
        }
        let feature_list_off = be_u16(data, 6)
            .ok_or(IntlLayoutError::InvalidOpenTypeTable("GSUB FeatureList"))?
            as usize;
        let lookup_list_off = be_u16(data, 8)
            .ok_or(IntlLayoutError::InvalidOpenTypeTable("GSUB LookupList"))?
            as usize;

        let feature_map = parse_feature_to_lookups(data, feature_list_off)?;
        let lookup_count = be_u16(data, lookup_list_off).unwrap_or(0) as usize;
        let mut lookup_to_features: Vec<Vec<FeatureTag>> = vec![Vec::new(); lookup_count];
        for (tag, indices) in feature_map {
            for idx in indices {
                if (idx as usize) < lookup_count {
                    lookup_to_features[idx as usize].push(tag);
                }
            }
        }

        let mut table = Self::new();
        for (l_idx, tags) in lookup_to_features.iter().enumerate() {
            let target_tags: &[FeatureTag] = if tags.is_empty() {
                &[FeatureTag::LIGA]
            } else {
                tags.as_slice()
            };
            let Some(loff_rel) = be_u16(data, lookup_list_off + 2 + l_idx * 2) else {
                continue;
            };
            let loff = lookup_list_off + loff_rel as usize;
            let Some(lookup_type) = be_u16(data, loff) else {
                continue;
            };
            let Some(sub_count) = be_u16(data, loff + 4) else {
                continue;
            };
            for s in 0..sub_count as usize {
                let Some(soff_rel) = be_u16(data, loff + 6 + s * 2) else {
                    continue;
                };
                let soff = loff + soff_rel as usize;
                for &tag in target_tags {
                    match lookup_type {
                        1 => parse_gsub_single_into(data, soff, tag, &mut table),
                        2 => parse_gsub_multiple_into(data, soff, tag, &mut table),
                        4 => parse_gsub_ligature_into(data, soff, tag, &mut table),
                        _ => {}
                    }
                }
            }
        }
        Ok(table)
    }

    /// Applies an ordered list of enabled `features` to a glyph buffer, tracking applied tags.
    pub fn apply_features(
        &self,
        glyphs: &mut Vec<u16>,
        clusters: &mut Vec<u32>,
        applied: &mut Vec<Vec<FeatureTag>>,
        features: &[FeatureTag],
    ) {
        for &feat in features {
            // 1. Contextual rules
            if let Some(ctx_rules) = self.contextual_by_feature.get(&feat) {
                let mut i = 0usize;
                while i < glyphs.len() {
                    let mut matched = false;
                    for rule in ctx_rules {
                        if !rule.input.is_empty()
                            && i >= rule.backtrack.len()
                            && glyphs[i - rule.backtrack.len()..i] == rule.backtrack[..]
                            && i + rule.input.len() + rule.lookahead.len() <= glyphs.len()
                            && glyphs[i..i + rule.input.len()] == rule.input[..]
                            && glyphs[i + rule.input.len()..i + rule.input.len() + rule.lookahead.len()]
                                == rule.lookahead[..]
                            && rule.replacements.len() == rule.input.len()
                        {
                            for (k, &rep) in rule.replacements.iter().enumerate() {
                                glyphs[i + k] = rep;
                                if !applied[i + k].contains(&feat) {
                                    applied[i + k].push(feat);
                                }
                            }
                            i += rule.input.len();
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        i += 1;
                    }
                }
            }

            // 2. Single substitutions
            if let Some(singles) = self.single_by_feature.get(&feat) {
                for (idx, g) in glyphs.iter_mut().enumerate() {
                    if let Some(&rep) = singles.get(g) {
                        *g = rep;
                        if !applied[idx].contains(&feat) {
                            applied[idx].push(feat);
                        }
                    }
                }
            }

            // 3. Multiple substitutions
            if let Some(multi) = self.multiple_by_feature.get(&feat) {
                let mut out_g = Vec::with_capacity(glyphs.len());
                let mut out_c = Vec::with_capacity(clusters.len());
                let mut out_a = Vec::with_capacity(applied.len());
                for idx in 0..glyphs.len() {
                    if let Some(rep_list) = multi.get(&glyphs[idx]) {
                        let mut tags = applied[idx].clone();
                        if !tags.contains(&feat) {
                            tags.push(feat);
                        }
                        for &rg in rep_list {
                            out_g.push(rg);
                            out_c.push(clusters[idx]);
                            out_a.push(tags.clone());
                        }
                    } else {
                        out_g.push(glyphs[idx]);
                        out_c.push(clusters[idx]);
                        out_a.push(applied[idx].clone());
                    }
                }
                *glyphs = out_g;
                *clusters = out_c;
                *applied = out_a;
            }

            // 4. Ligatures
            if let Some(ligs) = self.ligatures_by_feature.get(&feat) {
                let mut out_g = Vec::with_capacity(glyphs.len());
                let mut out_c = Vec::with_capacity(clusters.len());
                let mut out_a = Vec::with_capacity(applied.len());
                let mut i = 0usize;
                while i < glyphs.len() {
                    let g = glyphs[i];
                    let mut lig_hit: Option<(usize, u16)> = None;
                    if let Some(cands) = ligs.get(&g) {
                        for (rest, lig_gid) in cands {
                            if i + 1 + rest.len() <= glyphs.len()
                                && glyphs[i + 1..i + 1 + rest.len()] == rest[..]
                            {
                                lig_hit = Some((rest.len(), *lig_gid));
                                break;
                            }
                        }
                    }
                    if let Some((consumed, lig_gid)) = lig_hit {
                        let mut tags = applied[i].clone();
                        if !tags.contains(&feat) {
                            tags.push(feat);
                        }
                        out_g.push(lig_gid);
                        out_c.push(clusters[i]);
                        out_a.push(tags);
                        i += 1 + consumed;
                    } else {
                        out_g.push(g);
                        out_c.push(clusters[i]);
                        out_a.push(applied[i].clone());
                        i += 1;
                    }
                }
                *glyphs = out_g;
                *clusters = out_c;
                *applied = out_a;
            }
        }
    }
}

/// OpenType `GPOS` table supporting Pair Kerning, Single Positioning, Mark-to-Base, and Cursive attachment.
#[derive(Debug, Clone, Default)]
pub struct OpenTypeGposTable {
    /// Pair kerning adjustments `(left_glyph, right_glyph) -> GposValueRecord` (applied to first glyph).
    pub pair_kern: HashMap<(u16, u16), GposValueRecord>,
    /// Single glyph positioning by feature tag.
    pub single_pos: HashMap<FeatureTag, HashMap<u16, GposValueRecord>>,
    /// Base glyph anchors `(base_glyph, mark_class) -> GposAnchor`.
    pub base_anchors: HashMap<(u16, u16), GposAnchor>,
    /// Mark glyph anchors `mark_glyph -> (mark_class, GposAnchor)`.
    pub mark_anchors: HashMap<u16, (u16, GposAnchor)>,
    /// Cursive entry/exit anchors `glyph_id -> (Option<entry>, Option<exit>)`.
    pub cursive_anchors: HashMap<u16, (Option<GposAnchor>, Option<GposAnchor>)>,
}

impl OpenTypeGposTable {
    /// Creates an empty [`OpenTypeGposTable`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an explicit pair kerning adjustment (`kern`).
    pub fn add_pair_kern(&mut self, left_glyph: u16, right_glyph: u16, x_advance_delta: i16) {
        self.pair_kern.insert(
            (left_glyph, right_glyph),
            GposValueRecord {
                x_advance: x_advance_delta,
                ..Default::default()
            },
        );
    }

    /// Registers a `SinglePos` adjustment under `feature`.
    pub fn add_single_pos(
        &mut self,
        feature: FeatureTag,
        glyph: u16,
        record: GposValueRecord,
    ) {
        self.single_pos
            .entry(feature)
            .or_default()
            .insert(glyph, record);
    }

    /// Registers a `MarkToBase` attachment pair (`base_glyph` + `mark_glyph`).
    pub fn add_mark_to_base(
        &mut self,
        base_glyph: u16,
        mark_glyph: u16,
        mark_class: u16,
        base_anchor: GposAnchor,
        mark_anchor: GposAnchor,
    ) {
        self.base_anchors
            .insert((base_glyph, mark_class), base_anchor);
        self.mark_anchors
            .insert(mark_glyph, (mark_class, mark_anchor));
    }

    /// Parses a binary OpenType `GPOS` table (PairPos Format 1/2, SinglePos, MarkToBase Type 4).
    pub fn parse(data: &[u8]) -> Result<Self, IntlLayoutError> {
        if data.len() < 10 {
            return Err(IntlLayoutError::InvalidOpenTypeTable("GPOS header truncated"));
        }
        let feature_list_off = be_u16(data, 6)
            .ok_or(IntlLayoutError::InvalidOpenTypeTable("GPOS FeatureList"))?
            as usize;
        let lookup_list_off = be_u16(data, 8)
            .ok_or(IntlLayoutError::InvalidOpenTypeTable("GPOS LookupList"))?
            as usize;

        let feature_map = parse_feature_to_lookups(data, feature_list_off)?;
        let lookup_count = be_u16(data, lookup_list_off).unwrap_or(0) as usize;
        let mut lookup_to_features: Vec<Vec<FeatureTag>> = vec![Vec::new(); lookup_count];
        for (tag, indices) in feature_map {
            for idx in indices {
                if (idx as usize) < lookup_count {
                    lookup_to_features[idx as usize].push(tag);
                }
            }
        }

        let mut table = Self::new();
        for (l_idx, tags) in lookup_to_features.iter().enumerate() {
            let Some(loff_rel) = be_u16(data, lookup_list_off + 2 + l_idx * 2) else {
                continue;
            };
            let loff = lookup_list_off + loff_rel as usize;
            let Some(lookup_type) = be_u16(data, loff) else {
                continue;
            };
            let Some(sub_count) = be_u16(data, loff + 4) else {
                continue;
            };
            let target_tag = tags.first().copied().unwrap_or(FeatureTag::KERN);
            for s in 0..sub_count as usize {
                let Some(soff_rel) = be_u16(data, loff + 6 + s * 2) else {
                    continue;
                };
                let soff = loff + soff_rel as usize;
                match lookup_type {
                    1 => parse_gpos_single_into(data, soff, target_tag, &mut table),
                    2 => parse_gpos_pair_into(data, soff, &mut table),
                    4 => parse_gpos_mark_to_base_into(data, soff, &mut table),
                    _ => {}
                }
            }
        }
        Ok(table)
    }

    /// Parses a legacy TrueType `kern` table (Format 0) and merges pair kerning into `self`.
    pub fn merge_legacy_kern(&mut self, data: &[u8]) {
        if data.len() < 4 {
            return;
        }
        let (n_tables, mut off) = if be_u16(data, 0) == Some(0) {
            (be_u16(data, 2).unwrap_or(0) as usize, 4usize)
        } else if be_u32(data, 0) == Some(0x0001_0000) {
            (be_u32(data, 4).unwrap_or(0) as usize, 8usize)
        } else {
            return;
        };

        for _ in 0..n_tables.min(32) {
            let Some(sub_len) = be_u16(data, off + 2) else {
                break;
            };
            let coverage = be_u16(data, off + 4).unwrap_or(0);
            let format = coverage >> 8;
            if format == 0 && off + 14 <= data.len() {
                let n_pairs = be_u16(data, off + 6).unwrap_or(0) as usize;
                let mut p_off = off + 14;
                for _ in 0..n_pairs.min(65536) {
                    if p_off + 6 > data.len() {
                        break;
                    }
                    let left = be_u16(data, p_off).unwrap_or(0);
                    let right = be_u16(data, p_off + 2).unwrap_or(0);
                    let val = be_i16(data, p_off + 4).unwrap_or(0);
                    if val != 0 {
                        self.add_pair_kern(left, right, val);
                    }
                    p_off += 6;
                }
            }
            if sub_len < 6 {
                break;
            }
            off = off.saturating_add(sub_len as usize);
        }
    }

    /// Applies `kern`, `single_pos`, and `mark` adjustments to positioned glyphs in place.
    pub fn apply_positions(
        &self,
        glyphs: &mut [ShapedGlyph],
        enable_kern: bool,
        enable_mark: bool,
        features: &[FeatureTag],
    ) {
        let n = glyphs.len();
        if n == 0 {
            return;
        }

        for &feat in features {
            if let Some(map) = self.single_pos.get(&feat) {
                for g in glyphs.iter_mut() {
                    if let Some(rec) = map.get(&g.glyph_id) {
                        g.x_offset += i32::from(rec.x_placement);
                        g.y_offset += i32::from(rec.y_placement);
                        g.x_advance += i32::from(rec.x_advance);
                        g.y_advance += i32::from(rec.y_advance);
                        if !g.applied_features.contains(&feat) {
                            g.applied_features.push(feat);
                        }
                    }
                }
            }
        }

        if enable_kern && n >= 2 {
            for i in 0..(n - 1) {
                let left = glyphs[i].glyph_id;
                let right = glyphs[i + 1].glyph_id;
                if let Some(rec) = self.pair_kern.get(&(left, right)) {
                    glyphs[i].x_advance += i32::from(rec.x_advance);
                    glyphs[i].x_offset += i32::from(rec.x_placement);
                    glyphs[i].y_offset += i32::from(rec.y_placement);
                    if !glyphs[i].applied_features.contains(&FeatureTag::KERN) {
                        glyphs[i].applied_features.push(FeatureTag::KERN);
                    }
                }
            }
        }

        if enable_mark {
            let mut last_base_idx: Option<usize> = None;
            for i in 0..n {
                let gid = glyphs[i].glyph_id;
                if let Some(&(mark_class, mark_anchor)) = self.mark_anchors.get(&gid) {
                    if let Some(base_idx) = last_base_idx {
                        let base_gid = glyphs[base_idx].glyph_id;
                        if let Some(&base_anchor) = self.base_anchors.get(&(base_gid, mark_class))
                        {
                            // Shift mark relative to base glyph origin (subtract preceding base advance)
                            let mut inter_adv = 0i32;
                            for g in &glyphs[base_idx..i] {
                                inter_adv += g.x_advance;
                            }
                            glyphs[i].x_offset +=
                                i32::from(base_anchor.x - mark_anchor.x) - inter_adv;
                            glyphs[i].y_offset += i32::from(base_anchor.y - mark_anchor.y);
                            glyphs[i].x_advance = 0;
                            if !glyphs[i].applied_features.contains(&FeatureTag::MARK) {
                                glyphs[i].applied_features.push(FeatureTag::MARK);
                            }
                        }
                    }
                } else {
                    last_base_idx = Some(i);
                }
            }
        }
    }
}

/// Parsed SFNT font metrics and OpenType tables used by [`OpenTypeShaper`].
#[derive(Debug, Clone, Default)]
pub struct ParsedSfntShapingData {
    pub units_per_em: u16,
    pub cmap: HashMap<char, u16>,
    pub h_advances: Vec<u16>,
    pub default_advance: u16,
    pub gsub: OpenTypeGsubTable,
    pub gpos: OpenTypeGposTable,
}

impl ParsedSfntShapingData {
    /// Parses `head`, `maxp`, `hhea`, `hmtx`, `cmap`, `GSUB`, `GPOS`, and `kern` from raw TTF/OTF/TTC bytes.
    pub fn from_font_bytes(
        bytes: &[u8],
        collection_index: u32,
    ) -> Result<Self, IntlLayoutError> {
        let face = ttf_parser::Face::parse(bytes, collection_index)
            .map_err(|_| IntlLayoutError::InvalidOpenTypeTable("unable to parse sfnt face"))?;

        let units_per_em = face.units_per_em();
        let num_glyphs = face.number_of_glyphs();
        let mut h_advances = Vec::with_capacity(num_glyphs as usize);
        for gid in 0..num_glyphs {
            let adv = face
                .glyph_hor_advance(ttf_parser::GlyphId(gid))
                .unwrap_or(units_per_em / 2);
            h_advances.push(adv);
        }

        let mut cmap = HashMap::new();
        if let Some(subtables) = face.tables().cmap {
            for sub in subtables.subtables {
                if sub.is_unicode() {
                    sub.codepoints(|cp| {
                        if let Some(ch) = char::from_u32(cp)
                            && let Some(gid) = sub.glyph_index(cp)
                        {
                            cmap.entry(ch).or_insert(gid.0);
                        }
                    });
                }
            }
        }

        let raw_face = face.raw_face();
        let gsub = raw_face
            .table(ttf_parser::Tag::from_bytes(b"GSUB"))
            .and_then(|d| OpenTypeGsubTable::parse(d).ok())
            .unwrap_or_default();

        let mut gpos = raw_face
            .table(ttf_parser::Tag::from_bytes(b"GPOS"))
            .and_then(|d| OpenTypeGposTable::parse(d).ok())
            .unwrap_or_default();

        if let Some(kern_data) = raw_face.table(ttf_parser::Tag::from_bytes(b"kern")) {
            gpos.merge_legacy_kern(kern_data);
        }

        Ok(Self {
            units_per_em,
            cmap,
            h_advances,
            default_advance: units_per_em / 2,
            gsub,
            gpos,
        })
    }

    /// Looks up the glyph ID for `ch` (`0` = `.notdef` if absent).
    #[inline]
    pub fn glyph_id(&self, ch: char) -> u16 {
        self.cmap.get(&ch).copied().unwrap_or(0)
    }

    /// Looks up the horizontal advance in font units for `glyph_id`.
    #[inline]
    pub fn advance(&self, glyph_id: u16) -> i32 {
        i32::from(
            self.h_advances
                .get(glyph_id as usize)
                .copied()
                .unwrap_or(self.default_advance),
        )
    }
}

// ----------------------------------------------------------------------------
// 4.5 Unified Shaping Pipeline (`OpenTypeShaper`, `ShapedGlyph`, `ShapedParagraph`)
// ----------------------------------------------------------------------------

/// Rich shaped glyph produced by [`OpenTypeShaper`].
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedGlyph {
    /// Font glyph ID (or Unicode scalar fallback if shaping without a loaded `cmap`).
    pub glyph_id: u16,
    /// Representative Unicode character (after Bidi mirroring, Arabic form, or vertical substitution).
    pub codepoint: char,
    /// Byte cluster offset inside the source string.
    pub cluster: u32,
    /// Horizontal advance in font units.
    pub x_advance: i32,
    /// Vertical advance in font units (non-zero in vertical writing modes).
    pub y_advance: i32,
    /// Horizontal placement offset in font units.
    pub x_offset: i32,
    /// Vertical placement offset in font units.
    pub y_offset: i32,
    /// Resolved UAX #9 Bidi embedding level (`even` = LTR, `odd` = RTL).
    pub bidi_level: u8,
    /// Resolved UAX #24 Unicode script.
    pub script: UnicodeScript,
    /// Contextual Arabic/Syriac/N'Ko joining form if applicable.
    pub arabic_form: Option<ArabicForm>,
    /// Whether UAX #9 L4 glyph mirroring applied to this glyph.
    pub is_mirrored: bool,
    /// Whether this glyph resulted from a GSUB ligature (`liga`/`rlig`/`clig`).
    pub is_ligature: bool,
    /// Whether this glyph is upright (`true`) or 90°-rotated (`false`) in vertical mode.
    pub is_upright_vertical: bool,
    /// Synthetic scale factor (`1.0` normally; `< 1.0` for synthesized small-caps/ordinals/fractions).
    pub scale: f32,
    /// OpenType feature tags applied to produce/position this glyph.
    pub applied_features: Vec<FeatureTag>,
}

/// Configuration options for [`OpenTypeShaper`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapingOptions {
    /// Requested paragraph base direction (`Auto`, `Ltr`, `Rtl`).
    pub base_direction: ParagraphBaseDirection,
    /// Writing mode (`HorizontalTb`, `VerticalRl`, `VerticalLr`).
    pub writing_mode: WritingMode,
    /// Vertical text orientation (`Mixed`, `Upright`, `Sideways`).
    pub text_orientation: TextOrientation,
    /// CSS `font-variant-*` configuration.
    pub font_variant: FontVariantConfig,
    /// Line-breaking options (Kinsoku, Thai/Lao dictionary, etc.).
    pub line_break: LineBreakOptions,
    /// Hyphenation language for optional soft-hyphen discovery.
    pub hyphenation_language: HyphenationLanguage,
    /// Additional caller-supplied OpenType features (`liga`, `kern`, `calt`, etc.).
    pub extra_features: Vec<ShapingFeature>,
    /// Enable GPOS pair kerning (`kern`).
    pub enable_kerning: bool,
    /// Enable GPOS mark attachment (`mark`/`mkmk`).
    pub enable_marks: bool,
    /// Enable Unicode/typographic fallback synthesis for `font-variant-*` when GSUB lacks lookups.
    pub synthesize_variant_fallbacks: bool,
}

impl Default for ShapingOptions {
    fn default() -> Self {
        Self {
            base_direction: ParagraphBaseDirection::Auto,
            writing_mode: WritingMode::HorizontalTb,
            text_orientation: TextOrientation::Mixed,
            font_variant: FontVariantConfig::default(),
            line_break: LineBreakOptions::default(),
            hyphenation_language: HyphenationLanguage::EnglishUs,
            extra_features: Vec::new(),
            enable_kerning: true,
            enable_marks: true,
            synthesize_variant_fallbacks: true,
        }
    }
}

/// A shaped visual run belonging to a single Bidi level and Unicode script.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedRun {
    /// Byte start offset in the source text.
    pub byte_start: usize,
    /// Exclusive byte end offset in the source text.
    pub byte_end: usize,
    /// Resolved Bidi level.
    pub bidi_level: u8,
    /// Resolved direction.
    pub direction: BidiDirection,
    /// Resolved script.
    pub script: UnicodeScript,
    /// Whether this run is upright in vertical layout.
    pub is_upright_vertical: bool,
    /// Shaped glyphs in visual order.
    pub glyphs: Vec<ShapedGlyph>,
    /// Total horizontal advance across `glyphs` in font units.
    pub total_x_advance: i32,
    /// Total vertical advance across `glyphs` in font units.
    pub total_y_advance: i32,
}

/// Full international shaping and line-break analysis for a paragraph.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedParagraph {
    /// Byte range of this paragraph in the source text.
    pub byte_start: usize,
    /// Exclusive byte end of this paragraph in the source text.
    pub byte_end: usize,
    /// Resolved UAX #9 paragraph base embedding level (`0` or `1`).
    pub base_level: u8,
    /// Resolved UAX #9 paragraph base direction.
    pub base_direction: BidiDirection,
    /// Shaped visual runs in display order.
    pub runs: Vec<ShapedRun>,
    /// UAX #14 line-break points within this paragraph.
    pub line_breaks: Vec<LineBreakPoint>,
    /// Liang hyphenation byte offsets within this paragraph.
    pub hyphenation_points: Vec<usize>,
}

/// Unified OpenType GSUB/GPOS + International Text Layout engine.
#[derive(Debug, Clone, Default)]
pub struct OpenTypeShaper {
    pub sfnt: ParsedSfntShapingData,
    pub bidi: BidiAnalyzer,
    pub arabic_joining: ArabicJoiningEngine,
    pub vertical_layout: VerticalCjkLayout,
    pub default_em_units: i32,
}

impl OpenTypeShaper {
    /// Creates an [`OpenTypeShaper`] backed by programmatic GSUB/GPOS tables and default `1000` UPM metrics.
    pub fn new() -> Self {
        Self {
            sfnt: ParsedSfntShapingData {
                units_per_em: 1000,
                default_advance: 500,
                ..Default::default()
            },
            bidi: BidiAnalyzer::new(),
            arabic_joining: ArabicJoiningEngine::new(),
            vertical_layout: VerticalCjkLayout::new(false),
            default_em_units: 1000,
        }
    }

    /// Creates an [`OpenTypeShaper`] initialized from raw TTF/OTF/TTC font bytes.
    pub fn from_font_bytes(
        bytes: &[u8],
        collection_index: u32,
    ) -> Result<Self, IntlLayoutError> {
        let sfnt = ParsedSfntShapingData::from_font_bytes(bytes, collection_index)?;
        let upem = i32::from(sfnt.units_per_em.max(1));
        Ok(Self {
            sfnt,
            bidi: BidiAnalyzer::new(),
            arabic_joining: ArabicJoiningEngine::new(),
            vertical_layout: VerticalCjkLayout::new(false),
            default_em_units: upem,
        })
    }

    /// Maps a character to a deterministic glyph ID (using loaded `cmap` if present, else `cp as u16`).
    fn resolve_glyph_id(&self, ch: char) -> u16 {
        let gid = self.sfnt.glyph_id(ch);
        if gid != 0 {
            gid
        } else if !self.sfnt.cmap.is_empty() {
            0
        } else {
            (ch as u32 & 0xFFFF) as u16
        }
    }

    /// Computes base advance for `glyph_id` / `ch` in font units.
    fn resolve_advance(&self, glyph_id: u16, ch: char, tabular_digit: bool) -> i32 {
        if !self.sfnt.h_advances.is_empty() {
            let adv = self.sfnt.advance(glyph_id);
            if tabular_digit && ch.is_ascii_digit() {
                // Normalize tabular digits to uniform width (typically digit '0' advance or 0.55 em).
                let zero_gid = self.resolve_glyph_id('0');
                return self.sfnt.advance(zero_gid);
            }
            return adv;
        }
        if tabular_digit && ch.is_ascii_digit() {
            return (self.default_em_units * 55) / 100;
        }
        if ch.is_ascii_digit() {
            // Proportional digits vary slightly by glyph shape when pnum is active.
            return match ch {
                '1' => (self.default_em_units * 42) / 100,
                '4' | '7' => (self.default_em_units * 50) / 100,
                _ => (self.default_em_units * 54) / 100,
            };
        }
        if ch == ' ' {
            return (self.default_em_units * 28) / 100;
        }
        if unicode_script(ch).prefers_vertical_upright() {
            return self.default_em_units;
        }
        (self.default_em_units * 52) / 100
    }

    /// Shapes a single logical run of `text` belonging to `script` and `direction`.
    pub fn shape_run(
        &self,
        text: &str,
        script: UnicodeScript,
        direction: BidiDirection,
        bidi_level: u8,
        options: &ShapingOptions,
    ) -> ShapedRun {
        if text.is_empty() {
            return ShapedRun {
                byte_start: 0,
                byte_end: 0,
                bidi_level,
                direction,
                script,
                is_upright_vertical: !options.writing_mode.is_vertical()
                    || script.prefers_vertical_upright(),
                glyphs: Vec::new(),
                total_x_advance: 0,
                total_y_advance: 0,
            };
        }

        let variant_proc = FontVariantProcessor::new(options.font_variant.clone());
        let mut active_tags: Vec<FeatureTag> = variant_proc
            .active_features()
            .into_iter()
            .filter(|f| f.value > 0)
            .map(|f| f.tag)
            .collect();

        for feat in &options.extra_features {
            if feat.value > 0 && !active_tags.contains(&feat.tag) {
                active_tags.push(feat.tag);
            } else if feat.value == 0 {
                active_tags.retain(|t| *t != feat.tag);
            }
        }

        // Arabic / Syriac / N'Ko cursive joining pre-pass
        let is_cursive_rtl = matches!(
            script,
            UnicodeScript::Arabic | UnicodeScript::Syriac | UnicodeScript::Nko
        );

        let mut glyph_ids: Vec<u16> = Vec::new();
        let mut codepoints: Vec<char> = Vec::new();
        let mut clusters: Vec<u32> = Vec::new();
        let mut forms: Vec<Option<ArabicForm>> = Vec::new();
        let mut scales: Vec<f32> = Vec::new();
        let mut y_shifts: Vec<f32> = Vec::new();
        let mut tabular_flags: Vec<bool> = Vec::new();
        let mut ligature_flags: Vec<bool> = Vec::new();
        let mut upright_flags: Vec<bool> = Vec::new();
        let mut applied_per_glyph: Vec<Vec<FeatureTag>> = Vec::new();

        if is_cursive_rtl {
            let shaped_ar = self.arabic_joining.shape_arabic_presentation(text);
            for item in shaped_ar {
                let disp_ch = if bidi_level & 1 == 1 {
                    bidi_mirror_glyph(item.ch).unwrap_or(item.ch)
                } else {
                    item.ch
                };
                let gid = self.resolve_glyph_id(disp_ch);
                let mut tags = Vec::new();
                if let Some(f) = item.form {
                    tags.push(f.feature_tag());
                }
                if item.is_lam_alef_ligature {
                    tags.push(FeatureTag::RLIG);
                }
                glyph_ids.push(gid);
                codepoints.push(disp_ch);
                clusters.push(item.byte_start as u32);
                forms.push(item.form);
                scales.push(1.0);
                y_shifts.push(0.0);
                tabular_flags.push(false);
                ligature_flags.push(item.is_lam_alef_ligature);
                upright_flags.push(!options.writing_mode.is_vertical());
                applied_per_glyph.push(tags);
            }
        } else {
            let tokens = variant_proc.process_text(text, options.synthesize_variant_fallbacks);
            for tok in tokens {
                let mut disp_ch = if bidi_level & 1 == 1 {
                    bidi_mirror_glyph(tok.ch).unwrap_or(tok.ch)
                } else {
                    tok.ch
                };
                let mut tags = tok.features.clone();
                let is_upright = self.vertical_layout.is_char_upright(
                    disp_ch,
                    options.writing_mode,
                    options.text_orientation,
                );
                if options.writing_mode.is_vertical()
                    && (is_upright
                        || vertical_orientation(disp_ch)
                            == VerticalOrientation::TransformedRotated)
                    && let Some(v_ch) = vertical_presentation_char(disp_ch)
                {
                    disp_ch = v_ch;
                    if !tags.contains(&FeatureTag::VERT) {
                        tags.push(FeatureTag::VERT);
                    }
                }
                if options.writing_mode.is_vertical() && is_upright && !tags.contains(&FeatureTag::VERT) {
                    tags.push(FeatureTag::VERT);
                }

                // Prefer GSUB glyph lookup from original char if a real font has smcp/frac/zero GSUB lookups,
                // otherwise use synthesized fallback char.
                let gid = if !self.sfnt.cmap.is_empty()
                    && tok.features.iter().any(|f| self.sfnt.gsub.single_by_feature.contains_key(f))
                {
                    self.resolve_glyph_id(tok.original_char)
                } else {
                    self.resolve_glyph_id(disp_ch)
                };

                glyph_ids.push(gid);
                codepoints.push(disp_ch);
                clusters.push(tok.byte_start as u32);
                forms.push(None);
                scales.push(tok.scale);
                y_shifts.push(tok.y_shift_em);
                tabular_flags.push(tok.force_tabular_advance);
                ligature_flags.push(false);
                upright_flags.push(is_upright);
                applied_per_glyph.push(tags);
            }
        }

        // Apply GSUB feature lookups (`liga`, `rlig`, `clig`, `smcp`, `c2sc`, `vert`, `vrt2`, etc.)
        if options.writing_mode.is_vertical() {
            if !active_tags.contains(&FeatureTag::VERT) {
                active_tags.push(FeatureTag::VERT);
            }
            if !active_tags.contains(&FeatureTag::VRT2) {
                active_tags.push(FeatureTag::VRT2);
            }
        }
        let prev_len = glyph_ids.len();
        self.sfnt.gsub.apply_features(
            &mut glyph_ids,
            &mut clusters,
            &mut applied_per_glyph,
            &active_tags,
        );
        let ligature_collapsed = glyph_ids.len() < prev_len;

        // Build shaped glyphs with advances & GPOS adjustments
        let mut shaped = Vec::with_capacity(glyph_ids.len());
        let mut total_x_advance = 0i32;
        let mut total_y_advance = 0i32;

        for idx in 0..glyph_ids.len() {
            let gid = glyph_ids[idx];
            let cp = codepoints.get(idx).copied().unwrap_or('\u{FFFD}');
            let scale = scales.get(idx).copied().unwrap_or(1.0);
            let y_shift = y_shifts.get(idx).copied().unwrap_or(0.0);
            let tabular = tabular_flags.get(idx).copied().unwrap_or(false);
            let is_upright = upright_flags.get(idx).copied().unwrap_or(true);
            let tags = applied_per_glyph.get(idx).cloned().unwrap_or_default();
            let is_lig = ligature_flags.get(idx).copied().unwrap_or(false)
                || (ligature_collapsed
                    && tags.iter().any(|t| {
                        *t == FeatureTag::LIGA
                            || *t == FeatureTag::RLIG
                            || *t == FeatureTag::CLIG
                    }));

            let base_adv = self.resolve_advance(gid, cp, tabular);
            let scaled_adv = ((base_adv as f32) * scale).round() as i32;
            let (x_adv, y_adv) = if options.writing_mode.is_vertical() {
                (0, scaled_adv.max(self.default_em_units / 2))
            } else {
                (scaled_adv, 0)
            };
            let y_off = (y_shift * (self.default_em_units as f32)).round() as i32;
            let mirrored = bidi_level & 1 == 1
                && bidi_mirror_glyph(cp).is_some();

            shaped.push(ShapedGlyph {
                glyph_id: gid,
                codepoint: cp,
                cluster: clusters[idx],
                x_advance: x_adv,
                y_advance: y_adv,
                x_offset: 0,
                y_offset: y_off,
                bidi_level,
                script,
                arabic_form: forms.get(idx).copied().flatten(),
                is_mirrored: mirrored,
                is_ligature: is_lig,
                is_upright_vertical: is_upright,
                scale,
                applied_features: tags,
            });
        }

        // Apply GPOS kerning & mark positioning
        self.sfnt.gpos.apply_positions(
            &mut shaped,
            options.enable_kerning,
            options.enable_marks,
            &active_tags,
        );

        // Reverse visual glyph sequence for RTL runs so glyphs are in left-to-right display order.
        if direction == BidiDirection::Rtl && shaped.len() > 1 {
            shaped.reverse();
        }

        for g in &shaped {
            total_x_advance += g.x_advance;
            total_y_advance += g.y_advance;
        }

        let all_upright = upright_flags.iter().all(|&u| u);

        ShapedRun {
            byte_start: 0,
            byte_end: text.len(),
            bidi_level,
            direction,
            script,
            is_upright_vertical: all_upright,
            glyphs: shaped,
            total_x_advance,
            total_y_advance,
        }
    }

    /// Performs complete international layout on `text`:
    /// UAX #9 Bidi -> UAX #24 Script Runs -> Arabic Joining / Font Variants / GSUB & GPOS ->
    /// Vertical CJK -> UAX #14 Line Breaking & Liang Hyphenation.
    pub fn shape_paragraph(&self, text: &str, options: &ShapingOptions) -> Vec<ShapedParagraph> {
        let paragraphs = self.bidi.analyze(text, options.base_direction);
        let breaker = Uax14LineBreaker::with_options(options.line_break);
        let hyphenator = LineHyphenator::new(options.hyphenation_language);
        let mut results = Vec::with_capacity(paragraphs.len());

        for para in paragraphs {
            let p_slice = &text[para.byte_start..para.byte_end];
            let bidi_runs = self.bidi.reorder_line(&para, 0, para.chars.len());
            let mut shaped_runs = Vec::new();

            for brun in bidi_runs {
                if brun.byte_start >= brun.byte_end || brun.byte_end > text.len() {
                    continue;
                }
                let run_slice = &text[brun.byte_start..brun.byte_end];
                let script_runs: Vec<ScriptRun<'_>> = ScriptRunIterator::new(run_slice).collect();

                // In RTL Bidi runs, sub-script runs must be emitted in reverse visual order.
                let ordered_scripts: Vec<ScriptRun<'_>> = if brun.direction == BidiDirection::Rtl {
                    script_runs.into_iter().rev().collect()
                } else {
                    script_runs
                };

                for srun in ordered_scripts {
                    if options.writing_mode.is_vertical() {
                        let vruns = self.vertical_layout.segment_vertical_runs(
                            srun.text,
                            options.writing_mode,
                            options.text_orientation,
                        );
                        for vrun in vruns {
                            let mut sr = self.shape_run(
                                vrun.text,
                                srun.script,
                                brun.direction,
                                brun.level,
                                options,
                            );
                            sr.byte_start = brun.byte_start + srun.byte_start + vrun.byte_start;
                            sr.byte_end = brun.byte_start + srun.byte_start + vrun.byte_end;
                            sr.is_upright_vertical = vrun.is_upright;
                            for g in &mut sr.glyphs {
                                g.cluster += (brun.byte_start + srun.byte_start + vrun.byte_start) as u32;
                                g.is_upright_vertical = vrun.is_upright;
                            }
                            shaped_runs.push(sr);
                        }
                    } else {
                        let mut sr = self.shape_run(
                            srun.text,
                            srun.script,
                            brun.direction,
                            brun.level,
                            options,
                        );
                        sr.byte_start = brun.byte_start + srun.byte_start;
                        sr.byte_end = brun.byte_start + srun.byte_end;
                        for g in &mut sr.glyphs {
                            g.cluster += (brun.byte_start + srun.byte_start) as u32;
                        }
                        shaped_runs.push(sr);
                    }
                }
            }

            let line_breaks = breaker
                .breaks(p_slice)
                .into_iter()
                .map(|mut pt| {
                    pt.byte_offset += para.byte_start;
                    pt
                })
                .collect();

            let hyphenation_points = hyphenator
                .hyphenation_points_in_text(p_slice)
                .into_iter()
                .map(|off| para.byte_start + off)
                .collect();

            results.push(ShapedParagraph {
                byte_start: para.byte_start,
                byte_end: para.byte_end,
                base_level: para.base_level,
                base_direction: para.base_direction,
                runs: shaped_runs,
                line_breaks,
                hyphenation_points,
            });
        }

        results
    }
}

// ----------------------------------------------------------------------------
// 4.6 Binary OpenType Table Helpers (GSUB / GPOS / ClassDef / Coverage)
// ----------------------------------------------------------------------------

#[inline]
fn be_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

#[inline]
fn be_i16(b: &[u8], at: usize) -> Option<i16> {
    be_u16(b, at).map(|v| v as i16)
}

#[inline]
fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *b.get(at)?,
        *b.get(at + 1)?,
        *b.get(at + 2)?,
        *b.get(at + 3)?,
    ]))
}

fn parse_feature_to_lookups(
    data: &[u8],
    feature_list_off: usize,
) -> Result<Vec<(FeatureTag, Vec<u16>)>, IntlLayoutError> {
    let count = be_u16(data, feature_list_off)
        .ok_or(IntlLayoutError::InvalidOpenTypeTable("FeatureList count"))? as usize;
    let mut out = Vec::with_capacity(count.min(512));
    for i in 0..count.min(512) {
        let rec = feature_list_off + 2 + i * 6;
        let tag_bytes = data
            .get(rec..rec + 4)
            .ok_or(IntlLayoutError::InvalidOpenTypeTable("FeatureRecord tag"))?;
        let tag = FeatureTag([tag_bytes[0], tag_bytes[1], tag_bytes[2], tag_bytes[3]]);
        let f_rel = be_u16(data, rec + 4).unwrap_or(0) as usize;
        let f_off = feature_list_off + f_rel;
        let l_count = be_u16(data, f_off + 2).unwrap_or(0) as usize;
        let mut indices = Vec::with_capacity(l_count.min(256));
        for k in 0..l_count.min(256) {
            if let Some(idx) = be_u16(data, f_off + 4 + k * 2) {
                indices.push(idx);
            }
        }
        out.push((tag, indices));
    }
    Ok(out)
}

fn parse_coverage(data: &[u8], off: usize) -> Option<Vec<u16>> {
    let fmt = be_u16(data, off)?;
    let count = be_u16(data, off + 2)? as usize;
    match fmt {
        1 => {
            let mut glyphs = Vec::with_capacity(count.min(65536));
            for i in 0..count.min(65536) {
                glyphs.push(be_u16(data, off + 4 + i * 2)?);
            }
            Some(glyphs)
        }
        2 => {
            let mut glyphs = Vec::new();
            for i in 0..count.min(16384) {
                let rec = off + 4 + i * 6;
                let start_g = be_u16(data, rec)?;
                let end_g = be_u16(data, rec + 2)?;
                for g in start_g..=end_g {
                    glyphs.push(g);
                }
            }
            Some(glyphs)
        }
        _ => None,
    }
}

fn parse_class_def(data: &[u8], off: usize) -> HashMap<u16, Vec<u16>> {
    let mut classes: HashMap<u16, Vec<u16>> = HashMap::new();
    let Some(fmt) = be_u16(data, off) else {
        return classes;
    };
    match fmt {
        1 => {
            let Some(start_gid) = be_u16(data, off + 2) else {
                return classes;
            };
            let count = be_u16(data, off + 4).unwrap_or(0) as usize;
            for i in 0..count.min(65536) {
                if let Some(cls) = be_u16(data, off + 6 + i * 2) {
                    classes
                        .entry(cls)
                        .or_default()
                        .push(start_gid.saturating_add(i as u16));
                }
            }
        }
        2 => {
            let count = be_u16(data, off + 2).unwrap_or(0) as usize;
            for i in 0..count.min(16384) {
                let rec = off + 4 + i * 6;
                let Some(start_g) = be_u16(data, rec) else {
                    break;
                };
                let Some(end_g) = be_u16(data, rec + 2) else {
                    break;
                };
                let Some(cls) = be_u16(data, rec + 4) else {
                    break;
                };
                let vec_ref = classes.entry(cls).or_default();
                for g in start_g..=end_g {
                    vec_ref.push(g);
                }
            }
        }
        _ => {}
    }
    classes
}

fn parse_gsub_single_into(
    data: &[u8],
    soff: usize,
    tag: FeatureTag,
    table: &mut OpenTypeGsubTable,
) {
    let Some(fmt) = be_u16(data, soff) else {
        return;
    };
    let Some(cov_rel) = be_u16(data, soff + 2) else {
        return;
    };
    let Some(cov) = parse_coverage(data, soff + cov_rel as usize) else {
        return;
    };
    match fmt {
        1 => {
            let Some(delta) = be_i16(data, soff + 4) else {
                return;
            };
            for g in cov {
                let to_g = ((g as i32) + i32::from(delta)).clamp(0, 65535) as u16;
                table.add_single_rule(tag, g, to_g);
            }
        }
        2 => {
            let count = be_u16(data, soff + 4).unwrap_or(0) as usize;
            for (i, &g) in cov.iter().take(count).enumerate() {
                if let Some(to_g) = be_u16(data, soff + 6 + i * 2) {
                    table.add_single_rule(tag, g, to_g);
                }
            }
        }
        _ => {}
    }
}

fn parse_gsub_multiple_into(
    data: &[u8],
    soff: usize,
    tag: FeatureTag,
    table: &mut OpenTypeGsubTable,
) {
    if be_u16(data, soff) != Some(1) {
        return;
    }
    let Some(cov_rel) = be_u16(data, soff + 2) else {
        return;
    };
    let Some(cov) = parse_coverage(data, soff + cov_rel as usize) else {
        return;
    };
    let count = be_u16(data, soff + 4).unwrap_or(0) as usize;
    for (i, &g) in cov.iter().take(count).enumerate() {
        let Some(seq_rel) = be_u16(data, soff + 6 + i * 2) else {
            continue;
        };
        let seq_off = soff + seq_rel as usize;
        let g_count = be_u16(data, seq_off).unwrap_or(0) as usize;
        let mut seq = Vec::with_capacity(g_count);
        for k in 0..g_count {
            if let Some(sub_g) = be_u16(data, seq_off + 2 + k * 2) {
                seq.push(sub_g);
            }
        }
        if !seq.is_empty() {
            table.add_multiple_rule(tag, g, seq);
        }
    }
}

fn parse_gsub_ligature_into(
    data: &[u8],
    soff: usize,
    tag: FeatureTag,
    table: &mut OpenTypeGsubTable,
) {
    if be_u16(data, soff) != Some(1) {
        return;
    }
    let Some(cov_rel) = be_u16(data, soff + 2) else {
        return;
    };
    let Some(cov) = parse_coverage(data, soff + cov_rel as usize) else {
        return;
    };
    let count = be_u16(data, soff + 4).unwrap_or(0) as usize;
    for (i, &first_g) in cov.iter().take(count).enumerate() {
        let Some(set_rel) = be_u16(data, soff + 6 + i * 2) else {
            continue;
        };
        let set_off = soff + set_rel as usize;
        let lig_count = be_u16(data, set_off).unwrap_or(0) as usize;
        for l in 0..lig_count {
            let Some(lig_rel) = be_u16(data, set_off + 2 + l * 2) else {
                continue;
            };
            let lig_off = set_off + lig_rel as usize;
            let Some(lig_glyph) = be_u16(data, lig_off) else {
                continue;
            };
            let comp_count = be_u16(data, lig_off + 2).unwrap_or(0) as usize;
            if comp_count < 2 {
                continue;
            }
            let mut comps = Vec::with_capacity(comp_count);
            comps.push(first_g);
            for c in 0..(comp_count - 1) {
                if let Some(cg) = be_u16(data, lig_off + 4 + c * 2) {
                    comps.push(cg);
                }
            }
            if comps.len() == comp_count {
                table.add_ligature_rule(tag, &comps, lig_glyph);
            }
        }
    }
}

fn value_record_byte_len(val_fmt: u16) -> usize {
    (val_fmt & 0x00FF).count_ones() as usize * 2
}

fn parse_value_record(data: &[u8], off: usize, val_fmt: u16) -> GposValueRecord {
    let mut rec = GposValueRecord::default();
    let mut cur = off;
    if val_fmt & 0x0001 != 0 {
        rec.x_placement = be_i16(data, cur).unwrap_or(0);
        cur += 2;
    }
    if val_fmt & 0x0002 != 0 {
        rec.y_placement = be_i16(data, cur).unwrap_or(0);
        cur += 2;
    }
    if val_fmt & 0x0004 != 0 {
        rec.x_advance = be_i16(data, cur).unwrap_or(0);
        cur += 2;
    }
    if val_fmt & 0x0008 != 0 {
        rec.y_advance = be_i16(data, cur).unwrap_or(0);
    }
    rec
}

fn parse_gpos_single_into(
    data: &[u8],
    soff: usize,
    tag: FeatureTag,
    table: &mut OpenTypeGposTable,
) {
    let Some(fmt) = be_u16(data, soff) else {
        return;
    };
    let Some(cov_rel) = be_u16(data, soff + 2) else {
        return;
    };
    let Some(val_fmt) = be_u16(data, soff + 4) else {
        return;
    };
    let Some(cov) = parse_coverage(data, soff + cov_rel as usize) else {
        return;
    };
    match fmt {
        1 => {
            let rec = parse_value_record(data, soff + 6, val_fmt);
            for g in cov {
                table.add_single_pos(tag, g, rec);
            }
        }
        2 => {
            let count = be_u16(data, soff + 6).unwrap_or(0) as usize;
            let stride = value_record_byte_len(val_fmt);
            for (i, &g) in cov.iter().take(count).enumerate() {
                let rec = parse_value_record(data, soff + 8 + i * stride, val_fmt);
                table.add_single_pos(tag, g, rec);
            }
        }
        _ => {}
    }
}

fn parse_gpos_pair_into(data: &[u8], soff: usize, table: &mut OpenTypeGposTable) {
    let Some(fmt) = be_u16(data, soff) else {
        return;
    };
    let Some(cov_rel) = be_u16(data, soff + 2) else {
        return;
    };
    let Some(vf1) = be_u16(data, soff + 4) else {
        return;
    };
    let Some(vf2) = be_u16(data, soff + 6) else {
        return;
    };
    let Some(cov) = parse_coverage(data, soff + cov_rel as usize) else {
        return;
    };
    let len1 = value_record_byte_len(vf1);
    let len2 = value_record_byte_len(vf2);

    match fmt {
        1 => {
            let count = be_u16(data, soff + 8).unwrap_or(0) as usize;
            let rec_size = 2 + len1 + len2;
            for (i, &first_g) in cov.iter().take(count).enumerate() {
                let Some(ps_rel) = be_u16(data, soff + 10 + i * 2) else {
                    continue;
                };
                let ps_off = soff + ps_rel as usize;
                let pair_count = be_u16(data, ps_off).unwrap_or(0) as usize;
                for p in 0..pair_count {
                    let p_off = ps_off + 2 + p * rec_size;
                    let Some(second_g) = be_u16(data, p_off) else {
                        break;
                    };
                    let vr1 = parse_value_record(data, p_off + 2, vf1);
                    if vr1.x_advance != 0 || vr1.x_placement != 0 || vr1.y_placement != 0 {
                        table.pair_kern.insert((first_g, second_g), vr1);
                    }
                }
            }
        }
        2 => {
            let Some(cd1_rel) = be_u16(data, soff + 8) else {
                return;
            };
            let Some(cd2_rel) = be_u16(data, soff + 10) else {
                return;
            };
            let c1_count = be_u16(data, soff + 12).unwrap_or(0) as usize;
            let c2_count = be_u16(data, soff + 14).unwrap_or(0) as usize;
            let c1_map = parse_class_def(data, soff + cd1_rel as usize);
            let c2_map = parse_class_def(data, soff + cd2_rel as usize);
            let cov_set: HashSet<u16> = cov.into_iter().collect();
            let rec_size = len1 + len2;
            let mut cur = soff + 16;

            for c1 in 0..c1_count {
                let c1_glyphs = c1_map.get(&(c1 as u16));
                for c2 in 0..c2_count {
                    let vr1 = parse_value_record(data, cur, vf1);
                    cur += rec_size;
                    if (vr1.x_advance != 0 || vr1.x_placement != 0 || vr1.y_placement != 0)
                        && let Some(g1_list) = c1_glyphs
                        && let Some(g2_list) = c2_map.get(&(c2 as u16))
                    {
                        for &g1 in g1_list {
                            if cov_set.contains(&g1) {
                                for &g2 in g2_list {
                                    table.pair_kern.insert((g1, g2), vr1);
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn parse_anchor(data: &[u8], off: usize) -> Option<GposAnchor> {
    let _fmt = be_u16(data, off)?;
    let x = be_i16(data, off + 2)?;
    let y = be_i16(data, off + 4)?;
    Some(GposAnchor { x, y })
}

fn parse_gpos_mark_to_base_into(data: &[u8], soff: usize, table: &mut OpenTypeGposTable) {
    if be_u16(data, soff) != Some(1) {
        return;
    }
    let Some(mark_cov_rel) = be_u16(data, soff + 2) else {
        return;
    };
    let Some(base_cov_rel) = be_u16(data, soff + 4) else {
        return;
    };
    let Some(class_count) = be_u16(data, soff + 6) else {
        return;
    };
    let Some(mark_arr_rel) = be_u16(data, soff + 8) else {
        return;
    };
    let Some(base_arr_rel) = be_u16(data, soff + 10) else {
        return;
    };

    let Some(mark_cov) = parse_coverage(data, soff + mark_cov_rel as usize) else {
        return;
    };
    let Some(base_cov) = parse_coverage(data, soff + base_cov_rel as usize) else {
        return;
    };

    let mark_arr_off = soff + mark_arr_rel as usize;
    let mark_count = be_u16(data, mark_arr_off).unwrap_or(0) as usize;
    for (i, &m_gid) in mark_cov.iter().take(mark_count).enumerate() {
        let rec = mark_arr_off + 2 + i * 4;
        let Some(m_cls) = be_u16(data, rec) else {
            break;
        };
        let Some(a_rel) = be_u16(data, rec + 2) else {
            break;
        };
        if let Some(anchor) = parse_anchor(data, mark_arr_off + a_rel as usize) {
            table.mark_anchors.insert(m_gid, (m_cls, anchor));
        }
    }

    let base_arr_off = soff + base_arr_rel as usize;
    let base_count = be_u16(data, base_arr_off).unwrap_or(0) as usize;
    let cc = class_count as usize;
    for (i, &b_gid) in base_cov.iter().take(base_count).enumerate() {
        for cls in 0..cc {
            let rec = base_arr_off + 2 + (i * cc + cls) * 2;
            let Some(a_rel) = be_u16(data, rec) else {
                continue;
            };
            if a_rel != 0
                && let Some(anchor) = parse_anchor(data, base_arr_off + a_rel as usize)
            {
                table.base_anchors.insert((b_gid, cls as u16), anchor);
            }
        }
    }
}
