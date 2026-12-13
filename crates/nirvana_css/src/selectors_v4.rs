//! W3C Selectors Level 4 Parser, Specificity Calculator, Evaluator,
//! `@supports selector(...)` Feature-Query Evaluator, and CSS Nesting Level 1 `&` Desugaring.
//!
//! Implements:
//! - `:is(...)` (forgiving selector list; max specificity of valid arguments)
//! - `:where(...)` (forgiving selector list; always `(0, 0, 0)` specificity)
//! - `:not(...)` (Selectors Level 4 complex selector list; max specificity of arguments)
//! - `:has(...)` (relational selector matching: child `>`, descendant ` `, next-sibling `+`,
//!   subsequent-sibling `~`, chained complex selectors, forgiving list, no nested `:has()`)
//! - `:nth-child(An+B of S)` and `:nth-last-child(An+B of S)` filtered `An+B` parser & matcher
//! - Full Selectors Level 4 attribute selectors (all 7 operators + `i`/`s` case sensitivity),
//!   tree-structural, linguistic (`:lang()`), directional (`:dir()`), and state pseudo-classes
//! - `@supports selector(...)` boolean condition parser & feature-query evaluator
//! - CSS Nesting Level 1 `&` rule desugaring (explicit `&`, implicit descendant combinator,
//!   leading-combinator relative selectors, multi-selector `:is(...)` wrapping, and at-rule bubbling).
#![forbid(unsafe_code)]

use crate::ast::Specificity;
use std::collections::{HashMap, HashSet};
use std::fmt;

// ============================================================================
// 1. Diagnostics & Error Types
// ============================================================================

/// Categorized error produced when parsing Selectors Level 4, `An+B`, `@supports`,
/// or CSS Nesting rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectorErrorKind {
    EmptySelector,
    UnexpectedEof,
    UnexpectedToken,
    UnclosedParen,
    UnclosedBracket,
    InvalidCombinator,
    InvalidAttributeSelector,
    InvalidAnPlusB,
    InvalidPseudoClass,
    InvalidPseudoElement,
    NestedHasDisallowed,
    PseudoElementInFunctionalPseudo,
    InvalidRelativeSelector,
    InvalidSupportsQuery,
    InvalidNestingRule,
}

/// Parse error with byte offset and human-readable message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorParseError {
    pub kind: SelectorErrorKind,
    pub offset: usize,
    pub message: String,
}

impl SelectorParseError {
    pub fn new(kind: SelectorErrorKind, offset: usize, message: impl Into<String>) -> Self {
        Self {
            kind,
            offset,
            message: message.into(),
        }
    }
}

impl fmt::Display for SelectorParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} at byte {}: {}", self.kind, self.offset, self.message)
    }
}

impl std::error::Error for SelectorParseError {}

// ============================================================================
// 2. Specificity Helpers (Selectors Level 4 §16)
// ============================================================================

/// Extension helpers for `crate::ast::Specificity` arithmetic.
pub trait SpecificityExt {
    fn zero() -> Self;
    fn id() -> Self;
    fn class() -> Self;
    fn tag() -> Self;
    fn add_saturating(self, rhs: Self) -> Self;
    fn max_of(iter: impl IntoIterator<Item = Self>) -> Self;
}

impl SpecificityExt for Specificity {
    #[inline]
    fn zero() -> Self {
        Specificity::new(0, 0, 0)
    }

    #[inline]
    fn id() -> Self {
        Specificity::new(1, 0, 0)
    }

    #[inline]
    fn class() -> Self {
        Specificity::new(0, 1, 0)
    }

    #[inline]
    fn tag() -> Self {
        Specificity::new(0, 0, 1)
    }

    #[inline]
    fn add_saturating(self, rhs: Self) -> Self {
        Specificity::new(
            self.ids.saturating_add(rhs.ids),
            self.classes.saturating_add(rhs.classes),
            self.tags.saturating_add(rhs.tags),
        )
    }

    #[inline]
    fn max_of(iter: impl IntoIterator<Item = Self>) -> Self {
        iter.into_iter().max().unwrap_or_else(Self::zero)
    }
}

// ============================================================================
// 3. An+B Microsyntax (CSS Syntax Level 3 §6)
// ============================================================================

/// Parsed `An+B` formula used by `:nth-child()`, `:nth-last-child()`,
/// `:nth-of-type()`, and `:nth-last-of-type()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AnPlusB {
    pub a: i32,
    pub b: i32,
}

impl AnPlusB {
    pub const EVEN: Self = Self { a: 2, b: 0 };
    pub const ODD: Self = Self { a: 2, b: 1 };

    pub const fn new(a: i32, b: i32) -> Self {
        Self { a, b }
    }

    /// Parses a W3C CSS Syntax Level 3 §6 `<an+b>` expression.
    ///
    /// Supports `odd`, `even`, `2n+1`, `2n-1`, `2n + 1`, `2n - 1`, `-n+3`,
    /// `+n`, `n`, `-n`, `3n`, `5`, `+5`, `-0n+4`, etc.
    pub fn parse(input: &str) -> Result<Self, SelectorParseError> {
        let s = input.trim();
        if s.is_empty() {
            return Err(SelectorParseError::new(
                SelectorErrorKind::InvalidAnPlusB,
                0,
                "empty An+B expression",
            ));
        }

        let lower = s.to_ascii_lowercase();
        if lower == "odd" {
            return Ok(Self::ODD);
        }
        if lower == "even" {
            return Ok(Self::EVEN);
        }

        // Pure integer (no 'n')
        if !lower.contains('n') {
            if let Some(b) = parse_signed_int_strict(&lower) {
                return Ok(Self { a: 0, b });
            }
            return Err(SelectorParseError::new(
                SelectorErrorKind::InvalidAnPlusB,
                0,
                format!("invalid integer in An+B: `{s}`"),
            ));
        }

        let n_pos = lower.find('n').expect("checked contains('n')");
        let a_part = &lower[..n_pos];
        let rest = &lower[n_pos + 1..];

        // Parse A coefficient (no whitespace allowed between sign/digits and 'n')
        let a = match a_part {
            "" | "+" => 1,
            "-" => -1,
            _ => parse_signed_int_strict(a_part).ok_or_else(|| {
                SelectorParseError::new(
                    SelectorErrorKind::InvalidAnPlusB,
                    0,
                    format!("invalid A coefficient in An+B: `{s}`"),
                )
            })?,
        };

        let rest_trimmed = rest.trim();
        if rest_trimmed.is_empty() {
            return Ok(Self { a, b: 0 });
        }

        // Must begin with '+' or '-' (optional whitespace allowed after sign)
        let bytes = rest_trimmed.as_bytes();
        let (sign, after_sign) = match bytes[0] {
            b'+' => (1i32, rest_trimmed[1..].trim_start()),
            b'-' => (-1i32, rest_trimmed[1..].trim_start()),
            _ => {
                return Err(SelectorParseError::new(
                    SelectorErrorKind::InvalidAnPlusB,
                    n_pos + 1,
                    format!("expected '+' or '-' after 'n' in An+B: `{s}`"),
                ));
            }
        };

        if after_sign.is_empty() || !after_sign.bytes().all(|c| c.is_ascii_digit()) {
            return Err(SelectorParseError::new(
                SelectorErrorKind::InvalidAnPlusB,
                n_pos + 1,
                format!("invalid B offset in An+B: `{s}`"),
            ));
        }

        let mag: i32 = after_sign.parse().map_err(|_| {
            SelectorParseError::new(
                SelectorErrorKind::InvalidAnPlusB,
                n_pos + 1,
                format!("B offset overflow in An+B: `{s}`"),
            )
        })?;

        let b = sign.checked_mul(mag).ok_or_else(|| {
            SelectorParseError::new(
                SelectorErrorKind::InvalidAnPlusB,
                n_pos + 1,
                "signed B offset overflow",
            )
        })?;

        Ok(Self { a, b })
    }

    /// Returns `true` if the 1-based sibling index `index` (`>= 1`) satisfies `A*n + B = index`
    /// for some non-negative integer `n >= 0`.
    #[inline]
    pub fn matches_index(self, index: usize) -> bool {
        if index == 0 {
            return false;
        }
        let Ok(idx) = i64::try_from(index) else {
            return false;
        };
        let a = i64::from(self.a);
        let b = i64::from(self.b);

        if a == 0 {
            return idx == b;
        }

        let diff = idx - b;
        if diff % a != 0 {
            return false;
        }
        let n = diff / a;
        n >= 0
    }

    /// Returns all 1-based indices in `1..=max_index` matched by this formula.
    pub fn matching_indices(self, max_index: usize) -> Vec<usize> {
        (1..=max_index).filter(|&i| self.matches_index(i)).collect()
    }
}

fn parse_signed_int_strict(s: &str) -> Option<i32> {
    if s.is_empty() {
        return None;
    }
    let (sign, digits) = if let Some(rest) = s.strip_prefix('+') {
        (1i32, rest)
    } else if let Some(rest) = s.strip_prefix('-') {
        (-1i32, rest)
    } else {
        (1i32, s)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mag: i32 = digits.parse().ok()?;
    sign.checked_mul(mag)
}

impl fmt::Display for AnPlusB {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.a, self.b) {
            (0, b) => write!(f, "{b}"),
            (1, 0) => write!(f, "n"),
            (-1, 0) => write!(f, "-n"),
            (a, 0) => write!(f, "{a}n"),
            (1, b) if b > 0 => write!(f, "n+{b}"),
            (1, b) => write!(f, "n{b}"),
            (-1, b) if b > 0 => write!(f, "-n+{b}"),
            (-1, b) => write!(f, "-n{b}"),
            (a, b) if b > 0 => write!(f, "{a}n+{b}"),
            (a, b) => write!(f, "{a}n{b}"),
        }
    }
}

// ============================================================================
// 4. Selectors Level 4 AST
// ============================================================================

/// CSS Namespace prefix on type, universal, or attribute selectors.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NamespacePrefix {
    /// `*|` — matches any namespace (including no namespace).
    Any,
    /// `|` — matches only elements/attributes in no namespace.
    Empty,
    /// `prefix|` — matches a named namespace prefix.
    Named(String),
}

impl fmt::Display for NamespacePrefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Any => write!(f, "*|"),
            Self::Empty => write!(f, "|"),
            Self::Named(p) => write!(f, "{p}|"),
        }
    }
}

/// Attribute matching operators (Selectors Level 4 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttrMatcher {
    /// `[attr]`
    Exists,
    /// `[attr=val]`
    Exact,
    /// `[attr~=val]` (whitespace-separated word)
    Includes,
    /// `[attr|=val]` (exact or prefix followed by `-`)
    DashMatch,
    /// `[attr^=val]` (prefix)
    Prefix,
    /// `[attr$=val]` (suffix)
    Suffix,
    /// `[attr*=val]` (substring)
    Contains,
}

impl fmt::Display for AttrMatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exists => Ok(()),
            Self::Exact => write!(f, "="),
            Self::Includes => write!(f, "~="),
            Self::DashMatch => write!(f, "|="),
            Self::Prefix => write!(f, "^="),
            Self::Suffix => write!(f, "$="),
            Self::Contains => write!(f, "*="),
        }
    }
}

/// Attribute value case-sensitivity flag (`i` / `s`) per Selectors Level 4 §6.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CaseSensitivity {
    #[default]
    Default,
    AsciiCaseInsensitive,
    CaseSensitive,
}

/// Text direction for `:dir(ltr | rtl)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextDirection {
    Ltr,
    Rtl,
}

/// Combinator linking two compound selectors (Selectors Level 4 §14–15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CombinatorV4 {
    /// `A B`
    Descendant,
    /// `A > B`
    Child,
    /// `A + B`
    NextSibling,
    /// `A ~ B`
    SubsequentSibling,
    /// `A || B` (column combinator, Selectors Level 4 §15.1)
    Column,
}

impl fmt::Display for CombinatorV4 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Descendant => write!(f, " "),
            Self::Child => write!(f, " > "),
            Self::NextSibling => write!(f, " + "),
            Self::SubsequentSibling => write!(f, " ~ "),
            Self::Column => write!(f, " || "),
        }
    }
}

/// Pseudo-elements (Selectors Level 4 & CSS Pseudo-Elements Level 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PseudoElementV4 {
    Before,
    After,
    FirstLine,
    FirstLetter,
    Selection,
    Marker,
    Placeholder,
    Backdrop,
    FileSelectorButton,
    Cue,
    Part(Vec<String>),
    Slotted(Box<ComplexSelectorV4>),
}

impl PseudoElementV4 {
    pub fn specificity(&self) -> Specificity {
        match self {
            Self::Slotted(inner) => Specificity::tag().add_saturating(inner.specificity()),
            _ => Specificity::tag(),
        }
    }
}

impl fmt::Display for PseudoElementV4 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Before => write!(f, "::before"),
            Self::After => write!(f, "::after"),
            Self::FirstLine => write!(f, "::first-line"),
            Self::FirstLetter => write!(f, "::first-letter"),
            Self::Selection => write!(f, "::selection"),
            Self::Marker => write!(f, "::marker"),
            Self::Placeholder => write!(f, "::placeholder"),
            Self::Backdrop => write!(f, "::backdrop"),
            Self::FileSelectorButton => write!(f, "::file-selector-button"),
            Self::Cue => write!(f, "::cue"),
            Self::Part(parts) => write!(f, "::part({})", parts.join(" ")),
            Self::Slotted(sel) => write!(f, "::slotted({sel})"),
        }
    }
}

/// Pseudo-classes (Selectors Level 4 §4, §7–§13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PseudoClassV4 {
    // Logical & Relational Combinations (§4)
    Is(SelectorListV4),
    Where(SelectorListV4),
    Not(SelectorListV4),
    Has(Vec<RelativeSelectorV4>),

    // Tree-Structural (§13)
    Root,
    Empty,
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthChild(AnPlusB, Option<Box<SelectorListV4>>),
    NthLastChild(AnPlusB, Option<Box<SelectorListV4>>),
    NthOfType(AnPlusB),
    NthLastOfType(AnPlusB),

    // Location & Scope (§7)
    AnyLink,
    Link,
    Visited,
    LocalLink,
    Target,
    TargetWithin,
    Scope,

    // User Action (§8)
    Hover,
    Active,
    Focus,
    FocusVisible,
    FocusWithin,

    // Linguistic (§10)
    Dir(TextDirection),
    Lang(Vec<String>),

    // Input & UI State (§11)
    Enabled,
    Disabled,
    ReadOnly,
    ReadWrite,
    PlaceholderShown,
    Default,
    Checked,
    Indeterminate,
    Blank,
    Valid,
    Invalid,
    InRange,
    OutOfRange,
    Required,
    Optional,
    UserValid,
    UserInvalid,
    Autofill,
    Modal,
    Fullscreen,
    Defined,

    // Shadow DOM Scoping
    Host(Option<Box<CompoundSelectorV4>>),
    HostContext(Box<CompoundSelectorV4>),
}

impl PseudoClassV4 {
    /// Computes W3C Selectors Level 4 §16 specificity for this pseudo-class.
    pub fn specificity(&self) -> Specificity {
        match self {
            // §16: `:where()` always has specificity (0, 0, 0).
            Self::Where(_) => Specificity::zero(),
            // §16: `:is()` and `:not()` take the max specificity of their argument list.
            Self::Is(list) | Self::Not(list) => list.max_specificity(),
            // §16: `:has()` takes the max specificity of its relative selector list.
            Self::Has(rel_list) => {
                Specificity::max_of(rel_list.iter().map(|r| r.selector.specificity()))
            }
            // §16: `:nth-child(An+B of S)` = (0, 1, 0) + max specificity of S.
            Self::NthChild(_, Some(filter)) | Self::NthLastChild(_, Some(filter)) => {
                Specificity::class().add_saturating(filter.max_specificity())
            }
            Self::Host(Some(compound)) | Self::HostContext(compound) => {
                Specificity::class().add_saturating(compound.specificity())
            }
            _ => Specificity::class(),
        }
    }
}

impl fmt::Display for PseudoClassV4 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Is(list) => write!(f, ":is({list})"),
            Self::Where(list) => write!(f, ":where({list})"),
            Self::Not(list) => write!(f, ":not({list})"),
            Self::Has(rels) => {
                write!(f, ":has(")?;
                for (i, r) in rels.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{r}")?;
                }
                write!(f, ")")
            }
            Self::Root => write!(f, ":root"),
            Self::Empty => write!(f, ":empty"),
            Self::FirstChild => write!(f, ":first-child"),
            Self::LastChild => write!(f, ":last-child"),
            Self::OnlyChild => write!(f, ":only-child"),
            Self::FirstOfType => write!(f, ":first-of-type"),
            Self::LastOfType => write!(f, ":last-of-type"),
            Self::OnlyOfType => write!(f, ":only-of-type"),
            Self::NthChild(ab, None) => write!(f, ":nth-child({ab})"),
            Self::NthChild(ab, Some(s)) => write!(f, ":nth-child({ab} of {s})"),
            Self::NthLastChild(ab, None) => write!(f, ":nth-last-child({ab})"),
            Self::NthLastChild(ab, Some(s)) => write!(f, ":nth-last-child({ab} of {s})"),
            Self::NthOfType(ab) => write!(f, ":nth-of-type({ab})"),
            Self::NthLastOfType(ab) => write!(f, ":nth-last-of-type({ab})"),
            Self::AnyLink => write!(f, ":any-link"),
            Self::Link => write!(f, ":link"),
            Self::Visited => write!(f, ":visited"),
            Self::LocalLink => write!(f, ":local-link"),
            Self::Target => write!(f, ":target"),
            Self::TargetWithin => write!(f, ":target-within"),
            Self::Scope => write!(f, ":scope"),
            Self::Hover => write!(f, ":hover"),
            Self::Active => write!(f, ":active"),
            Self::Focus => write!(f, ":focus"),
            Self::FocusVisible => write!(f, ":focus-visible"),
            Self::FocusWithin => write!(f, ":focus-within"),
            Self::Dir(TextDirection::Ltr) => write!(f, ":dir(ltr)"),
            Self::Dir(TextDirection::Rtl) => write!(f, ":dir(rtl)"),
            Self::Lang(langs) => write!(f, ":lang({})", langs.join(", ")),
            Self::Enabled => write!(f, ":enabled"),
            Self::Disabled => write!(f, ":disabled"),
            Self::ReadOnly => write!(f, ":read-only"),
            Self::ReadWrite => write!(f, ":read-write"),
            Self::PlaceholderShown => write!(f, ":placeholder-shown"),
            Self::Default => write!(f, ":default"),
            Self::Checked => write!(f, ":checked"),
            Self::Indeterminate => write!(f, ":indeterminate"),
            Self::Blank => write!(f, ":blank"),
            Self::Valid => write!(f, ":valid"),
            Self::Invalid => write!(f, ":invalid"),
            Self::InRange => write!(f, ":in-range"),
            Self::OutOfRange => write!(f, ":out-of-range"),
            Self::Required => write!(f, ":required"),
            Self::Optional => write!(f, ":optional"),
            Self::UserValid => write!(f, ":user-valid"),
            Self::UserInvalid => write!(f, ":user-invalid"),
            Self::Autofill => write!(f, ":autofill"),
            Self::Modal => write!(f, ":modal"),
            Self::Fullscreen => write!(f, ":fullscreen"),
            Self::Defined => write!(f, ":defined"),
            Self::Host(None) => write!(f, ":host"),
            Self::Host(Some(c)) => write!(f, ":host({c})"),
            Self::HostContext(c) => write!(f, ":host-context({c})"),
        }
    }
}

/// A single simple selector within a compound selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimpleSelectorV4 {
    Universal(Option<NamespacePrefix>),
    Type {
        namespace: Option<NamespacePrefix>,
        name: String,
    },
    Id(String),
    Class(String),
    Attribute {
        namespace: Option<NamespacePrefix>,
        name: String,
        matcher: AttrMatcher,
        value: Option<String>,
        case_sensitivity: CaseSensitivity,
    },
    PseudoClass(PseudoClassV4),
    PseudoElement(PseudoElementV4),
    /// CSS Nesting Level 1 `&` placeholder.
    Nesting,
}

impl SimpleSelectorV4 {
    pub fn specificity(&self) -> Specificity {
        match self {
            Self::Universal(_) | Self::Nesting => Specificity::zero(),
            Self::Type { .. } => Specificity::tag(),
            Self::Id(_) => Specificity::id(),
            Self::Class(_) | Self::Attribute { .. } => Specificity::class(),
            Self::PseudoClass(pc) => pc.specificity(),
            Self::PseudoElement(pe) => pe.specificity(),
        }
    }

    pub fn is_pseudo_element(&self) -> bool {
        matches!(self, Self::PseudoElement(_))
    }
}

impl fmt::Display for SimpleSelectorV4 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Universal(Some(ns)) => write!(f, "{ns}*"),
            Self::Universal(None) => write!(f, "*"),
            Self::Type { namespace: Some(ns), name } => write!(f, "{ns}{name}"),
            Self::Type { namespace: None, name } => write!(f, "{name}"),
            Self::Id(id) => write!(f, "#{id}"),
            Self::Class(cls) => write!(f, ".{cls}"),
            Self::Attribute {
                namespace,
                name,
                matcher,
                value,
                case_sensitivity,
            } => {
                write!(f, "[")?;
                if let Some(ns) = namespace {
                    write!(f, "{ns}")?;
                }
                write!(f, "{name}")?;
                if *matcher != AttrMatcher::Exists {
                    write!(f, "{matcher}")?;
                    if let Some(v) = value {
                        write!(f, "\"{}\"", escape_css_string(v))?;
                    }
                    match case_sensitivity {
                        CaseSensitivity::AsciiCaseInsensitive => write!(f, " i")?,
                        CaseSensitivity::CaseSensitive => write!(f, " s")?,
                        CaseSensitivity::Default => {}
                    }
                }
                write!(f, "]")
            }
            Self::PseudoClass(pc) => write!(f, "{pc}"),
            Self::PseudoElement(pe) => write!(f, "{pe}"),
            Self::Nesting => write!(f, "&"),
        }
    }
}

fn escape_css_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(ch),
        }
    }
    out
}

/// A sequence of simple selectors matching a single element (e.g., `div.card#main[data-x="1"]:hover`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompoundSelectorV4 {
    pub simple_selectors: Vec<SimpleSelectorV4>,
}

impl CompoundSelectorV4 {
    pub fn new(simple_selectors: Vec<SimpleSelectorV4>) -> Self {
        Self { simple_selectors }
    }

    pub fn specificity(&self) -> Specificity {
        self.simple_selectors
            .iter()
            .fold(Specificity::zero(), |acc, s| acc.add_saturating(s.specificity()))
    }

    pub fn contains_nesting(&self) -> bool {
        self.simple_selectors.iter().any(|s| match s {
            SimpleSelectorV4::Nesting => true,
            SimpleSelectorV4::PseudoClass(
                PseudoClassV4::Is(l) | PseudoClassV4::Where(l) | PseudoClassV4::Not(l),
            ) => l.contains_nesting(),
            SimpleSelectorV4::PseudoClass(PseudoClassV4::Has(rels)) => {
                rels.iter().any(|r| r.selector.contains_nesting())
            }
            SimpleSelectorV4::PseudoClass(
                PseudoClassV4::NthChild(_, Some(l)) | PseudoClassV4::NthLastChild(_, Some(l)),
            ) => l.contains_nesting(),
            _ => false,
        })
    }

    pub fn has_pseudo_element(&self) -> bool {
        self.simple_selectors.iter().any(SimpleSelectorV4::is_pseudo_element)
    }
}

impl fmt::Display for CompoundSelectorV4 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for s in &self.simple_selectors {
            write!(f, "{s}")?;
        }
        Ok(())
    }
}

/// A complex selector stored left-to-right:
/// `compounds[0] combinators[0] compounds[1] combinators[1] ... compounds[k]`
/// where `compounds.len() == combinators.len() + 1` and `compounds.last()` is the subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComplexSelectorV4 {
    pub compounds: Vec<CompoundSelectorV4>,
    pub combinators: Vec<CombinatorV4>,
}

impl ComplexSelectorV4 {
    pub fn from_compound(compound: CompoundSelectorV4) -> Self {
        Self {
            compounds: vec![compound],
            combinators: Vec::new(),
        }
    }

    pub fn subject(&self) -> &CompoundSelectorV4 {
        self.compounds.last().expect("ComplexSelectorV4 always has >= 1 compound")
    }

    pub fn specificity(&self) -> Specificity {
        self.compounds
            .iter()
            .fold(Specificity::zero(), |acc, c| acc.add_saturating(c.specificity()))
    }

    pub fn contains_nesting(&self) -> bool {
        self.compounds.iter().any(CompoundSelectorV4::contains_nesting)
    }

    pub fn has_pseudo_element(&self) -> bool {
        self.compounds.iter().any(CompoundSelectorV4::has_pseudo_element)
    }
}

impl fmt::Display for ComplexSelectorV4 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, comp) in self.compounds.iter().enumerate() {
            if i > 0 {
                write!(f, "{}", self.combinators[i - 1])?;
            }
            write!(f, "{comp}")?;
        }
        Ok(())
    }
}

/// A relative selector used inside `:has(...)` (and CSS Nesting relative rules).
///
/// E.g., `> img`, `+ p.lead`, `~ .item`, or `.descendant` (implicit `CombinatorV4::Descendant`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelativeSelectorV4 {
    pub combinator: CombinatorV4,
    pub selector: ComplexSelectorV4,
}

impl RelativeSelectorV4 {
    pub fn specificity(&self) -> Specificity {
        self.selector.specificity()
    }
}

impl fmt::Display for RelativeSelectorV4 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.combinator {
            CombinatorV4::Descendant => write!(f, "{}", self.selector),
            CombinatorV4::Child => write!(f, "> {}", self.selector),
            CombinatorV4::NextSibling => write!(f, "+ {}", self.selector),
            CombinatorV4::SubsequentSibling => write!(f, "~ {}", self.selector),
            CombinatorV4::Column => write!(f, "|| {}", self.selector),
        }
    }
}

/// A comma-separated list of complex selectors.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelectorListV4 {
    pub selectors: Vec<ComplexSelectorV4>,
}

impl SelectorListV4 {
    pub fn new(selectors: Vec<ComplexSelectorV4>) -> Self {
        Self { selectors }
    }

    pub fn is_empty(&self) -> bool {
        self.selectors.is_empty()
    }

    /// Maximum specificity across all selectors in the list (used by `:is()`, `:not()`,
    /// `:nth-child(... of S)`).
    pub fn max_specificity(&self) -> Specificity {
        Specificity::max_of(self.selectors.iter().map(ComplexSelectorV4::specificity))
    }

    pub fn contains_nesting(&self) -> bool {
        self.selectors.iter().any(ComplexSelectorV4::contains_nesting)
    }
}

impl fmt::Display for SelectorListV4 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, sel) in self.selectors.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{sel}")?;
        }
        Ok(())
    }
}

// ============================================================================
// 5. Selectors Level 4 Parser
// ============================================================================

/// Parsing context flags enforcing W3C Selectors Level 4 grammar restrictions.
#[derive(Debug, Clone, Copy, Default)]
struct ParseFlags {
    /// Inside `:has(...)` — nested `:has()` is forbidden per Selectors Level 4 §4.4.
    in_has: bool,
    /// Inside `:is()`, `:where()`, `:not()`, `:has()`, `:nth-child(... of S)` —
    /// pseudo-elements are forbidden.
    disallow_pseudo_elements: bool,
    /// Allow `&` nesting selector.
    allow_nesting: bool,
}

/// Recursive-descent parser for Selectors Level 4.
struct SelectorParser<'a> {
    src: &'a str,
    pos: usize,
    flags: ParseFlags,
}

impl<'a> SelectorParser<'a> {
    fn new(src: &'a str, flags: ParseFlags) -> Self {
        Self { src, pos: 0, flags }
    }

    #[inline]
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    #[inline]
    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    #[inline]
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    #[inline]
    fn peek_second(&self) -> Option<char> {
        let mut chars = self.rest().chars();
        chars.next()?;
        chars.next()
    }

    fn skip_ws_and_comments(&mut self) -> bool {
        let start = self.pos;
        loop {
            while let Some(c) = self.peek() {
                if c.is_ascii_whitespace() {
                    self.pos += c.len_utf8();
                } else {
                    break;
                }
            }
            if self.rest().starts_with("/*") {
                if let Some(end) = self.rest()[2..].find("*/") {
                    self.pos += 2 + end + 2;
                    continue;
                } else {
                    self.pos = self.src.len();
                    break;
                }
            }
            break;
        }
        self.pos > start
    }

    /// Splits a top-level comma-separated list respecting nested `(...)`, `[...]`, strings,
    /// and comments.
    fn split_top_level_commas(input: &str) -> Vec<&str> {
        let mut parts = Vec::new();
        let bytes = input.as_bytes();
        let mut depth_paren = 0usize;
        let mut depth_bracket = 0usize;
        let mut quote: Option<u8> = None;
        let mut start = 0usize;
        let mut i = 0usize;

        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'\\' if i + 1 < bytes.len() => {
                    i += 2;
                    continue;
                }
                b'(' => depth_paren += 1,
                b')' => depth_paren = depth_paren.saturating_sub(1),
                b'[' => depth_bracket += 1,
                b']' => depth_bracket = depth_bracket.saturating_sub(1),
                b',' if depth_paren == 0 && depth_bracket == 0 => {
                    parts.push(&input[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
            i += 1;
        }
        parts.push(&input[start..]);
        parts
    }

    fn parse_strict_list(src: &'a str, flags: ParseFlags) -> Result<SelectorListV4, SelectorParseError> {
        let trimmed = strip_comments_trim(src);
        if trimmed.is_empty() {
            return Err(SelectorParseError::new(
                SelectorErrorKind::EmptySelector,
                0,
                "selector list is empty",
            ));
        }

        let parts = Self::split_top_level_commas(src);
        let mut selectors = Vec::with_capacity(parts.len());
        for part in parts {
            let mut p = SelectorParser::new(part, flags);
            let sel = p.parse_complex_selector()?;
            p.skip_ws_and_comments();
            if !p.is_eof() {
                return Err(SelectorParseError::new(
                    SelectorErrorKind::UnexpectedToken,
                    p.pos,
                    format!("unexpected trailing tokens: `{}`", p.rest()),
                ));
            }
            selectors.push(sel);
        }
        Ok(SelectorListV4 { selectors })
    }

    /// Parses a forgiving selector list (`:is(...)`, `:where(...)`):
    /// invalid comma-separated items are silently dropped instead of failing the list.
    fn parse_forgiving_list(src: &'a str, flags: ParseFlags) -> SelectorListV4 {
        let parts = Self::split_top_level_commas(src);
        let mut selectors = Vec::new();
        for part in parts {
            let mut p = SelectorParser::new(part, flags);
            if let Ok(sel) = p.parse_complex_selector() {
                p.skip_ws_and_comments();
                if p.is_eof() {
                    selectors.push(sel);
                }
            }
        }
        SelectorListV4 { selectors }
    }

    /// Parses a forgiving relative selector list for `:has(...)`.
    fn parse_forgiving_relative_list(
        src: &'a str,
        flags: ParseFlags,
    ) -> Result<Vec<RelativeSelectorV4>, SelectorParseError> {
        let parts = Self::split_top_level_commas(src);
        let mut rels = Vec::new();
        for part in parts {
            let mut p = SelectorParser::new(part, flags);
            match p.parse_relative_selector() {
                Ok(rel) => {
                    p.skip_ws_and_comments();
                    if p.is_eof() {
                        rels.push(rel);
                    }
                }
                Err(e) if e.kind == SelectorErrorKind::NestedHasDisallowed => {
                    // Per Selectors Level 4 §4.4, `:has()` inside `:has()` is invalid;
                    // in forgiving mode this individual argument is dropped.
                }
                Err(_) => {}
            }
        }
        Ok(rels)
    }

    /// Parses a strict relative selector list (used by `@supports selector(:has(...))`).
    fn parse_strict_relative_list(
        src: &'a str,
        flags: ParseFlags,
    ) -> Result<Vec<RelativeSelectorV4>, SelectorParseError> {
        let parts = Self::split_top_level_commas(src);
        let mut rels = Vec::with_capacity(parts.len());
        for part in parts {
            let mut p = SelectorParser::new(part, flags);
            let rel = p.parse_relative_selector()?;
            p.skip_ws_and_comments();
            if !p.is_eof() {
                return Err(SelectorParseError::new(
                    SelectorErrorKind::UnexpectedToken,
                    p.pos,
                    format!("unexpected trailing tokens in relative selector: `{}`", p.rest()),
                ));
            }
            rels.push(rel);
        }
        if rels.is_empty() {
            return Err(SelectorParseError::new(
                SelectorErrorKind::InvalidRelativeSelector,
                0,
                "empty relative selector list",
            ));
        }
        Ok(rels)
    }

    fn parse_relative_selector(&mut self) -> Result<RelativeSelectorV4, SelectorParseError> {
        self.skip_ws_and_comments();
        let combinator = if self.rest().starts_with("||") {
            self.pos += 2;
            CombinatorV4::Column
        } else if let Some(c) = self.peek() {
            match c {
                '>' => {
                    self.pos += 1;
                    CombinatorV4::Child
                }
                '+' => {
                    self.pos += 1;
                    CombinatorV4::NextSibling
                }
                '~' => {
                    self.pos += 1;
                    CombinatorV4::SubsequentSibling
                }
                _ => CombinatorV4::Descendant,
            }
        } else {
            return Err(SelectorParseError::new(
                SelectorErrorKind::InvalidRelativeSelector,
                self.pos,
                "empty relative selector",
            ));
        };

        let selector = self.parse_complex_selector()?;
        Ok(RelativeSelectorV4 { combinator, selector })
    }

    fn parse_complex_selector(&mut self) -> Result<ComplexSelectorV4, SelectorParseError> {
        self.skip_ws_and_comments();
        if self.is_eof() {
            return Err(SelectorParseError::new(
                SelectorErrorKind::EmptySelector,
                self.pos,
                "expected selector",
            ));
        }

        let first = self.parse_compound_selector()?;
        let mut compounds = vec![first];
        let mut combinators = Vec::new();

        loop {
            let had_ws = self.skip_ws_and_comments();
            if self.is_eof() {
                break;
            }

            let explicit_comb = if self.rest().starts_with("||") {
                self.pos += 2;
                Some(CombinatorV4::Column)
            } else {
                match self.peek() {
                    Some('>') => {
                        self.pos += 1;
                        Some(CombinatorV4::Child)
                    }
                    Some('+') => {
                        self.pos += 1;
                        Some(CombinatorV4::NextSibling)
                    }
                    Some('~') => {
                        self.pos += 1;
                        Some(CombinatorV4::SubsequentSibling)
                    }
                    _ => None,
                }
            };

            if let Some(comb) = explicit_comb {
                self.skip_ws_and_comments();
                let next_compound = self.parse_compound_selector()?;
                combinators.push(comb);
                compounds.push(next_compound);
            } else if had_ws {
                // Implicit descendant combinator
                let next_compound = self.parse_compound_selector()?;
                combinators.push(CombinatorV4::Descendant);
                compounds.push(next_compound);
            } else {
                break;
            }
        }

        Ok(ComplexSelectorV4 {
            compounds,
            combinators,
        })
    }

    fn parse_compound_selector(&mut self) -> Result<CompoundSelectorV4, SelectorParseError> {
        let mut simple_selectors = Vec::new();
        let mut seen_type_or_universal = false;

        loop {
            let Some(c) = self.peek() else {
                break;
            };
            if c.is_ascii_whitespace() || matches!(c, '>' | '+' | '~' | ',' | ')' | '{' | '}') {
                break;
            }
            if self.rest().starts_with("/*") || self.rest().starts_with("||") {
                break;
            }

            match c {
                '&' => {
                    if !self.flags.allow_nesting {
                        return Err(SelectorParseError::new(
                            SelectorErrorKind::UnexpectedToken,
                            self.pos,
                            "unexpected '&' nesting selector",
                        ));
                    }
                    self.pos += 1;
                    simple_selectors.push(SimpleSelectorV4::Nesting);
                }
                '#' => {
                    self.pos += 1;
                    let id = self.parse_ident()?;
                    simple_selectors.push(SimpleSelectorV4::Id(id));
                }
                '.' => {
                    self.pos += 1;
                    let cls = self.parse_ident()?;
                    simple_selectors.push(SimpleSelectorV4::Class(cls));
                }
                '[' => {
                    let attr = self.parse_attribute_selector()?;
                    simple_selectors.push(attr);
                }
                ':' => {
                    let pseudo = self.parse_pseudo()?;
                    simple_selectors.push(pseudo);
                }
                '*' | '|' => {
                    if seen_type_or_universal || !simple_selectors.is_empty() {
                        // Type/universal selector must appear at the start of a compound selector
                        // (unless preceded by `&` in CSS Nesting? Actually in CSS Nesting `&div` is invalid, `div&` is valid).
                        return Err(SelectorParseError::new(
                            SelectorErrorKind::UnexpectedToken,
                            self.pos,
                            "type or universal selector must appear at the start of a compound selector",
                        ));
                    }
                    let sel = self.parse_type_or_universal()?;
                    seen_type_or_universal = true;
                    simple_selectors.push(sel);
                }
                _ if is_ident_start(c) || c == '\\' => {
                    if seen_type_or_universal || !simple_selectors.is_empty() {
                        return Err(SelectorParseError::new(
                            SelectorErrorKind::UnexpectedToken,
                            self.pos,
                            "type selector must appear at the start of a compound selector",
                        ));
                    }
                    let sel = self.parse_type_or_universal()?;
                    seen_type_or_universal = true;
                    simple_selectors.push(sel);
                }
                _ => {
                    return Err(SelectorParseError::new(
                        SelectorErrorKind::UnexpectedToken,
                        self.pos,
                        format!("unexpected character `{c}` in compound selector"),
                    ));
                }
            }
        }

        if simple_selectors.is_empty() {
            return Err(SelectorParseError::new(
                SelectorErrorKind::EmptySelector,
                self.pos,
                "expected compound selector",
            ));
        }

        Ok(CompoundSelectorV4 { simple_selectors })
    }

    fn parse_type_or_universal(&mut self) -> Result<SimpleSelectorV4, SelectorParseError> {
        if self.peek() == Some('|') && !self.rest().starts_with("||") {
            self.pos += 1;
            return self.parse_after_namespace(Some(NamespacePrefix::Empty));
        }
        if self.peek() == Some('*') {
            self.pos += 1;
            if self.peek() == Some('|') && !self.rest().starts_with("||") {
                self.pos += 1;
                return self.parse_after_namespace(Some(NamespacePrefix::Any));
            }
            return Ok(SimpleSelectorV4::Universal(None));
        }

        let ident = self.parse_ident()?;
        if self.peek() == Some('|') && !self.rest().starts_with("||") {
            self.pos += 1;
            return self.parse_after_namespace(Some(NamespacePrefix::Named(ident)));
        }

        Ok(SimpleSelectorV4::Type {
            namespace: None,
            name: ident.to_ascii_lowercase(),
        })
    }

    fn parse_after_namespace(
        &mut self,
        ns: Option<NamespacePrefix>,
    ) -> Result<SimpleSelectorV4, SelectorParseError> {
        if self.peek() == Some('*') {
            self.pos += 1;
            Ok(SimpleSelectorV4::Universal(ns))
        } else {
            let name = self.parse_ident()?;
            Ok(SimpleSelectorV4::Type {
                namespace: ns,
                name: name.to_ascii_lowercase(),
            })
        }
    }

    fn parse_attribute_selector(&mut self) -> Result<SimpleSelectorV4, SelectorParseError> {
        let start = self.pos;
        debug_assert_eq!(self.peek(), Some('['));
        self.pos += 1; // consume '['
        self.skip_ws_and_comments();

        // Optional namespace prefix on attribute name
        let (namespace, name) = if self.peek() == Some('*') && self.peek_second() == Some('|') {
            self.pos += 2;
            (Some(NamespacePrefix::Any), self.parse_ident()?)
        } else if self.peek() == Some('|') && self.peek_second() != Some('=') {
            self.pos += 1;
            (Some(NamespacePrefix::Empty), self.parse_ident()?)
        } else {
            let first = self.parse_ident()?;
            if self.peek() == Some('|') && self.peek_second() != Some('=') {
                self.pos += 1;
                (Some(NamespacePrefix::Named(first)), self.parse_ident()?)
            } else {
                (None, first)
            }
        };

        self.skip_ws_and_comments();

        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(SimpleSelectorV4::Attribute {
                namespace,
                name: name.to_ascii_lowercase(),
                matcher: AttrMatcher::Exists,
                value: None,
                case_sensitivity: CaseSensitivity::Default,
            });
        }

        let matcher = if self.rest().starts_with("~=") {
            self.pos += 2;
            AttrMatcher::Includes
        } else if self.rest().starts_with("|=") {
            self.pos += 2;
            AttrMatcher::DashMatch
        } else if self.rest().starts_with("^=") {
            self.pos += 2;
            AttrMatcher::Prefix
        } else if self.rest().starts_with("$=") {
            self.pos += 2;
            AttrMatcher::Suffix
        } else if self.rest().starts_with("*=") {
            self.pos += 2;
            AttrMatcher::Contains
        } else if self.peek() == Some('=') {
            self.pos += 1;
            AttrMatcher::Exact
        } else {
            return Err(SelectorParseError::new(
                SelectorErrorKind::InvalidAttributeSelector,
                self.pos,
                "expected attribute operator or ']'",
            ));
        };

        self.skip_ws_and_comments();

        let value = match self.peek() {
            Some('"') | Some('\'') => self.parse_string()?,
            Some(_) => self.parse_ident()?,
            None => {
                return Err(SelectorParseError::new(
                    SelectorErrorKind::UnclosedBracket,
                    start,
                    "unclosed attribute selector",
                ));
            }
        };

        self.skip_ws_and_comments();

        let case_sensitivity = match self.peek() {
            Some('i') | Some('I') => {
                self.pos += 1;
                self.skip_ws_and_comments();
                CaseSensitivity::AsciiCaseInsensitive
            }
            Some('s') | Some('S') => {
                self.pos += 1;
                self.skip_ws_and_comments();
                CaseSensitivity::CaseSensitive
            }
            _ => CaseSensitivity::Default,
        };

        if self.peek() != Some(']') {
            return Err(SelectorParseError::new(
                SelectorErrorKind::UnclosedBracket,
                self.pos,
                "expected ']' to close attribute selector",
            ));
        }
        self.pos += 1;

        Ok(SimpleSelectorV4::Attribute {
            namespace,
            name: name.to_ascii_lowercase(),
            matcher,
            value: Some(value),
            case_sensitivity,
        })
    }

    fn parse_pseudo(&mut self) -> Result<SimpleSelectorV4, SelectorParseError> {
        let start = self.pos;
        debug_assert_eq!(self.peek(), Some(':'));
        self.pos += 1;

        let is_double_colon = if self.peek() == Some(':') {
            self.pos += 1;
            true
        } else {
            false
        };

        let name = self.parse_ident()?.to_ascii_lowercase();

        // Legacy single-colon pseudo-elements (`:before`, `:after`, `:first-line`, `:first-letter`)
        let is_legacy_pe = !is_double_colon
            && matches!(
                name.as_str(),
                "before" | "after" | "first-line" | "first-letter"
            );

        if is_double_colon || is_legacy_pe {
            if self.flags.disallow_pseudo_elements {
                return Err(SelectorParseError::new(
                    SelectorErrorKind::PseudoElementInFunctionalPseudo,
                    start,
                    format!("pseudo-element `::{name}` is not allowed in this context"),
                ));
            }
            let pe = self.parse_pseudo_element_body(&name, start)?;
            return Ok(SimpleSelectorV4::PseudoElement(pe));
        }

        let pc = self.parse_pseudo_class_body(&name, start)?;
        Ok(SimpleSelectorV4::PseudoClass(pc))
    }

    fn parse_pseudo_element_body(
        &mut self,
        name: &str,
        start: usize,
    ) -> Result<PseudoElementV4, SelectorParseError> {
        if self.peek() == Some('(') {
            let arg = self.consume_balanced_parens()?;
            match name {
                "part" => {
                    let parts: Vec<String> = arg
                        .split_ascii_whitespace()
                        .map(|s| s.to_string())
                        .collect();
                    if parts.is_empty() {
                        return Err(SelectorParseError::new(
                            SelectorErrorKind::InvalidPseudoElement,
                            start,
                            "::part() requires at least one part name",
                        ));
                    }
                    Ok(PseudoElementV4::Part(parts))
                }
                "slotted" => {
                    let mut sub = SelectorParser::new(arg, self.flags);
                    let sel = sub.parse_complex_selector()?;
                    sub.skip_ws_and_comments();
                    if !sub.is_eof() {
                        return Err(SelectorParseError::new(
                            SelectorErrorKind::InvalidPseudoElement,
                            start,
                            "invalid ::slotted() argument",
                        ));
                    }
                    Ok(PseudoElementV4::Slotted(Box::new(sel)))
                }
                _ => Err(SelectorParseError::new(
                    SelectorErrorKind::InvalidPseudoElement,
                    start,
                    format!("unknown functional pseudo-element `::{name}(...)`"),
                )),
            }
        } else {
            match name {
                "before" => Ok(PseudoElementV4::Before),
                "after" => Ok(PseudoElementV4::After),
                "first-line" => Ok(PseudoElementV4::FirstLine),
                "first-letter" => Ok(PseudoElementV4::FirstLetter),
                "selection" => Ok(PseudoElementV4::Selection),
                "marker" => Ok(PseudoElementV4::Marker),
                "placeholder" => Ok(PseudoElementV4::Placeholder),
                "backdrop" => Ok(PseudoElementV4::Backdrop),
                "file-selector-button" => Ok(PseudoElementV4::FileSelectorButton),
                "cue" => Ok(PseudoElementV4::Cue),
                _ => Err(SelectorParseError::new(
                    SelectorErrorKind::InvalidPseudoElement,
                    start,
                    format!("unknown pseudo-element `::{name}`"),
                )),
            }
        }
    }

    fn parse_pseudo_class_body(
        &mut self,
        name: &str,
        start: usize,
    ) -> Result<PseudoClassV4, SelectorParseError> {
        if self.peek() == Some('(') {
            let arg = self.consume_balanced_parens()?;
            let inner_flags = ParseFlags {
                in_has: self.flags.in_has,
                disallow_pseudo_elements: true,
                allow_nesting: self.flags.allow_nesting,
            };

            match name {
                "is" => {
                    let list = SelectorParser::parse_forgiving_list(arg, inner_flags);
                    Ok(PseudoClassV4::Is(list))
                }
                "where" => {
                    let list = SelectorParser::parse_forgiving_list(arg, inner_flags);
                    Ok(PseudoClassV4::Where(list))
                }
                "not" => {
                    let list = SelectorParser::parse_strict_list(arg, inner_flags)?;
                    Ok(PseudoClassV4::Not(list))
                }
                "has" => {
                    if self.flags.in_has {
                        return Err(SelectorParseError::new(
                            SelectorErrorKind::NestedHasDisallowed,
                            start,
                            "nested :has() is disallowed by Selectors Level 4 §4.4",
                        ));
                    }
                    let has_flags = ParseFlags {
                        in_has: true,
                        disallow_pseudo_elements: true,
                        allow_nesting: self.flags.allow_nesting,
                    };
                    let rels = SelectorParser::parse_forgiving_relative_list(arg, has_flags)?;
                    Ok(PseudoClassV4::Has(rels))
                }
                "nth-child" => {
                    let (ab, filter) = parse_nth_of_arg(arg, inner_flags)?;
                    Ok(PseudoClassV4::NthChild(ab, filter.map(Box::new)))
                }
                "nth-last-child" => {
                    let (ab, filter) = parse_nth_of_arg(arg, inner_flags)?;
                    Ok(PseudoClassV4::NthLastChild(ab, filter.map(Box::new)))
                }
                "nth-of-type" => {
                    let ab = AnPlusB::parse(arg)?;
                    Ok(PseudoClassV4::NthOfType(ab))
                }
                "nth-last-of-type" => {
                    let ab = AnPlusB::parse(arg)?;
                    Ok(PseudoClassV4::NthLastOfType(ab))
                }
                "dir" => match arg.trim().to_ascii_lowercase().as_str() {
                    "ltr" => Ok(PseudoClassV4::Dir(TextDirection::Ltr)),
                    "rtl" => Ok(PseudoClassV4::Dir(TextDirection::Rtl)),
                    _ => Err(SelectorParseError::new(
                        SelectorErrorKind::InvalidPseudoClass,
                        start,
                        format!("invalid :dir() argument: `{arg}`"),
                    )),
                },
                "lang" => {
                    let mut langs = Vec::new();
                    for part in Self::split_top_level_commas(arg) {
                        let t = part.trim().trim_matches('"').trim_matches('\'').trim();
                        if t.is_empty() {
                            return Err(SelectorParseError::new(
                                SelectorErrorKind::InvalidPseudoClass,
                                start,
                                "empty language range in :lang()",
                            ));
                        }
                        langs.push(t.to_string());
                    }
                    Ok(PseudoClassV4::Lang(langs))
                }
                "host" => {
                    let mut sub = SelectorParser::new(arg, inner_flags);
                    let comp = sub.parse_compound_selector()?;
                    sub.skip_ws_and_comments();
                    if !sub.is_eof() {
                        return Err(SelectorParseError::new(
                            SelectorErrorKind::InvalidPseudoClass,
                            start,
                            ":host() accepts only a compound selector",
                        ));
                    }
                    Ok(PseudoClassV4::Host(Some(Box::new(comp))))
                }
                "host-context" => {
                    let mut sub = SelectorParser::new(arg, inner_flags);
                    let comp = sub.parse_compound_selector()?;
                    sub.skip_ws_and_comments();
                    if !sub.is_eof() {
                        return Err(SelectorParseError::new(
                            SelectorErrorKind::InvalidPseudoClass,
                            start,
                            ":host-context() accepts only a compound selector",
                        ));
                    }
                    Ok(PseudoClassV4::HostContext(Box::new(comp)))
                }
                _ => Err(SelectorParseError::new(
                    SelectorErrorKind::InvalidPseudoClass,
                    start,
                    format!("unknown functional pseudo-class `:{name}(...)`"),
                )),
            }
        } else {
            match name {
                "root" => Ok(PseudoClassV4::Root),
                "empty" => Ok(PseudoClassV4::Empty),
                "first-child" => Ok(PseudoClassV4::FirstChild),
                "last-child" => Ok(PseudoClassV4::LastChild),
                "only-child" => Ok(PseudoClassV4::OnlyChild),
                "first-of-type" => Ok(PseudoClassV4::FirstOfType),
                "last-of-type" => Ok(PseudoClassV4::LastOfType),
                "only-of-type" => Ok(PseudoClassV4::OnlyOfType),
                "any-link" => Ok(PseudoClassV4::AnyLink),
                "link" => Ok(PseudoClassV4::Link),
                "visited" => Ok(PseudoClassV4::Visited),
                "local-link" => Ok(PseudoClassV4::LocalLink),
                "target" => Ok(PseudoClassV4::Target),
                "target-within" => Ok(PseudoClassV4::TargetWithin),
                "scope" => Ok(PseudoClassV4::Scope),
                "hover" => Ok(PseudoClassV4::Hover),
                "active" => Ok(PseudoClassV4::Active),
                "focus" => Ok(PseudoClassV4::Focus),
                "focus-visible" => Ok(PseudoClassV4::FocusVisible),
                "focus-within" => Ok(PseudoClassV4::FocusWithin),
                "enabled" => Ok(PseudoClassV4::Enabled),
                "disabled" => Ok(PseudoClassV4::Disabled),
                "read-only" => Ok(PseudoClassV4::ReadOnly),
                "read-write" => Ok(PseudoClassV4::ReadWrite),
                "placeholder-shown" => Ok(PseudoClassV4::PlaceholderShown),
                "default" => Ok(PseudoClassV4::Default),
                "checked" => Ok(PseudoClassV4::Checked),
                "indeterminate" => Ok(PseudoClassV4::Indeterminate),
                "blank" => Ok(PseudoClassV4::Blank),
                "valid" => Ok(PseudoClassV4::Valid),
                "invalid" => Ok(PseudoClassV4::Invalid),
                "in-range" => Ok(PseudoClassV4::InRange),
                "out-of-range" => Ok(PseudoClassV4::OutOfRange),
                "required" => Ok(PseudoClassV4::Required),
                "optional" => Ok(PseudoClassV4::Optional),
                "user-valid" => Ok(PseudoClassV4::UserValid),
                "user-invalid" => Ok(PseudoClassV4::UserInvalid),
                "autofill" => Ok(PseudoClassV4::Autofill),
                "modal" => Ok(PseudoClassV4::Modal),
                "fullscreen" => Ok(PseudoClassV4::Fullscreen),
                "defined" => Ok(PseudoClassV4::Defined),
                "host" => Ok(PseudoClassV4::Host(None)),
                _ => Err(SelectorParseError::new(
                    SelectorErrorKind::InvalidPseudoClass,
                    start,
                    format!("unknown pseudo-class `:{name}`"),
                )),
            }
        }
    }

    fn consume_balanced_parens(&mut self) -> Result<&'a str, SelectorParseError> {
        let start = self.pos;
        debug_assert_eq!(self.peek(), Some('('));
        self.pos += 1;
        let content_start = self.pos;
        let bytes = self.src.as_bytes();
        let mut depth = 1usize;
        let mut quote: Option<u8> = None;

        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            if let Some(q) = quote {
                if b == b'\\' && self.pos + 1 < bytes.len() {
                    self.pos += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                self.pos += 1;
                continue;
            }
            if b == b'/' && self.pos + 1 < bytes.len() && bytes[self.pos + 1] == b'*' {
                self.pos += 2;
                while self.pos + 1 < bytes.len()
                    && !(bytes[self.pos] == b'*' && bytes[self.pos + 1] == b'/')
                {
                    self.pos += 1;
                }
                self.pos = (self.pos + 2).min(bytes.len());
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'\\' if self.pos + 1 < bytes.len() => {
                    self.pos += 2;
                    continue;
                }
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        let inner = &self.src[content_start..self.pos];
                        self.pos += 1;
                        return Ok(inner);
                    }
                }
                _ => {}
            }
            self.pos += 1;
        }

        Err(SelectorParseError::new(
            SelectorErrorKind::UnclosedParen,
            start,
            "unclosed '(' in functional selector",
        ))
    }

    fn parse_ident(&mut self) -> Result<String, SelectorParseError> {
        let start = self.pos;
        let mut out = String::new();

        while let Some(c) = self.peek() {
            if c == '\\' {
                self.pos += 1;
                if let Some(escaped) = self.parse_css_escape() {
                    out.push(escaped);
                } else {
                    return Err(SelectorParseError::new(
                        SelectorErrorKind::UnexpectedEof,
                        self.pos,
                        "unterminated CSS escape",
                    ));
                }
            } else if is_ident_char(c) {
                out.push(c);
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }

        if out.is_empty() {
            return Err(SelectorParseError::new(
                SelectorErrorKind::UnexpectedToken,
                start,
                "expected CSS identifier",
            ));
        }

        Ok(out)
    }

    fn parse_string(&mut self) -> Result<String, SelectorParseError> {
        let quote = self.peek().ok_or_else(|| {
            SelectorParseError::new(SelectorErrorKind::UnexpectedEof, self.pos, "expected string")
        })?;
        self.pos += 1;
        let mut out = String::new();
        while let Some(c) = self.peek() {
            self.pos += c.len_utf8();
            if c == quote {
                return Ok(out);
            }
            if c == '\\' {
                if let Some(esc) = self.parse_css_escape() {
                    out.push(esc);
                }
            } else {
                out.push(c);
            }
        }
        Err(SelectorParseError::new(
            SelectorErrorKind::UnexpectedEof,
            self.pos,
            "unterminated string literal",
        ))
    }

    fn parse_css_escape(&mut self) -> Option<char> {
        let first = self.peek()?;
        if first.is_ascii_hexdigit() {
            let mut hex = String::new();
            for _ in 0..6 {
                if let Some(h) = self.peek() {
                    if h.is_ascii_hexdigit() {
                        hex.push(h);
                        self.pos += 1;
                        continue;
                    }
                }
                break;
            }
            // Optional single trailing whitespace after hex escape
            if let Some(ws) = self.peek() {
                if ws.is_ascii_whitespace() {
                    self.pos += ws.len_utf8();
                }
            }
            let code = u32::from_str_radix(&hex, 16).unwrap_or(0xFFFD);
            return Some(char::from_u32(code).unwrap_or('\u{FFFD}'));
        }
        self.pos += first.len_utf8();
        Some(first)
    }
}

/// Parses `An+B [of S]` for `:nth-child()` and `:nth-last-child()`.
fn parse_nth_of_arg(
    arg: &str,
    flags: ParseFlags,
) -> Result<(AnPlusB, Option<SelectorListV4>), SelectorParseError> {
    if let Some((ab_part, sel_part)) = split_nth_of_clause(arg) {
        let ab = AnPlusB::parse(ab_part)?;
        let list = SelectorParser::parse_strict_list(sel_part, flags)?;
        Ok((ab, Some(list)))
    } else {
        let ab = AnPlusB::parse(arg)?;
        Ok((ab, None))
    }
}

/// Splits `<an+b> of <selector-list>` at the top-level `of` keyword (case-insensitive,
/// preceded and followed by whitespace).
fn split_nth_of_clause(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i + 3 < bytes.len() {
        if bytes[i].is_ascii_whitespace()
            && bytes[i + 1].eq_ignore_ascii_case(&b'o')
            && bytes[i + 2].eq_ignore_ascii_case(&b'f')
            && bytes[i + 3].is_ascii_whitespace()
        {
            return Some((&input[..i], &input[i + 4..]));
        }
        i += 1;
    }
    None
}

fn strip_comments_trim(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out.trim().to_string()
}

#[inline]
fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '-' || !c.is_ascii()
}

#[inline]
fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-' || !c.is_ascii()
}

/// Parses a strict Selectors Level 4 selector list (allows `&` when `allow_nesting` is true).
pub fn parse_selector_list_v4(input: &str) -> Result<SelectorListV4, SelectorParseError> {
    SelectorParser::parse_strict_list(
        input,
        ParseFlags {
            in_has: false,
            disallow_pseudo_elements: false,
            allow_nesting: true,
        },
    )
}

/// Parses a strict Selectors Level 4 selector list without allowing CSS Nesting `&`.
pub fn parse_selector_list_strict(input: &str) -> Result<SelectorListV4, SelectorParseError> {
    SelectorParser::parse_strict_list(
        input,
        ParseFlags {
            in_has: false,
            disallow_pseudo_elements: false,
            allow_nesting: false,
        },
    )
}

/// Parses a single Selectors Level 4 complex selector.
pub fn parse_complex_selector_v4(input: &str) -> Result<ComplexSelectorV4, SelectorParseError> {
    let mut p = SelectorParser::new(
        input,
        ParseFlags {
            in_has: false,
            disallow_pseudo_elements: false,
            allow_nesting: true,
        },
    );
    let sel = p.parse_complex_selector()?;
    p.skip_ws_and_comments();
    if !p.is_eof() {
        return Err(SelectorParseError::new(
            SelectorErrorKind::UnexpectedToken,
            p.pos,
            format!("unexpected trailing tokens: `{}`", p.rest()),
        ));
    }
    Ok(sel)
}

/// Parses a forgiving selector list (`:is()` / `:where()` semantics).
pub fn parse_forgiving_selector_list(input: &str) -> SelectorListV4 {
    SelectorParser::parse_forgiving_list(
        input,
        ParseFlags {
            in_has: false,
            disallow_pseudo_elements: false,
            allow_nesting: true,
        },
    )
}

// ============================================================================
// 6. Element Tree Trait & Reference DOM Arena for Evaluation
// ============================================================================

/// Interactive and UI state flags for an element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ElementState {
    pub bits: u32,
}

impl ElementState {
    pub const NONE: Self = Self { bits: 0 };
    pub const HOVER: u32 = 1 << 0;
    pub const ACTIVE: u32 = 1 << 1;
    pub const FOCUS: u32 = 1 << 2;
    pub const FOCUS_VISIBLE: u32 = 1 << 3;
    pub const FOCUS_WITHIN: u32 = 1 << 4;
    pub const LINK: u32 = 1 << 5;
    pub const VISITED: u32 = 1 << 6;
    pub const TARGET: u32 = 1 << 7;
    pub const DISABLED: u32 = 1 << 8;
    pub const READ_ONLY: u32 = 1 << 9;
    pub const CHECKED: u32 = 1 << 10;
    pub const INDETERMINATE: u32 = 1 << 11;
    pub const PLACEHOLDER_SHOWN: u32 = 1 << 12;
    pub const DEFAULT: u32 = 1 << 13;
    pub const VALID: u32 = 1 << 14;
    pub const INVALID: u32 = 1 << 15;
    pub const IN_RANGE: u32 = 1 << 16;
    pub const OUT_OF_RANGE: u32 = 1 << 17;
    pub const REQUIRED: u32 = 1 << 18;
    pub const USER_VALID: u32 = 1 << 19;
    pub const USER_INVALID: u32 = 1 << 20;
    pub const AUTOFILL: u32 = 1 << 21;
    pub const MODAL: u32 = 1 << 22;
    pub const FULLSCREEN: u32 = 1 << 23;
    pub const DEFINED: u32 = 1 << 24;
    pub const LOCAL_LINK: u32 = 1 << 25;

    #[inline]
    pub const fn with(mut self, flag: u32) -> Self {
        self.bits |= flag;
        self
    }

    #[inline]
    pub const fn contains(self, flag: u32) -> bool {
        (self.bits & flag) != 0
    }
}

/// Abstract read-only view over a DOM-like element tree so Selectors Level 4 evaluation
/// works seamlessly both inside `nirvana_css` (via `SelectorDom`) and inside `nirvana_style`
/// (directly over `nirvana_dom::DomTree`).
pub trait ElementView {
    type Id: Copy + Eq;

    fn tag_name(&self, id: Self::Id) -> Option<&str>;
    fn namespace(&self, id: Self::Id) -> Option<&str> {
        let _ = id;
        None
    }
    fn id_attr(&self, id: Self::Id) -> Option<&str>;
    fn has_class(&self, id: Self::Id, class_name: &str) -> bool;
    fn attr(&self, id: Self::Id, name: &str) -> Option<&str>;
    fn parent_element(&self, id: Self::Id) -> Option<Self::Id>;
    fn prev_element_sibling(&self, id: Self::Id) -> Option<Self::Id>;
    fn next_element_sibling(&self, id: Self::Id) -> Option<Self::Id>;
    fn element_children(&self, id: Self::Id) -> Vec<Self::Id>;
    fn is_empty_node(&self, id: Self::Id) -> bool;
    fn state(&self, id: Self::Id) -> ElementState {
        let _ = id;
        ElementState::NONE
    }
    fn direction(&self, id: Self::Id) -> TextDirection {
        let _ = id;
        TextDirection::Ltr
    }
    fn language(&self, id: Self::Id) -> Option<&str> {
        let mut cur = Some(id);
        while let Some(el) = cur {
            if let Some(lang) = self.attr(el, "lang") {
                if !lang.is_empty() {
                    return Some(lang);
                }
            }
            cur = self.parent_element(el);
        }
        None
    }
}

/// Lightweight in-memory DOM arena for Selectors Level 4 evaluation and testing.
#[derive(Debug, Clone, Default)]
pub struct SelectorDom {
    nodes: Vec<SelectorDomNode>,
}

#[derive(Debug, Clone)]
pub struct SelectorDomNode {
    pub tag: String,
    pub namespace: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: HashMap<String, String>,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub has_text_content: bool,
    pub state: ElementState,
    pub dir: Option<TextDirection>,
}

impl SelectorDom {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_element(&mut self, parent: Option<usize>, tag: impl Into<String>) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(SelectorDomNode {
            tag: tag.into().to_ascii_lowercase(),
            namespace: None,
            id: None,
            classes: Vec::new(),
            attrs: HashMap::new(),
            parent,
            children: Vec::new(),
            has_text_content: false,
            state: ElementState::NONE.with(ElementState::DEFINED),
            dir: None,
        });
        if let Some(p) = parent {
            self.nodes[p].children.push(idx);
        }
        idx
    }

    pub fn set_id(&mut self, id: usize, value: impl Into<String>) -> &mut Self {
        let v = value.into();
        self.nodes[id].attrs.insert("id".to_string(), v.clone());
        self.nodes[id].id = Some(v);
        self
    }

    pub fn add_class(&mut self, id: usize, class_name: impl Into<String>) -> &mut Self {
        let c = class_name.into();
        if !self.nodes[id].classes.iter().any(|x| x == &c) {
            self.nodes[id].classes.push(c);
        }
        let joined = self.nodes[id].classes.join(" ");
        self.nodes[id].attrs.insert("class".to_string(), joined);
        self
    }

    pub fn set_attr(
        &mut self,
        id: usize,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> &mut Self {
        let k = name.into().to_ascii_lowercase();
        let v = value.into();
        if k == "id" {
            self.nodes[id].id = Some(v.clone());
        } else if k == "class" {
            self.nodes[id].classes = v.split_ascii_whitespace().map(|s| s.to_string()).collect();
        } else if k == "dir" {
            self.nodes[id].dir = match v.to_ascii_lowercase().as_str() {
                "rtl" => Some(TextDirection::Rtl),
                "ltr" => Some(TextDirection::Ltr),
                _ => None,
            };
        }
        self.nodes[id].attrs.insert(k, v);
        self
    }

    pub fn set_state(&mut self, id: usize, state: ElementState) -> &mut Self {
        self.nodes[id].state = state;
        self
    }

    pub fn set_text_content(&mut self, id: usize, has_text: bool) -> &mut Self {
        self.nodes[id].has_text_content = has_text;
        self
    }

    pub fn set_namespace(&mut self, id: usize, ns: impl Into<String>) -> &mut Self {
        self.nodes[id].namespace = Some(ns.into());
        self
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

impl ElementView for SelectorDom {
    type Id = usize;

    fn tag_name(&self, id: usize) -> Option<&str> {
        self.nodes.get(id).map(|n| n.tag.as_str())
    }

    fn namespace(&self, id: usize) -> Option<&str> {
        self.nodes.get(id).and_then(|n| n.namespace.as_deref())
    }

    fn id_attr(&self, id: usize) -> Option<&str> {
        self.nodes.get(id).and_then(|n| n.id.as_deref())
    }

    fn has_class(&self, id: usize, class_name: &str) -> bool {
        self.nodes
            .get(id)
            .is_some_and(|n| n.classes.iter().any(|c| c == class_name))
    }

    fn attr(&self, id: usize, name: &str) -> Option<&str> {
        self.nodes
            .get(id)
            .and_then(|n| n.attrs.get(&name.to_ascii_lowercase()))
            .map(String::as_str)
    }

    fn parent_element(&self, id: usize) -> Option<usize> {
        self.nodes.get(id).and_then(|n| n.parent)
    }

    fn prev_element_sibling(&self, id: usize) -> Option<usize> {
        let parent = self.parent_element(id)?;
        let siblings = &self.nodes[parent].children;
        let pos = siblings.iter().position(|&c| c == id)?;
        if pos > 0 {
            Some(siblings[pos - 1])
        } else {
            None
        }
    }

    fn next_element_sibling(&self, id: usize) -> Option<usize> {
        let parent = self.parent_element(id)?;
        let siblings = &self.nodes[parent].children;
        let pos = siblings.iter().position(|&c| c == id)?;
        siblings.get(pos + 1).copied()
    }

    fn element_children(&self, id: usize) -> Vec<usize> {
        self.nodes
            .get(id)
            .map(|n| n.children.clone())
            .unwrap_or_default()
    }

    fn is_empty_node(&self, id: usize) -> bool {
        self.nodes
            .get(id)
            .is_some_and(|n| n.children.is_empty() && !n.has_text_content)
    }

    fn state(&self, id: usize) -> ElementState {
        self.nodes.get(id).map(|n| n.state).unwrap_or(ElementState::NONE)
    }

    fn direction(&self, id: usize) -> TextDirection {
        let mut cur = Some(id);
        while let Some(el) = cur {
            if let Some(d) = self.nodes.get(el).and_then(|n| n.dir) {
                return d;
            }
            cur = self.parent_element(el);
        }
        TextDirection::Ltr
    }
}

// ============================================================================
// 7. Selectors Level 4 Evaluator
// ============================================================================

/// Evaluation context carrying optional `:scope` root and pseudo-element handling.
#[derive(Debug, Clone, Copy)]
pub struct EvalContext<Id: Copy + Eq> {
    pub scope_root: Option<Id>,
    pub ignore_pseudo_elements: bool,
}

impl<Id: Copy + Eq> Default for EvalContext<Id> {
    fn default() -> Self {
        Self {
            scope_root: None,
            ignore_pseudo_elements: false,
        }
    }
}

/// Evaluates whether `element` matches any selector in `list`.
pub fn matches_selector_list_v4<V: ElementView>(
    view: &V,
    element: V::Id,
    list: &SelectorListV4,
    ctx: EvalContext<V::Id>,
) -> bool {
    list.selectors
        .iter()
        .any(|sel| matches_complex_selector_v4(view, element, sel, ctx))
}

/// Returns the highest specificity among all selectors in `list` that match `element`.
pub fn matching_specificity_v4<V: ElementView>(
    view: &V,
    element: V::Id,
    list: &SelectorListV4,
    ctx: EvalContext<V::Id>,
) -> Option<Specificity> {
    list.selectors
        .iter()
        .filter(|sel| matches_complex_selector_v4(view, element, sel, ctx))
        .map(ComplexSelectorV4::specificity)
        .max()
}

/// Evaluates whether `element` matches a complex selector (right-to-left).
pub fn matches_complex_selector_v4<V: ElementView>(
    view: &V,
    element: V::Id,
    selector: &ComplexSelectorV4,
    ctx: EvalContext<V::Id>,
) -> bool {
    let last_idx = selector.compounds.len().saturating_sub(1);
    match_complex_at(view, element, selector, last_idx, ctx)
}

fn match_complex_at<V: ElementView>(
    view: &V,
    element: V::Id,
    selector: &ComplexSelectorV4,
    compound_idx: usize,
    ctx: EvalContext<V::Id>,
) -> bool {
    if !matches_compound_v4(view, element, &selector.compounds[compound_idx], ctx) {
        return false;
    }
    if compound_idx == 0 {
        return true;
    }

    let combinator = selector.combinators[compound_idx - 1];
    let next_idx = compound_idx - 1;

    match combinator {
        CombinatorV4::Child => {
            if let Some(parent) = view.parent_element(element) {
                match_complex_at(view, parent, selector, next_idx, ctx)
            } else {
                false
            }
        }
        CombinatorV4::Descendant => {
            let mut cur = view.parent_element(element);
            while let Some(anc) = cur {
                if match_complex_at(view, anc, selector, next_idx, ctx) {
                    return true;
                }
                cur = view.parent_element(anc);
            }
            false
        }
        CombinatorV4::NextSibling => {
            if let Some(prev) = view.prev_element_sibling(element) {
                match_complex_at(view, prev, selector, next_idx, ctx)
            } else {
                false
            }
        }
        CombinatorV4::SubsequentSibling => {
            let mut cur = view.prev_element_sibling(element);
            while let Some(sib) = cur {
                if match_complex_at(view, sib, selector, next_idx, ctx) {
                    return true;
                }
                cur = view.prev_element_sibling(sib);
            }
            false
        }
        CombinatorV4::Column => {
            // Column combinator matches if element is in a column represented by the left selector.
            // Without table column-group metadata, check parent/ancestor fallback.
            if let Some(parent) = view.parent_element(element) {
                match_complex_at(view, parent, selector, next_idx, ctx)
            } else {
                false
            }
        }
    }
}

/// Evaluates whether `element` matches every simple selector in `compound`.
pub fn matches_compound_v4<V: ElementView>(
    view: &V,
    element: V::Id,
    compound: &CompoundSelectorV4,
    ctx: EvalContext<V::Id>,
) -> bool {
    compound
        .simple_selectors
        .iter()
        .all(|s| matches_simple_v4(view, element, s, ctx))
}

fn matches_simple_v4<V: ElementView>(
    view: &V,
    element: V::Id,
    simple: &SimpleSelectorV4,
    ctx: EvalContext<V::Id>,
) -> bool {
    match simple {
        SimpleSelectorV4::Universal(ns) => matches_namespace(view.namespace(element), ns.as_ref()),
        SimpleSelectorV4::Type { namespace, name } => {
            if !matches_namespace(view.namespace(element), namespace.as_ref()) {
                return false;
            }
            view.tag_name(element)
                .is_some_and(|t| t.eq_ignore_ascii_case(name))
        }
        SimpleSelectorV4::Id(id) => view.id_attr(element).is_some_and(|actual| actual == id),
        SimpleSelectorV4::Class(cls) => view.has_class(element, cls),
        SimpleSelectorV4::Attribute {
            name,
            matcher,
            value,
            case_sensitivity,
            ..
        } => matches_attribute_v4(view, element, name, *matcher, value.as_deref(), *case_sensitivity),
        SimpleSelectorV4::PseudoClass(pc) => matches_pseudo_class_v4(view, element, pc, ctx),
        SimpleSelectorV4::PseudoElement(_) => ctx.ignore_pseudo_elements,
        SimpleSelectorV4::Nesting => {
            // Standalone `&` outside desugaring matches `:scope` if set.
            ctx.scope_root.is_some_and(|root| root == element)
        }
    }
}

fn matches_namespace(actual: Option<&str>, required: Option<&NamespacePrefix>) -> bool {
    match required {
        None | Some(NamespacePrefix::Any) => true,
        Some(NamespacePrefix::Empty) => actual.is_none(),
        Some(NamespacePrefix::Named(ns)) => actual.is_some_and(|a| a == ns),
    }
}

fn matches_attribute_v4<V: ElementView>(
    view: &V,
    element: V::Id,
    name: &str,
    matcher: AttrMatcher,
    expected: Option<&str>,
    case_sensitivity: CaseSensitivity,
) -> bool {
    let Some(actual) = view.attr(element, name) else {
        return false;
    };
    if matcher == AttrMatcher::Exists {
        return true;
    }
    let Some(exp) = expected else {
        return false;
    };

    let ci = match case_sensitivity {
        CaseSensitivity::AsciiCaseInsensitive => true,
        CaseSensitivity::CaseSensitive => false,
        CaseSensitivity::Default => is_html_case_insensitive_attr(name),
    };

    match matcher {
        AttrMatcher::Exists => true,
        AttrMatcher::Exact => eq_str(actual, exp, ci),
        AttrMatcher::Includes => {
            if exp.is_empty() || exp.chars().any(char::is_whitespace) {
                return false;
            }
            actual.split_ascii_whitespace().any(|w| eq_str(w, exp, ci))
        }
        AttrMatcher::DashMatch => {
            eq_str(actual, exp, ci)
                || (actual.len() > exp.len()
                    && actual.as_bytes().get(exp.len()) == Some(&b'-')
                    && eq_str(&actual[..exp.len()], exp, ci))
        }
        AttrMatcher::Prefix => {
            !exp.is_empty()
                && actual.len() >= exp.len()
                && eq_str(&actual[..exp.len()], exp, ci)
        }
        AttrMatcher::Suffix => {
            !exp.is_empty()
                && actual.len() >= exp.len()
                && eq_str(&actual[actual.len() - exp.len()..], exp, ci)
        }
        AttrMatcher::Contains => {
            if exp.is_empty() {
                return false;
            }
            if ci {
                actual
                    .to_ascii_lowercase()
                    .contains(&exp.to_ascii_lowercase())
            } else {
                actual.contains(exp)
            }
        }
    }
}

#[inline]
fn eq_str(a: &str, b: &str, case_insensitive: bool) -> bool {
    if case_insensitive {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// HTML attributes whose values are ASCII case-insensitive by default (HTML Living Standard §4.16.3).
fn is_html_case_insensitive_attr(name: &str) -> bool {
    matches!(
        name,
        "type" | "dir" | "method" | "enctype" | "target" | "rel" | "charset" | "lang"
    )
}

fn matches_pseudo_class_v4<V: ElementView>(
    view: &V,
    element: V::Id,
    pc: &PseudoClassV4,
    ctx: EvalContext<V::Id>,
) -> bool {
    match pc {
        PseudoClassV4::Is(list) | PseudoClassV4::Where(list) => {
            matches_selector_list_v4(view, element, list, ctx)
        }
        PseudoClassV4::Not(list) => !matches_selector_list_v4(view, element, list, ctx),
        PseudoClassV4::Has(rels) => rels
            .iter()
            .any(|rel| matches_has_relative(view, element, rel, ctx)),

        PseudoClassV4::Root => view.parent_element(element).is_none(),
        PseudoClassV4::Empty => view.is_empty_node(element),
        PseudoClassV4::FirstChild => view.prev_element_sibling(element).is_none(),
        PseudoClassV4::LastChild => view.next_element_sibling(element).is_none(),
        PseudoClassV4::OnlyChild => {
            view.prev_element_sibling(element).is_none()
                && view.next_element_sibling(element).is_none()
        }
        PseudoClassV4::FirstOfType => nth_of_type_index(view, element, false) == Some(1),
        PseudoClassV4::LastOfType => nth_of_type_index(view, element, true) == Some(1),
        PseudoClassV4::OnlyOfType => {
            nth_of_type_index(view, element, false) == Some(1)
                && nth_of_type_index(view, element, true) == Some(1)
        }
        PseudoClassV4::NthChild(ab, filter) => {
            matches_nth_child(view, element, *ab, filter.as_deref(), false, ctx)
        }
        PseudoClassV4::NthLastChild(ab, filter) => {
            matches_nth_child(view, element, *ab, filter.as_deref(), true, ctx)
        }
        PseudoClassV4::NthOfType(ab) => {
            nth_of_type_index(view, element, false).is_some_and(|i| ab.matches_index(i))
        }
        PseudoClassV4::NthLastOfType(ab) => {
            nth_of_type_index(view, element, true).is_some_and(|i| ab.matches_index(i))
        }

        PseudoClassV4::Scope => match ctx.scope_root {
            Some(root) => root == element,
            None => view.parent_element(element).is_none(),
        },

        PseudoClassV4::AnyLink => {
            let st = view.state(element);
            st.contains(ElementState::LINK)
                || st.contains(ElementState::VISITED)
                || (matches!(view.tag_name(element), Some("a" | "area"))
                    && view.attr(element, "href").is_some())
        }
        PseudoClassV4::Link => {
            let st = view.state(element);
            !st.contains(ElementState::VISITED)
                && (st.contains(ElementState::LINK)
                    || (matches!(view.tag_name(element), Some("a" | "area"))
                        && view.attr(element, "href").is_some()))
        }
        PseudoClassV4::Visited => view.state(element).contains(ElementState::VISITED),
        PseudoClassV4::LocalLink => view.state(element).contains(ElementState::LOCAL_LINK),
        PseudoClassV4::Target => view.state(element).contains(ElementState::TARGET),
        PseudoClassV4::TargetWithin => {
            has_self_or_descendant(view, element, |v, id| {
                v.state(id).contains(ElementState::TARGET)
            })
        }

        PseudoClassV4::Hover => view.state(element).contains(ElementState::HOVER),
        PseudoClassV4::Active => view.state(element).contains(ElementState::ACTIVE),
        PseudoClassV4::Focus => view.state(element).contains(ElementState::FOCUS),
        PseudoClassV4::FocusVisible => view.state(element).contains(ElementState::FOCUS_VISIBLE),
        PseudoClassV4::FocusWithin => {
            view.state(element).contains(ElementState::FOCUS_WITHIN)
                || has_self_or_descendant(view, element, |v, id| {
                    v.state(id).contains(ElementState::FOCUS)
                })
        }

        PseudoClassV4::Dir(dir) => view.direction(element) == *dir,
        PseudoClassV4::Lang(ranges) => {
            let Some(el_lang) = view.language(element) else {
                return false;
            };
            ranges.iter().any(|r| matches_lang_range(el_lang, r))
        }

        PseudoClassV4::Disabled => {
            view.state(element).contains(ElementState::DISABLED)
                || view.attr(element, "disabled").is_some()
        }
        PseudoClassV4::Enabled => {
            !view.state(element).contains(ElementState::DISABLED)
                && view.attr(element, "disabled").is_none()
        }
        PseudoClassV4::ReadOnly => {
            view.state(element).contains(ElementState::READ_ONLY)
                || view.attr(element, "readonly").is_some()
        }
        PseudoClassV4::ReadWrite => {
            !view.state(element).contains(ElementState::READ_ONLY)
                && view.attr(element, "readonly").is_none()
        }
        PseudoClassV4::PlaceholderShown => {
            view.state(element).contains(ElementState::PLACEHOLDER_SHOWN)
        }
        PseudoClassV4::Default => view.state(element).contains(ElementState::DEFAULT),
        PseudoClassV4::Checked => {
            view.state(element).contains(ElementState::CHECKED)
                || view.attr(element, "checked").is_some()
        }
        PseudoClassV4::Indeterminate => view.state(element).contains(ElementState::INDETERMINATE),
        PseudoClassV4::Blank => view.is_empty_node(element),
        PseudoClassV4::Valid => view.state(element).contains(ElementState::VALID),
        PseudoClassV4::Invalid => view.state(element).contains(ElementState::INVALID),
        PseudoClassV4::InRange => view.state(element).contains(ElementState::IN_RANGE),
        PseudoClassV4::OutOfRange => view.state(element).contains(ElementState::OUT_OF_RANGE),
        PseudoClassV4::Required => {
            view.state(element).contains(ElementState::REQUIRED)
                || view.attr(element, "required").is_some()
        }
        PseudoClassV4::Optional => {
            !view.state(element).contains(ElementState::REQUIRED)
                && view.attr(element, "required").is_none()
        }
        PseudoClassV4::UserValid => view.state(element).contains(ElementState::USER_VALID),
        PseudoClassV4::UserInvalid => view.state(element).contains(ElementState::USER_INVALID),
        PseudoClassV4::Autofill => view.state(element).contains(ElementState::AUTOFILL),
        PseudoClassV4::Modal => view.state(element).contains(ElementState::MODAL),
        PseudoClassV4::Fullscreen => view.state(element).contains(ElementState::FULLSCREEN),
        PseudoClassV4::Defined => view.state(element).contains(ElementState::DEFINED),
        PseudoClassV4::Host(opt_comp) => {
            if ctx.scope_root != Some(element) {
                return false;
            }
            opt_comp
                .as_deref()
                .is_none_or(|c| matches_compound_v4(view, element, c, ctx))
        }
        PseudoClassV4::HostContext(comp) => {
            let mut cur = Some(element);
            while let Some(el) = cur {
                if matches_compound_v4(view, el, comp, ctx) {
                    return true;
                }
                cur = view.parent_element(el);
            }
            false
        }
    }
}

/// Evaluates `:nth-child(An+B [of S])` and `:nth-last-child(An+B [of S])`.
///
/// Per Selectors Level 4 §13.3:
/// - If `of S` is present, `element` itself MUST match `S`, and the 1-based index is counted
///   only among sibling elements that also match `S`.
fn matches_nth_child<V: ElementView>(
    view: &V,
    element: V::Id,
    ab: AnPlusB,
    filter: Option<&SelectorListV4>,
    from_end: bool,
    ctx: EvalContext<V::Id>,
) -> bool {
    if let Some(sel_list) = filter {
        if !matches_selector_list_v4(view, element, sel_list, ctx) {
            return false;
        }
    }

    let mut count = 1usize;
    let mut cur = if from_end {
        view.next_element_sibling(element)
    } else {
        view.prev_element_sibling(element)
    };

    while let Some(sib) = cur {
        let include = match filter {
            Some(sel_list) => matches_selector_list_v4(view, sib, sel_list, ctx),
            None => true,
        };
        if include {
            count += 1;
        }
        cur = if from_end {
            view.next_element_sibling(sib)
        } else {
            view.prev_element_sibling(sib)
        };
    }

    ab.matches_index(count)
}

fn nth_of_type_index<V: ElementView>(view: &V, element: V::Id, from_end: bool) -> Option<usize> {
    let tag = view.tag_name(element)?;
    let mut count = 1usize;
    let mut cur = if from_end {
        view.next_element_sibling(element)
    } else {
        view.prev_element_sibling(element)
    };

    while let Some(sib) = cur {
        if view.tag_name(sib).is_some_and(|t| t.eq_ignore_ascii_case(tag)) {
            count += 1;
        }
        cur = if from_end {
            view.next_element_sibling(sib)
        } else {
            view.prev_element_sibling(sib)
        };
    }
    Some(count)
}

/// Evaluates a `:has(<relative-selector>)` anchored at `anchor` using forward
/// combinator traversal so every segment in the relative selector connects directly
/// from `anchor` (including `>`, ` `, `+`, `~`, and chained multi-segment selectors).
fn matches_has_relative<V: ElementView>(
    view: &V,
    anchor: V::Id,
    rel: &RelativeSelectorV4,
    ctx: EvalContext<V::Id>,
) -> bool {
    let has_ctx = EvalContext {
        scope_root: Some(anchor),
        ignore_pseudo_elements: ctx.ignore_pseudo_elements,
    };
    match_has_forward(view, anchor, rel.combinator, &rel.selector, 0, has_ctx)
}

fn match_has_forward<V: ElementView>(
    view: &V,
    current: V::Id,
    combinator: CombinatorV4,
    selector: &ComplexSelectorV4,
    compound_idx: usize,
    ctx: EvalContext<V::Id>,
) -> bool {
    let target_compound = &selector.compounds[compound_idx];
    let is_last = compound_idx + 1 == selector.compounds.len();

    let check_candidate = |cand: V::Id| -> bool {
        if !matches_compound_v4(view, cand, target_compound, ctx) {
            return false;
        }
        if is_last {
            return true;
        }
        let next_comb = selector.combinators[compound_idx];
        match_has_forward(view, cand, next_comb, selector, compound_idx + 1, ctx)
    };

    match combinator {
        CombinatorV4::Child | CombinatorV4::Column => {
            for child in view.element_children(current) {
                if check_candidate(child) {
                    return true;
                }
            }
            false
        }
        CombinatorV4::Descendant => {
            let mut stack = view.element_children(current);
            while let Some(node) = stack.pop() {
                if check_candidate(node) {
                    return true;
                }
                stack.extend(view.element_children(node));
            }
            false
        }
        CombinatorV4::NextSibling => {
            if let Some(next) = view.next_element_sibling(current) {
                check_candidate(next)
            } else {
                false
            }
        }
        CombinatorV4::SubsequentSibling => {
            let mut cur = view.next_element_sibling(current);
            while let Some(sib) = cur {
                if check_candidate(sib) {
                    return true;
                }
                cur = view.next_element_sibling(sib);
            }
            false
        }
    }
}

fn has_self_or_descendant<V: ElementView>(
    view: &V,
    root: V::Id,
    pred: impl Fn(&V, V::Id) -> bool,
) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if pred(view, node) {
            return true;
        }
        stack.extend(view.element_children(node));
    }
    false
}

/// RFC 4647 extended language range matching for `:lang(...)` (Selectors Level 4 §10.2).
fn matches_lang_range(lang_tag: &str, range: &str) -> bool {
    let tag_subs: Vec<&str> = lang_tag.split('-').collect();
    let range_subs: Vec<&str> = range.split('-').collect();
    if range_subs.is_empty() || tag_subs.is_empty() {
        return false;
    }

    // First subtag must match (or be '*')
    if range_subs[0] != "*" && !tag_subs[0].eq_ignore_ascii_case(range_subs[0]) {
        return false;
    }

    let mut ti = 1usize;
    let mut ri = 1usize;
    while ri < range_subs.len() {
        if range_subs[ri] == "*" {
            ri += 1;
            continue;
        }
        if ti >= tag_subs.len() {
            return false;
        }
        if tag_subs[ti].eq_ignore_ascii_case(range_subs[ri]) {
            ti += 1;
            ri += 1;
        } else if tag_subs[ti].len() == 1 {
            // Singleton subtag blocks wildcard skipping per RFC 4647 §3.3.2
            return false;
        } else {
            ti += 1;
        }
    }
    true
}

/// Queries all elements in a subtree rooted at `root` matching `selector_list`.
pub fn query_selector_all_v4<V: ElementView>(
    view: &V,
    root: V::Id,
    list: &SelectorListV4,
) -> Vec<V::Id> {
    let ctx = EvalContext {
        scope_root: Some(root),
        ignore_pseudo_elements: false,
    };
    let mut results = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if matches_selector_list_v4(view, node, list, ctx) {
            results.push(node);
        }
        let mut children = view.element_children(node);
        children.reverse();
        stack.extend(children);
    }
    results
}

/// Returns the closest ancestor (including `element` itself) matching `list`.
pub fn closest_v4<V: ElementView>(
    view: &V,
    element: V::Id,
    list: &SelectorListV4,
    ctx: EvalContext<V::Id>,
) -> Option<V::Id> {
    let mut cur = Some(element);
    while let Some(el) = cur {
        if matches_selector_list_v4(view, el, list, ctx) {
            return Some(el);
        }
        cur = view.parent_element(el);
    }
    None
}

// ============================================================================
// 8. `@supports selector(...)` Feature-Query Evaluator (CSS Conditional 4 §3)
// ============================================================================

/// Capabilities registry describing which CSS declarations and selector features
/// the engine supports for `@supports` evaluation.
#[derive(Debug, Clone)]
pub struct SupportsCapabilities {
    pub supported_properties: HashSet<String>,
    pub support_column_combinator: bool,
    pub support_has: bool,
    pub support_nesting_selector: bool,
}

impl Default for SupportsCapabilities {
    fn default() -> Self {
        let props = [
            "display",
            "color",
            "background",
            "background-color",
            "margin",
            "padding",
            "border",
            "width",
            "height",
            "grid-template-columns",
            "grid-template-rows",
            "subgrid",
            "flex",
            "gap",
            "container-type",
            "container-name",
            "aspect-ratio",
            "anchor-name",
            "position-anchor",
            "break-before",
            "break-after",
            "break-inside",
            "orphans",
            "widows",
            "box-decoration-break",
            "opacity",
            "transform",
            "filter",
            "backdrop-filter",
            "z-index",
            "position",
            "overflow",
            "font-size",
            "font-family",
            "line-height",
            "color-scheme",
            "accent-color",
            "content-visibility",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        Self {
            supported_properties: props,
            support_column_combinator: true,
            support_has: true,
            support_nesting_selector: true,
        }
    }
}

/// AST for `@supports` condition expressions (CSS Conditional Rules Level 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupportsCondition {
    /// `selector(<complex-selector>)`
    Selector(String),
    /// `(property: value)`
    Declaration { property: String, value: String },
    /// `not <condition>`
    Not(Box<SupportsCondition>),
    /// `<cond1> and <cond2> ...`
    And(Vec<SupportsCondition>),
    /// `<cond1> or <cond2> ...`
    Or(Vec<SupportsCondition>),
    /// Unrecognized general-enclosed function/expression — evaluates to `false`.
    GeneralEnclosed(String),
}

impl SupportsCondition {
    /// Parses a `@supports` prelude condition string.
    pub fn parse(input: &str) -> Result<Self, SelectorParseError> {
        let mut parser = SupportsParser::new(input);
        let cond = parser.parse_condition()?;
        parser.skip_ws();
        if !parser.is_eof() {
            return Err(SelectorParseError::new(
                SelectorErrorKind::InvalidSupportsQuery,
                parser.pos,
                format!("unexpected trailing tokens in @supports: `{}`", parser.rest()),
            ));
        }
        Ok(cond)
    }

    /// Evaluates this `@supports` condition against `caps`.
    pub fn evaluate(&self, caps: &SupportsCapabilities) -> bool {
        match self {
            Self::Selector(raw) => evaluate_supports_selector(raw, caps),
            Self::Declaration { property, value } => {
                let prop = property.trim().to_ascii_lowercase();
                let val = value.trim();
                if val.is_empty() {
                    return false;
                }
                if prop.starts_with("--") {
                    return true;
                }
                if !caps.supported_properties.contains(&prop) {
                    return false;
                }
                // Validate known special values (e.g. `display: grid`, `display: subgrid`)
                if prop == "display" {
                    return matches!(
                        val.to_ascii_lowercase().as_str(),
                        "block"
                            | "inline"
                            | "inline-block"
                            | "flex"
                            | "inline-flex"
                            | "grid"
                            | "inline-grid"
                            | "table"
                            | "table-row"
                            | "table-cell"
                            | "table-header-group"
                            | "table-footer-group"
                            | "table-row-group"
                            | "none"
                            | "contents"
                            | "flow-root"
                            | "list-item"
                    );
                }
                true
            }
            Self::Not(inner) => !inner.evaluate(caps),
            Self::And(list) => list.iter().all(|c| c.evaluate(caps)),
            Self::Or(list) => list.iter().any(|c| c.evaluate(caps)),
            Self::GeneralEnclosed(_) => false,
        }
    }
}

/// Evaluates `@supports selector(<raw>)` strictly according to CSS Conditional Rules Level 4 §3.
///
/// Unlike `:is()` forgiving parsing, `@supports selector(...)` returns `false` if ANY
/// syntax error, unknown pseudo-class, unknown pseudo-element, or disallowed feature
/// (such as nested `:has(:has(...))`) is present.
pub fn evaluate_supports_selector(raw: &str, caps: &SupportsCapabilities) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }

    let flags = ParseFlags {
        in_has: false,
        disallow_pseudo_elements: false,
        allow_nesting: caps.support_nesting_selector,
    };

    // Strict check: parse a single complex selector AND strictly validate any `:is()`,
    // `:where()`, and `:has()` inner arguments (so `@supports selector(:is(:unknown))` is false
    // only when strict validation rejects unknown pseudos? Actually per CSS Conditional 4 §3.1:
    // `:is()`/`:where()` are forgiving, so `:is(:unknown)` parses as empty and IS supported if
    // `:is()` is supported; whereas `:unknown` at top level or inside `:not()` is NOT supported;
    // and `:has(:has(a))` is NOT supported!).
    let mut parser = SelectorParser::new(trimmed, flags);
    let Ok(complex) = parser.parse_complex_selector() else {
        return false;
    };
    parser.skip_ws_and_comments();
    if !parser.is_eof() {
        return false;
    }

    // Extra strict check for `:has(...)`: must contain at least one valid relative selector
    // and must not have rejected arguments in `@supports selector(:has(...))`.
    validate_supports_complex(&complex, trimmed, caps)
}

fn validate_supports_complex(
    sel: &ComplexSelectorV4,
    raw: &str,
    caps: &SupportsCapabilities,
) -> bool {
    if !caps.support_column_combinator && sel.combinators.contains(&CombinatorV4::Column) {
        return false;
    }

    // Verify `:has(...)` arguments strictly when checking `@supports selector(:has(...))`
    if let Some(has_idx) = raw.to_ascii_lowercase().find(":has(") {
        if !caps.support_has {
            return false;
        }
        let sub = &raw[has_idx + 4..];
        let mut p = SelectorParser::new(sub, ParseFlags::default());
        if let Ok(inner) = p.consume_balanced_parens() {
            let has_flags = ParseFlags {
                in_has: true,
                disallow_pseudo_elements: true,
                allow_nesting: caps.support_nesting_selector,
            };
            if SelectorParser::parse_strict_relative_list(inner, has_flags).is_err() {
                return false;
            }
        }
    }

    for comp in &sel.compounds {
        for simple in &comp.simple_selectors {
            match simple {
                SimpleSelectorV4::PseudoClass(PseudoClassV4::Has(rels)) => {
                    if !caps.support_has || rels.is_empty() {
                        return false;
                    }
                    for r in rels {
                        if !validate_supports_complex(&r.selector, "", caps) {
                            return false;
                        }
                    }
                }
                SimpleSelectorV4::PseudoClass(PseudoClassV4::Not(list)) => {
                    for s in &list.selectors {
                        if !validate_supports_complex(s, "", caps) {
                            return false;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    true
}

struct SupportsParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> SupportsParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.rest().chars().next() {
            if c.is_ascii_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn consume_keyword_ci(&mut self, kw: &str) -> bool {
        self.skip_ws();
        let rest = self.rest();
        if rest.len() >= kw.len() && rest[..kw.len()].eq_ignore_ascii_case(kw) {
            let after = rest[kw.len()..].chars().next();
            if after.is_none_or(|c| c.is_ascii_whitespace() || c == '(') {
                self.pos += kw.len();
                return true;
            }
        }
        false
    }

    fn parse_condition(&mut self) -> Result<SupportsCondition, SelectorParseError> {
        self.skip_ws();
        if self.consume_keyword_ci("not") {
            let inner = self.parse_in_parens()?;
            return Ok(SupportsCondition::Not(Box::new(inner)));
        }

        let first = self.parse_in_parens()?;
        self.skip_ws();

        if self.consume_keyword_ci("and") {
            let mut items = vec![first];
            loop {
                items.push(self.parse_in_parens()?);
                if !self.consume_keyword_ci("and") {
                    break;
                }
            }
            return Ok(SupportsCondition::And(items));
        }

        if self.consume_keyword_ci("or") {
            let mut items = vec![first];
            loop {
                items.push(self.parse_in_parens()?);
                if !self.consume_keyword_ci("or") {
                    break;
                }
            }
            return Ok(SupportsCondition::Or(items));
        }

        Ok(first)
    }

    fn parse_in_parens(&mut self) -> Result<SupportsCondition, SelectorParseError> {
        self.skip_ws();
        let start = self.pos;

        // Allow unary `not <in-parens>` inside `and`/`or` chains (e.g. `A and not selector(...)`)
        if self.consume_keyword_ci("not") {
            let inner = self.parse_in_parens()?;
            return Ok(SupportsCondition::Not(Box::new(inner)));
        }

        // `selector(...)` function
        if self.rest().len() >= 9 && self.rest()[..9].eq_ignore_ascii_case("selector(") {
            self.pos += 8; // leave '(' for balanced reader
            let inner = self.consume_parens()?;
            return Ok(SupportsCondition::Selector(inner.to_string()));
        }

        // Parenthesized expression: either `( <condition> )` or `( prop: value )`
        if self.rest().starts_with('(') {
            let inner = self.consume_parens()?;
            let trimmed = inner.trim();

            // Check if it's a nested condition (`not ...`, `selector(...)`, `(...) ...`)
            let lower = trimmed.to_ascii_lowercase();
            if lower.starts_with("not ")
                || lower.starts_with("not(")
                || lower.starts_with("selector(")
                || trimmed.starts_with('(')
            {
                let mut sub = SupportsParser::new(trimmed);
                if let Ok(cond) = sub.parse_condition() {
                    sub.skip_ws();
                    if sub.is_eof() {
                        return Ok(cond);
                    }
                }
            }

            // Declaration `(property: value)`
            if let Some(colon) = find_top_level_colon(trimmed) {
                let property = trimmed[..colon].trim().to_string();
                let value = trimmed[colon + 1..].trim().to_string();
                if !property.is_empty() && !value.is_empty() {
                    return Ok(SupportsCondition::Declaration { property, value });
                }
            }

            return Ok(SupportsCondition::GeneralEnclosed(trimmed.to_string()));
        }

        // Unknown function `foo(...)` -> GeneralEnclosed (evaluates to false per spec)
        let fn_start = self.pos;
        while let Some(c) = self.rest().chars().next() {
            if is_ident_char(c) {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        if self.pos > fn_start && self.rest().starts_with('(') {
            let _ = self.consume_parens()?;
            return Ok(SupportsCondition::GeneralEnclosed(
                self.src[fn_start..self.pos].to_string(),
            ));
        }

        Err(SelectorParseError::new(
            SelectorErrorKind::InvalidSupportsQuery,
            start,
            format!("invalid @supports condition at `{}`", self.rest()),
        ))
    }

    fn consume_parens(&mut self) -> Result<&'a str, SelectorParseError> {
        let start = self.pos;
        debug_assert!(self.rest().starts_with('('));
        self.pos += 1;
        let content_start = self.pos;
        let bytes = self.src.as_bytes();
        let mut depth = 1usize;
        let mut quote: Option<u8> = None;

        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            if let Some(q) = quote {
                if b == b'\\' && self.pos + 1 < bytes.len() {
                    self.pos += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                self.pos += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        let inner = &self.src[content_start..self.pos];
                        self.pos += 1;
                        return Ok(inner);
                    }
                }
                _ => {}
            }
            self.pos += 1;
        }
        Err(SelectorParseError::new(
            SelectorErrorKind::UnclosedParen,
            start,
            "unclosed '(' in @supports query",
        ))
    }
}

fn find_top_level_colon(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b':' if depth == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

// ============================================================================
// 9. CSS Nesting Level 1 `&` Rule Desugaring
// ============================================================================

/// A CSS declaration inside a nested or desugared rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedDeclaration {
    pub property: String,
    pub value: String,
    pub important: bool,
}

/// An at-rule wrapper carried during CSS Nesting desugaring (e.g. `@media`, `@supports`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtRuleCondition {
    pub name: String,
    pub prelude: String,
}

/// A CSS rule node supporting arbitrary CSS Nesting Level 1 nesting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedRule {
    pub selector_text: String,
    pub declarations: Vec<NestedDeclaration>,
    pub children: Vec<NestedBlockItem>,
}

/// Items that can appear inside a nested CSS rule body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NestedBlockItem {
    Rule(NestedRule),
    AtRule {
        name: String,
        prelude: String,
        declarations: Vec<NestedDeclaration>,
        children: Vec<NestedBlockItem>,
    },
}

/// Flattened standard CSS rule produced by CSS Nesting Level 1 desugaring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesugaredRule {
    pub selectors: SelectorListV4,
    pub declarations: Vec<NestedDeclaration>,
    pub at_rules: Vec<AtRuleCondition>,
}

impl DesugaredRule {
    pub fn selector_text(&self) -> String {
        self.selectors.to_string()
    }
}

/// Desugars a nested child selector string against a resolved parent `SelectorListV4`
/// according to W3C CSS Nesting Module Level 1 §2.1 & §3:
///
/// 1. If `child_raw` starts with a combinator (`>`, `+`, `~`, `||`), it is treated as
///    `& <child_raw>` (relative nested selector).
/// 2. Otherwise, if the parsed child selector contains no `&`, an implicit descendant
///    combinator is prepended: `& <child_raw>`.
/// 3. Every `&` in the child selector is replaced by the parent selector:
///    - If the parent list has 1 simple/compound/complex selector and `&` is used as a
///      standalone compound (or parent is a single compound), it is spliced directly.
///    - If the parent list has multiple selectors (e.g. `h1, .title`) or complex combinators
///      and `&` is inside a compound (e.g. `&.active`, `&:hover`) or precedes combinators,
///      parent is wrapped in `:is(...)` so specificity and matching semantics match the spec!
pub fn desugar_nested_selector(
    parent: &SelectorListV4,
    child_raw: &str,
) -> Result<SelectorListV4, SelectorParseError> {
    let trimmed = child_raw.trim();
    if trimmed.is_empty() {
        return Err(SelectorParseError::new(
            SelectorErrorKind::InvalidNestingRule,
            0,
            "empty nested selector",
        ));
    }

    let parts = SelectorParser::split_top_level_commas(trimmed);
    let mut result_selectors = Vec::new();

    for part in parts {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }

        // Case 1: leading combinator (`> .a`, `+ p`, `~ div`, `|| col`)
        let normalized = if p.starts_with('>')
            || p.starts_with('+')
            || p.starts_with('~')
            || p.starts_with("||")
        {
            format!("& {p}")
        } else {
            p.to_string()
        };

        let parsed = parse_complex_selector_v4(&normalized)?;

        // Case 2: no `&` anywhere -> prepend implicit `& ` descendant combinator
        let with_nesting = if parsed.contains_nesting() {
            parsed
        } else {
            let mut compounds = Vec::with_capacity(parsed.compounds.len() + 1);
            compounds.push(CompoundSelectorV4::new(vec![SimpleSelectorV4::Nesting]));
            compounds.extend(parsed.compounds);
            let mut combinators = Vec::with_capacity(parsed.combinators.len() + 1);
            combinators.push(CombinatorV4::Descendant);
            combinators.extend(parsed.combinators);
            ComplexSelectorV4 {
                compounds,
                combinators,
            }
        };

        // Case 3: replace every `&` with parent selector (or `:is(parent)`)
        let expanded = substitute_nesting_in_complex(&with_nesting, parent);
        result_selectors.push(expanded);
    }

    if result_selectors.is_empty() {
        return Err(SelectorParseError::new(
            SelectorErrorKind::InvalidNestingRule,
            0,
            "nested selector produced no valid selectors",
        ));
    }

    Ok(SelectorListV4::new(result_selectors))
}

fn substitute_nesting_in_complex(
    child: &ComplexSelectorV4,
    parent: &SelectorListV4,
) -> ComplexSelectorV4 {
    let mut out_compounds = Vec::new();
    let mut out_combinators = Vec::new();

    for (idx, comp) in child.compounds.iter().enumerate() {
        if idx > 0 {
            out_combinators.push(child.combinators[idx - 1]);
        }

        // Fast path: standalone `&` compound and parent is a single complex selector -> splice directly!
        if comp.simple_selectors.len() == 1
            && matches!(comp.simple_selectors[0], SimpleSelectorV4::Nesting)
            && parent.selectors.len() == 1
        {
            let p_sel = &parent.selectors[0];
            out_compounds.extend(p_sel.compounds.iter().cloned());
            out_combinators.extend(p_sel.combinators.iter().copied());
            continue;
        }

        // Fast path: `&` inside a compound (e.g. `&.active`, `&:hover`) and parent is a single
        // simple/compound selector (no combinators) -> merge simple selectors directly!
        if comp
            .simple_selectors
            .iter()
            .any(|s| matches!(s, SimpleSelectorV4::Nesting))
            && parent.selectors.len() == 1
            && parent.selectors[0].compounds.len() == 1
        {
            let parent_simples = &parent.selectors[0].compounds[0].simple_selectors;
            let mut merged = Vec::new();
            for s in &comp.simple_selectors {
                if matches!(s, SimpleSelectorV4::Nesting) {
                    merged.extend(parent_simples.iter().cloned());
                } else {
                    merged.push(substitute_nesting_in_simple(s, parent));
                }
            }
            out_compounds.push(CompoundSelectorV4::new(merged));
            continue;
        }

        // General spec-compliant path (CSS Nesting Level 1 §2.1): replace `&` with `:is(<parent>)`
        let mut new_simples = Vec::with_capacity(comp.simple_selectors.len());
        for s in &comp.simple_selectors {
            if matches!(s, SimpleSelectorV4::Nesting) {
                new_simples.push(SimpleSelectorV4::PseudoClass(PseudoClassV4::Is(
                    parent.clone(),
                )));
            } else {
                new_simples.push(substitute_nesting_in_simple(s, parent));
            }
        }
        out_compounds.push(CompoundSelectorV4::new(new_simples));
    }

    ComplexSelectorV4 {
        compounds: out_compounds,
        combinators: out_combinators,
    }
}

fn substitute_nesting_in_simple(
    simple: &SimpleSelectorV4,
    parent: &SelectorListV4,
) -> SimpleSelectorV4 {
    match simple {
        SimpleSelectorV4::Nesting => {
            SimpleSelectorV4::PseudoClass(PseudoClassV4::Is(parent.clone()))
        }
        SimpleSelectorV4::PseudoClass(PseudoClassV4::Is(list)) => {
            SimpleSelectorV4::PseudoClass(PseudoClassV4::Is(substitute_nesting_in_list(
                list, parent,
            )))
        }
        SimpleSelectorV4::PseudoClass(PseudoClassV4::Where(list)) => {
            SimpleSelectorV4::PseudoClass(PseudoClassV4::Where(substitute_nesting_in_list(
                list, parent,
            )))
        }
        SimpleSelectorV4::PseudoClass(PseudoClassV4::Not(list)) => {
            SimpleSelectorV4::PseudoClass(PseudoClassV4::Not(substitute_nesting_in_list(
                list, parent,
            )))
        }
        SimpleSelectorV4::PseudoClass(PseudoClassV4::Has(rels)) => {
            let new_rels = rels
                .iter()
                .map(|r| RelativeSelectorV4 {
                    combinator: r.combinator,
                    selector: substitute_nesting_in_complex(&r.selector, parent),
                })
                .collect();
            SimpleSelectorV4::PseudoClass(PseudoClassV4::Has(new_rels))
        }
        SimpleSelectorV4::PseudoClass(PseudoClassV4::NthChild(ab, Some(list))) => {
            SimpleSelectorV4::PseudoClass(PseudoClassV4::NthChild(
                *ab,
                Some(Box::new(substitute_nesting_in_list(list, parent))),
            ))
        }
        SimpleSelectorV4::PseudoClass(PseudoClassV4::NthLastChild(ab, Some(list))) => {
            SimpleSelectorV4::PseudoClass(PseudoClassV4::NthLastChild(
                *ab,
                Some(Box::new(substitute_nesting_in_list(list, parent))),
            ))
        }
        other => other.clone(),
    }
}

fn substitute_nesting_in_list(
    list: &SelectorListV4,
    parent: &SelectorListV4,
) -> SelectorListV4 {
    SelectorListV4::new(
        list.selectors
            .iter()
            .map(|s| substitute_nesting_in_complex(s, parent))
            .collect(),
    )
}

/// Parses a CSS stylesheet containing CSS Nesting Level 1 rules and at-rules,
/// and desugars them into a flat list of standard CSS rules.
pub fn parse_and_desugar_nested_css(css: &str) -> Result<Vec<DesugaredRule>, SelectorParseError> {
    let items = parse_nested_block_items(css)?;
    let mut out = Vec::new();
    for item in items {
        desugar_item(&item, None, &[], &mut out)?;
    }
    Ok(out)
}

fn desugar_item(
    item: &NestedBlockItem,
    parent_selectors: Option<&SelectorListV4>,
    at_stack: &[AtRuleCondition],
    out: &mut Vec<DesugaredRule>,
) -> Result<(), SelectorParseError> {
    match item {
        NestedBlockItem::Rule(rule) => {
            let resolved = match parent_selectors {
                Some(parent) => desugar_nested_selector(parent, &rule.selector_text)?,
                None => parse_selector_list_v4(&rule.selector_text)?,
            };

            if !rule.declarations.is_empty() {
                out.push(DesugaredRule {
                    selectors: resolved.clone(),
                    declarations: rule.declarations.clone(),
                    at_rules: at_stack.to_vec(),
                });
            }

            for child in &rule.children {
                desugar_item(child, Some(&resolved), at_stack, out)?;
            }
            Ok(())
        }
        NestedBlockItem::AtRule {
            name,
            prelude,
            declarations,
            children,
        } => {
            let mut next_stack = at_stack.to_vec();
            next_stack.push(AtRuleCondition {
                name: name.clone(),
                prelude: prelude.clone(),
            });

            if !declarations.is_empty() {
                if let Some(parent) = parent_selectors {
                    out.push(DesugaredRule {
                        selectors: parent.clone(),
                        declarations: declarations.clone(),
                        at_rules: next_stack.clone(),
                    });
                }
            }

            for child in children {
                desugar_item(child, parent_selectors, &next_stack, out)?;
            }
            Ok(())
        }
    }
}

/// Parses a block body containing declarations, nested style rules, and nested at-rules.
fn parse_nested_block_items(input: &str) -> Result<Vec<NestedBlockItem>, SelectorParseError> {
    let (_decls, items) = parse_block_contents(input)?;
    Ok(items)
}

fn parse_block_contents(
    input: &str,
) -> Result<(Vec<NestedDeclaration>, Vec<NestedBlockItem>), SelectorParseError> {
    let mut decls = Vec::new();
    let mut items = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // Skip whitespace & comments
        i = skip_ws_comments_at(input, i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b';' {
            i += 1;
            continue;
        }

        // Scan until `;` or `{` at depth 0
        let stmt_start = i;
        let mut depth_paren = 0usize;
        let mut depth_bracket = 0usize;
        let mut quote: Option<u8> = None;
        let mut delim = None;

        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth_paren += 1,
                b')' => depth_paren = depth_paren.saturating_sub(1),
                b'[' => depth_bracket += 1,
                b']' => depth_bracket = depth_bracket.saturating_sub(1),
                b';' if depth_paren == 0 && depth_bracket == 0 => {
                    delim = Some(b';');
                    break;
                }
                b'{' if depth_paren == 0 && depth_bracket == 0 => {
                    delim = Some(b'{');
                    break;
                }
                _ => {}
            }
            i += 1;
        }

        let header = strip_comments_trim(&input[stmt_start..i]);
        match delim {
            Some(b'{') => {
                // Consume matching `{ ... }`
                let body_start = i + 1;
                let body_end = find_matching_brace(input, i)?;
                let body = &input[body_start..body_end];
                i = body_end + 1;

                let (child_decls, child_items) = parse_block_contents(body)?;
                if let Some(rest_at) = header.strip_prefix('@') {
                    let mut parts = rest_at.splitn(2, char::is_whitespace);
                    let name = parts.next().unwrap_or("").trim().to_ascii_lowercase();
                    let prelude = parts.next().unwrap_or("").trim().to_string();
                    items.push(NestedBlockItem::AtRule {
                        name,
                        prelude,
                        declarations: child_decls,
                        children: child_items,
                    });
                } else {
                    items.push(NestedBlockItem::Rule(NestedRule {
                        selector_text: header,
                        declarations: child_decls,
                        children: child_items,
                    }));
                }
            }
            Some(b';') | None => {
                if delim == Some(b';') {
                    i += 1;
                }
                if !header.is_empty() && !header.starts_with('@') {
                    if let Some(decl) = parse_nested_declaration(&header) {
                        decls.push(decl);
                    }
                }
            }
            _ => unreachable!(),
        }
    }

    Ok((decls, items))
}

fn parse_nested_declaration(s: &str) -> Option<NestedDeclaration> {
    let colon = find_top_level_colon(s)?;
    let property = s[..colon].trim().to_ascii_lowercase();
    if property.is_empty() {
        return None;
    }
    let raw_val = s[colon + 1..].trim();
    let (value, important) = strip_important_flag(raw_val);
    if value.is_empty() {
        return None;
    }
    Some(NestedDeclaration {
        property,
        value: value.to_string(),
        important,
    })
}

fn strip_important_flag(val: &str) -> (&str, bool) {
    let trimmed = val.trim();
    if let Some(idx) = trimmed.rfind('!') {
        let after = trimmed[idx + 1..].trim();
        if after.eq_ignore_ascii_case("important") {
            return (trimmed[..idx].trim_end(), true);
        }
    }
    (trimmed, false)
}

fn skip_ws_comments_at(s: &str, mut i: usize) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            break;
        }
    }
    i
}

fn find_matching_brace(s: &str, open_idx: usize) -> Result<usize, SelectorParseError> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = open_idx;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => {}
        }
        i += 1;
    }

    Err(SelectorParseError::new(
        SelectorErrorKind::InvalidNestingRule,
        open_idx,
        "unclosed '{' in nested CSS block",
    ))
}

// ============================================================================
// 10. Selector Indexing & Fast Bloom-Filter Prefiltering
// ============================================================================

/// Fast 64-bit ancestor/subject Bloom filter for accelerating selector matching on large DOMs.
///
/// Extracts required tag, id, and class hashes from a `ComplexSelectorV4`'s ancestor chain
/// so non-matching subtrees can be rejected in O(1) bitwise AND before running full matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AncestorBloomFilter {
    mask: u64,
}

impl AncestorBloomFilter {
    pub const EMPTY: Self = Self { mask: 0 };

    #[inline]
    pub fn insert_str(&mut self, value: &str) {
        self.mask |= Self::hash_bits(value);
    }

    #[inline]
    pub fn might_contain(&self, value: &str) -> bool {
        let bits = Self::hash_bits(value);
        (self.mask & bits) == bits
    }

    #[inline]
    pub fn might_match_required(&self, required: AncestorBloomFilter) -> bool {
        (self.mask & required.mask) == required.mask
    }

    #[inline]
    fn hash_bits(s: &str) -> u64 {
        // FNV-1a 64-bit -> 2 bit positions in 0..64
        let mut h: u64 = 0xcbf29ce484222325;
        for b in s.bytes() {
            h ^= u64::from(b.to_ascii_lowercase());
            h = h.wrapping_mul(0x100000001b3);
        }
        let b1 = (h & 63) as u32;
        let b2 = ((h >> 16) & 63) as u32;
        (1u64 << b1) | (1u64 << b2)
    }

    /// Computes the required ancestor bloom mask for a complex selector (excluding subject).
    pub fn required_ancestors_for(sel: &ComplexSelectorV4) -> Self {
        let mut filter = Self::EMPTY;
        if sel.compounds.len() <= 1 {
            return filter;
        }
        for i in 0..(sel.compounds.len() - 1) {
            if matches!(
                sel.combinators[i],
                CombinatorV4::Descendant | CombinatorV4::Child
            ) {
                for simple in &sel.compounds[i].simple_selectors {
                    match simple {
                        SimpleSelectorV4::Type { name, .. } => filter.insert_str(name),
                        SimpleSelectorV4::Id(id) => filter.insert_str(id),
                        SimpleSelectorV4::Class(cls) => filter.insert_str(cls),
                        _ => {}
                    }
                }
            }
        }
        filter
    }

    /// Builds the bloom filter of all ancestor elements above `element`.
    pub fn for_ancestors<V: ElementView>(view: &V, element: V::Id) -> Self {
        let mut filter = Self::EMPTY;
        let mut cur = view.parent_element(element);
        while let Some(anc) = cur {
            if let Some(tag) = view.tag_name(anc) {
                filter.insert_str(tag);
            }
            if let Some(id) = view.id_attr(anc) {
                filter.insert_str(id);
            }
            if let Some(cls_attr) = view.attr(anc, "class") {
                for cls in cls_attr.split_ascii_whitespace() {
                    filter.insert_str(cls);
                }
            }
            cur = view.parent_element(anc);
        }
        filter
    }
}

/// Bucketed selector index for O(1) candidate lookup by rightmost ID, class, or tag.
#[derive(Debug, Clone, Default)]
pub struct SelectorIndex<T> {
    by_id: HashMap<String, Vec<usize>>,
    by_class: HashMap<String, Vec<usize>>,
    by_tag: HashMap<String, Vec<usize>>,
    universal: Vec<usize>,
    entries: Vec<(ComplexSelectorV4, AncestorBloomFilter, T)>,
}

impl<T> SelectorIndex<T> {
    pub fn new() -> Self {
        Self {
            by_id: HashMap::new(),
            by_class: HashMap::new(),
            by_tag: HashMap::new(),
            universal: Vec::new(),
            entries: Vec::new(),
        }
    }

    pub fn insert(&mut self, selector: ComplexSelectorV4, payload: T) {
        let idx = self.entries.len();
        let bloom = AncestorBloomFilter::required_ancestors_for(&selector);
        let subject = selector.subject();

        let mut bucketed = false;
        for simple in &subject.simple_selectors {
            if let SimpleSelectorV4::Id(id) = simple {
                self.by_id.entry(id.clone()).or_default().push(idx);
                bucketed = true;
                break;
            }
        }
        if !bucketed {
            for simple in &subject.simple_selectors {
                if let SimpleSelectorV4::Class(cls) = simple {
                    self.by_class.entry(cls.clone()).or_default().push(idx);
                    bucketed = true;
                    break;
                }
            }
        }
        if !bucketed {
            for simple in &subject.simple_selectors {
                if let SimpleSelectorV4::Type { name, .. } = simple {
                    self.by_tag.entry(name.clone()).or_default().push(idx);
                    bucketed = true;
                    break;
                }
            }
        }
        if !bucketed {
            self.universal.push(idx);
        }

        self.entries.push((selector, bloom, payload));
    }

    /// Returns references to all payloads whose selector matches `element`.
    pub fn matching_payloads<V: ElementView>(
        &self,
        view: &V,
        element: V::Id,
        ctx: EvalContext<V::Id>,
    ) -> Vec<(&ComplexSelectorV4, &T)> {
        let anc_bloom = AncestorBloomFilter::for_ancestors(view, element);
        let mut candidate_indices = Vec::new();

        if let Some(id) = view.id_attr(element) {
            if let Some(list) = self.by_id.get(id) {
                candidate_indices.extend_from_slice(list);
            }
        }
        if let Some(cls_attr) = view.attr(element, "class") {
            for cls in cls_attr.split_ascii_whitespace() {
                if let Some(list) = self.by_class.get(cls) {
                    candidate_indices.extend_from_slice(list);
                }
            }
        }
        if let Some(tag) = view.tag_name(element) {
            if let Some(list) = self.by_tag.get(&tag.to_ascii_lowercase()) {
                candidate_indices.extend_from_slice(list);
            }
        }
        candidate_indices.extend_from_slice(&self.universal);
        candidate_indices.sort_unstable();
        candidate_indices.dedup();

        let mut out = Vec::new();
        for idx in candidate_indices {
            let (sel, req_bloom, payload) = &self.entries[idx];
            if anc_bloom.might_match_required(*req_bloom)
                && matches_complex_selector_v4(view, element, sel, ctx)
            {
                out.push((sel, payload));
            }
        }
        out
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

// ============================================================================
// 11. Selector Invalidation Engine (Blink / Servo Invalidation Sets + :has())
// ============================================================================

/// Describes which DOM elements must be restyled when a feature (class, id, attribute,
/// or state) mutates on an element.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InvalidationSet {
    /// The mutated element itself may change matching status.
    pub invalidates_self: bool,
    /// Entire descendant subtree must be restyled (e.g. `.a *` or complex `:is()`).
    pub whole_subtree: bool,
    /// Specific descendant classes that may be affected.
    pub descendant_classes: HashSet<String>,
    /// Specific descendant IDs that may be affected.
    pub descendant_ids: HashSet<String>,
    /// Specific descendant tag names that may be affected.
    pub descendant_tags: HashSet<String>,
    /// Specific descendant attributes that may be affected.
    pub descendant_attrs: HashSet<String>,
    /// Maximum sibling distance to walk forward (`None` = unlimited `~`, `Some(1)` = `+`).
    pub max_next_sibling_distance: Option<usize>,
    /// Sibling classes that may be affected by `+` / `~`.
    pub sibling_classes: HashSet<String>,
    /// Sibling tags that may be affected by `+` / `~`.
    pub sibling_tags: HashSet<String>,
    /// Whether an ancestor may be invalidated due to `:has(...)`.
    pub invalidates_ancestors_via_has: bool,
    /// Whether the direct parent may be invalidated due to `:has(> ...)`.
    pub invalidates_parent_via_has: bool,
    /// Whether preceding siblings may be invalidated due to `:has(+ ...)` / `:has(~ ...)`.
    pub invalidates_prev_siblings_via_has: bool,
}

impl InvalidationSet {
    pub fn merge(&mut self, other: &Self) {
        self.invalidates_self |= other.invalidates_self;
        self.whole_subtree |= other.whole_subtree;
        self.descendant_classes
            .extend(other.descendant_classes.iter().cloned());
        self.descendant_ids
            .extend(other.descendant_ids.iter().cloned());
        self.descendant_tags
            .extend(other.descendant_tags.iter().cloned());
        self.descendant_attrs
            .extend(other.descendant_attrs.iter().cloned());
        self.sibling_classes
            .extend(other.sibling_classes.iter().cloned());
        self.sibling_tags.extend(other.sibling_tags.iter().cloned());
        self.invalidates_ancestors_via_has |= other.invalidates_ancestors_via_has;
        self.invalidates_parent_via_has |= other.invalidates_parent_via_has;
        self.invalidates_prev_siblings_via_has |= other.invalidates_prev_siblings_via_has;

        self.max_next_sibling_distance = match (
            self.max_next_sibling_distance,
            other.max_next_sibling_distance,
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
    }

    /// Computes all affected element IDs in `view` when `mutated` changes.
    pub fn collect_affected_elements<V: ElementView>(
        &self,
        view: &V,
        mutated: V::Id,
    ) -> Vec<V::Id> {
        let mut affected = Vec::new();
        let mut push_unique = |id: V::Id| {
            if !affected.contains(&id) {
                affected.push(id);
            }
        };

        if self.invalidates_self {
            push_unique(mutated);
        }

        // Descendant invalidation
        if self.whole_subtree
            || !self.descendant_classes.is_empty()
            || !self.descendant_ids.is_empty()
            || !self.descendant_tags.is_empty()
            || !self.descendant_attrs.is_empty()
        {
            let mut stack = view.element_children(mutated);
            while let Some(node) = stack.pop() {
                if self.whole_subtree || self.matches_descendant_filter(view, node) {
                    push_unique(node);
                }
                stack.extend(view.element_children(node));
            }
        }

        // Next sibling invalidation (`+` / `~`)
        if !self.sibling_classes.is_empty()
            || !self.sibling_tags.is_empty()
            || self.max_next_sibling_distance.is_some()
        {
            let mut cur = view.next_element_sibling(mutated);
            let mut step = 1usize;
            while let Some(sib) = cur {
                if let Some(limit) = self.max_next_sibling_distance {
                    if step > limit {
                        break;
                    }
                }
                let matches_sib = (self.sibling_classes.is_empty() && self.sibling_tags.is_empty())
                    || self.sibling_classes.iter().any(|c| view.has_class(sib, c))
                    || view
                        .tag_name(sib)
                        .is_some_and(|t| self.sibling_tags.contains(&t.to_ascii_lowercase()));
                if matches_sib {
                    push_unique(sib);
                }
                cur = view.next_element_sibling(sib);
                step += 1;
            }
        }

        // `:has()` upward & backward invalidation
        if self.invalidates_parent_via_has {
            if let Some(parent) = view.parent_element(mutated) {
                push_unique(parent);
            }
        }
        if self.invalidates_ancestors_via_has {
            let mut cur = view.parent_element(mutated);
            while let Some(anc) = cur {
                push_unique(anc);
                cur = view.parent_element(anc);
            }
        }
        if self.invalidates_prev_siblings_via_has {
            let mut cur = view.prev_element_sibling(mutated);
            while let Some(prev) = cur {
                push_unique(prev);
                cur = view.prev_element_sibling(prev);
            }
        }

        affected
    }

    fn matches_descendant_filter<V: ElementView>(&self, view: &V, id: V::Id) -> bool {
        if let Some(el_id) = view.id_attr(id) {
            if self.descendant_ids.contains(el_id) {
                return true;
            }
        }
        if self.descendant_classes.iter().any(|c| view.has_class(id, c)) {
            return true;
        }
        if let Some(tag) = view.tag_name(id) {
            if self.descendant_tags.contains(&tag.to_ascii_lowercase()) {
                return true;
            }
        }
        if self
            .descendant_attrs
            .iter()
            .any(|attr| view.attr(id, attr).is_some())
        {
            return true;
        }
        false
    }
}

/// Key identifying a DOM feature whose mutation triggers invalidation lookup.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum InvalidationFeature {
    Class(String),
    Id(String),
    Attribute(String),
    Tag(String),
}

/// Maps DOM features to their aggregated `InvalidationSet`s across a stylesheet.
#[derive(Debug, Clone, Default)]
pub struct InvalidationMap {
    sets: HashMap<InvalidationFeature, InvalidationSet>,
}

impl InvalidationMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Indexes all selectors in `list` into this invalidation map.
    pub fn add_selector_list(&mut self, list: &SelectorListV4) {
        for sel in &list.selectors {
            self.add_complex_selector(sel);
        }
    }

    /// Extracts invalidation dependencies from a single `ComplexSelectorV4`.
    pub fn add_complex_selector(&mut self, sel: &ComplexSelectorV4) {
        let subject = sel.subject();

        // 1. Features in the subject compound invalidate self (plus any `:has()` inside it)
        for simple in &subject.simple_selectors {
            self.index_subject_simple(simple);
        }

        // 2. Features in non-subject compounds invalidate descendants or following siblings
        if sel.compounds.len() > 1 {
            let subject_features = extract_compound_features(subject);
            for i in 0..(sel.compounds.len() - 1) {
                let comp = &sel.compounds[i];
                let comb = sel.combinators[i];
                let is_sibling_comb = matches!(
                    comb,
                    CombinatorV4::NextSibling | CombinatorV4::SubsequentSibling
                );
                let features = extract_compound_features(comp);

                for feat in features {
                    let entry = self.sets.entry(feat).or_default();
                    if is_sibling_comb {
                        if comb == CombinatorV4::NextSibling && i + 1 == sel.compounds.len() - 1 {
                            entry.max_next_sibling_distance = Some(
                                entry.max_next_sibling_distance.map_or(1, |prev| prev.max(1)),
                            );
                        } else {
                            entry.max_next_sibling_distance = None;
                        }
                        for sf in &subject_features {
                            match sf {
                                InvalidationFeature::Class(c) => {
                                    entry.sibling_classes.insert(c.clone());
                                }
                                InvalidationFeature::Tag(t) => {
                                    entry.sibling_tags.insert(t.clone());
                                }
                                _ => {}
                            }
                        }
                    } else if subject_features.is_empty() {
                        entry.whole_subtree = true;
                    } else {
                        for sf in &subject_features {
                            match sf {
                                InvalidationFeature::Class(c) => {
                                    entry.descendant_classes.insert(c.clone());
                                }
                                InvalidationFeature::Id(id) => {
                                    entry.descendant_ids.insert(id.clone());
                                }
                                InvalidationFeature::Tag(t) => {
                                    entry.descendant_tags.insert(t.clone());
                                }
                                InvalidationFeature::Attribute(a) => {
                                    entry.descendant_attrs.insert(a.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn index_subject_simple(&mut self, simple: &SimpleSelectorV4) {
        match simple {
            SimpleSelectorV4::Class(c) => {
                self.sets
                    .entry(InvalidationFeature::Class(c.clone()))
                    .or_default()
                    .invalidates_self = true;
            }
            SimpleSelectorV4::Id(id) => {
                self.sets
                    .entry(InvalidationFeature::Id(id.clone()))
                    .or_default()
                    .invalidates_self = true;
            }
            SimpleSelectorV4::Attribute { name, .. } => {
                self.sets
                    .entry(InvalidationFeature::Attribute(name.clone()))
                    .or_default()
                    .invalidates_self = true;
            }
            SimpleSelectorV4::PseudoClass(
                PseudoClassV4::Is(list)
                | PseudoClassV4::Where(list)
                | PseudoClassV4::Not(list),
            ) => {
                self.add_selector_list(list);
            }
            SimpleSelectorV4::PseudoClass(
                PseudoClassV4::NthChild(_, Some(list))
                | PseudoClassV4::NthLastChild(_, Some(list)),
            ) => {
                self.add_selector_list(list);
            }
            SimpleSelectorV4::PseudoClass(PseudoClassV4::Has(rels)) => {
                for rel in rels {
                    let feats = extract_complex_features(&rel.selector);
                    for feat in feats {
                        let entry = self.sets.entry(feat).or_default();
                        match rel.combinator {
                            CombinatorV4::Child | CombinatorV4::Column => {
                                if rel.selector.compounds.len() == 1 {
                                    entry.invalidates_parent_via_has = true;
                                } else {
                                    entry.invalidates_ancestors_via_has = true;
                                }
                            }
                            CombinatorV4::Descendant => {
                                entry.invalidates_ancestors_via_has = true;
                            }
                            CombinatorV4::NextSibling | CombinatorV4::SubsequentSibling => {
                                entry.invalidates_prev_siblings_via_has = true;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn get(&self, feature: &InvalidationFeature) -> Option<&InvalidationSet> {
        self.sets.get(feature)
    }

    pub fn feature_count(&self) -> usize {
        self.sets.len()
    }
}

fn extract_compound_features(comp: &CompoundSelectorV4) -> Vec<InvalidationFeature> {
    let mut out = Vec::new();
    for s in &comp.simple_selectors {
        match s {
            SimpleSelectorV4::Class(c) => out.push(InvalidationFeature::Class(c.clone())),
            SimpleSelectorV4::Id(id) => out.push(InvalidationFeature::Id(id.clone())),
            SimpleSelectorV4::Attribute { name, .. } => {
                out.push(InvalidationFeature::Attribute(name.clone()));
            }
            SimpleSelectorV4::Type { name, .. } => out.push(InvalidationFeature::Tag(name.clone())),
            _ => {}
        }
    }
    out
}

fn extract_complex_features(sel: &ComplexSelectorV4) -> Vec<InvalidationFeature> {
    let mut out = Vec::new();
    for comp in &sel.compounds {
        out.extend(extract_compound_features(comp));
    }
    out
}

// ============================================================================
// 12. Canonical Selector Normalization & Legacy AST Interop
// ============================================================================

/// Canonicalizes a `CompoundSelectorV4` into standard W3C CSSOM ordering:
/// type/universal -> `&` -> `#id` -> `.class` -> `[attr]` -> `:pseudo-class` -> `::pseudo-element`,
/// deduplicating identical simple selectors.
pub fn canonicalize_compound(compound: &CompoundSelectorV4) -> CompoundSelectorV4 {
    let mut items = compound.simple_selectors.clone();
    items.sort_by_key(|s| match s {
        SimpleSelectorV4::Universal(_) | SimpleSelectorV4::Type { .. } => 0u8,
        SimpleSelectorV4::Nesting => 1,
        SimpleSelectorV4::Id(_) => 2,
        SimpleSelectorV4::Class(_) => 3,
        SimpleSelectorV4::Attribute { .. } => 4,
        SimpleSelectorV4::PseudoClass(_) => 5,
        SimpleSelectorV4::PseudoElement(_) => 6,
    });
    let mut deduped: Vec<SimpleSelectorV4> = Vec::with_capacity(items.len());
    for item in items {
        if !deduped.contains(&item) {
            deduped.push(item);
        }
    }
    CompoundSelectorV4::new(deduped)
}

/// Canonicalizes all compounds in a `ComplexSelectorV4`.
pub fn canonicalize_complex(sel: &ComplexSelectorV4) -> ComplexSelectorV4 {
    ComplexSelectorV4 {
        compounds: sel.compounds.iter().map(canonicalize_compound).collect(),
        combinators: sel.combinators.clone(),
    }
}

/// Converts a `DesugaredRule` into a formatted standard CSS rule string,
/// wrapping it in any bubbled `@media` / `@supports` / `@container` at-rules.
pub fn format_desugared_rule_css(rule: &DesugaredRule) -> String {
    let mut body = String::new();
    body.push_str(&rule.selectors.to_string());
    body.push_str(" { ");
    for (i, d) in rule.declarations.iter().enumerate() {
        if i > 0 {
            body.push(' ');
        }
        body.push_str(&d.property);
        body.push_str(": ");
        body.push_str(&d.value);
        if d.important {
            body.push_str(" !important");
        }
        body.push(';');
    }
    body.push_str(" }");

    let mut wrapped = body;
    for at in rule.at_rules.iter().rev() {
        wrapped = format!("@{} {} {{ {} }}", at.name, at.prelude, wrapped);
    }
    wrapped
}

/// Converts a `ComplexSelectorV4` to the crate's existing `crate::ast::Selector`
/// for interoperability with legacy style matching paths.
pub fn to_legacy_selector(sel: &ComplexSelectorV4) -> crate::ast::Selector {
    let subject = sel
        .subject()
        .simple_selectors
        .iter()
        .filter_map(to_legacy_simple)
        .collect();

    let mut ancestors = Vec::new();
    if sel.compounds.len() > 1 {
        for i in (0..(sel.compounds.len() - 1)).rev() {
            let comb = match sel.combinators[i] {
                CombinatorV4::Descendant => crate::ast::Combinator::Descendant,
                CombinatorV4::Child | CombinatorV4::Column => crate::ast::Combinator::Child,
                CombinatorV4::NextSibling => crate::ast::Combinator::NextSibling,
                CombinatorV4::SubsequentSibling => crate::ast::Combinator::SubsequentSibling,
            };
            let simples = sel.compounds[i]
                .simple_selectors
                .iter()
                .filter_map(to_legacy_simple)
                .collect();
            ancestors.push(crate::ast::SelectorSegment {
                combinator: comb,
                simple_selectors: simples,
            });
        }
    }

    crate::ast::Selector::with_ancestors(subject, ancestors)
}

fn to_legacy_simple(s: &SimpleSelectorV4) -> Option<crate::ast::SimpleSelector> {
    match s {
        SimpleSelectorV4::Universal(_) => Some(crate::ast::SimpleSelector::Universal),
        SimpleSelectorV4::Type { name, .. } => Some(crate::ast::SimpleSelector::Tag(name.clone())),
        SimpleSelectorV4::Id(id) => Some(crate::ast::SimpleSelector::Id(id.clone())),
        SimpleSelectorV4::Class(cls) => Some(crate::ast::SimpleSelector::Class(cls.clone())),
        SimpleSelectorV4::Attribute {
            name,
            matcher,
            value,
            ..
        } => {
            let op = match matcher {
                AttrMatcher::Exists => crate::ast::AttrOp::Exists,
                AttrMatcher::Exact => crate::ast::AttrOp::Exact,
                AttrMatcher::Includes => crate::ast::AttrOp::Includes,
                AttrMatcher::DashMatch => crate::ast::AttrOp::DashMatch,
                AttrMatcher::Prefix => crate::ast::AttrOp::Prefix,
                AttrMatcher::Suffix => crate::ast::AttrOp::Suffix,
                AttrMatcher::Contains => crate::ast::AttrOp::Contains,
            };
            Some(crate::ast::SimpleSelector::Attribute {
                name: name.clone(),
                op,
                value: value.clone(),
            })
        }
        SimpleSelectorV4::PseudoClass(PseudoClassV4::Is(list)) => Some(
            crate::ast::SimpleSelector::Is(list.selectors.iter().map(to_legacy_selector).collect()),
        ),
        SimpleSelectorV4::PseudoClass(PseudoClassV4::Where(list)) => {
            Some(crate::ast::SimpleSelector::Where(
                list.selectors.iter().map(to_legacy_selector).collect(),
            ))
        }
        SimpleSelectorV4::PseudoClass(PseudoClassV4::Not(list)) => {
            Some(crate::ast::SimpleSelector::Not(
                list.selectors.iter().map(to_legacy_selector).collect(),
            ))
        }
        SimpleSelectorV4::PseudoClass(PseudoClassV4::Has(rels)) => {
            let legacy_rels = rels
                .iter()
                .map(|r| crate::ast::RelativeSelector {
                    combinator: match r.combinator {
                        CombinatorV4::Descendant => crate::ast::Combinator::Descendant,
                        CombinatorV4::Child | CombinatorV4::Column => {
                            crate::ast::Combinator::Child
                        }
                        CombinatorV4::NextSibling => crate::ast::Combinator::NextSibling,
                        CombinatorV4::SubsequentSibling => {
                            crate::ast::Combinator::SubsequentSibling
                        }
                    },
                    selector: to_legacy_selector(&r.selector),
                })
                .collect();
            Some(crate::ast::SimpleSelector::Has(legacy_rels))
        }
        SimpleSelectorV4::PseudoClass(pc) => {
            let text = pc.to_string();
            Some(crate::ast::SimpleSelector::PseudoClass(
                text.trim_start_matches(':').to_string(),
            ))
        }
        SimpleSelectorV4::PseudoElement(pe) => {
            let text = pe.to_string();
            Some(crate::ast::SimpleSelector::PseudoClass(
                text.trim_start_matches(':').to_string(),
            ))
        }
        SimpleSelectorV4::Nesting => Some(crate::ast::SimpleSelector::Nesting),
    }
}

/// Summary of `:has()` relational requirements on a selector list, used by style engines
/// to skip `:has()` evaluation on elements that have no relevant descendants/siblings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HasUsageSummary {
    pub uses_child: bool,
    pub uses_descendant: bool,
    pub uses_next_sibling: bool,
    pub uses_subsequent_sibling: bool,
}

impl HasUsageSummary {
    pub fn analyze_selector_list(list: &SelectorListV4) -> Self {
        let mut summary = Self::default();
        for sel in &list.selectors {
            summary.visit_complex(sel);
        }
        summary
    }

    pub fn any(self) -> bool {
        self.uses_child
            || self.uses_descendant
            || self.uses_next_sibling
            || self.uses_subsequent_sibling
    }

    fn visit_complex(&mut self, sel: &ComplexSelectorV4) {
        for comp in &sel.compounds {
            for simple in &comp.simple_selectors {
                if let SimpleSelectorV4::PseudoClass(pc) = simple {
                    match pc {
                        PseudoClassV4::Has(rels) => {
                            for r in rels {
                                match r.combinator {
                                    CombinatorV4::Child | CombinatorV4::Column => {
                                        self.uses_child = true;
                                    }
                                    CombinatorV4::Descendant => self.uses_descendant = true,
                                    CombinatorV4::NextSibling => self.uses_next_sibling = true,
                                    CombinatorV4::SubsequentSibling => {
                                        self.uses_subsequent_sibling = true;
                                    }
                                }
                            }
                        }
                        PseudoClassV4::Is(l)
                        | PseudoClassV4::Where(l)
                        | PseudoClassV4::Not(l) => {
                            for s in &l.selectors {
                                self.visit_complex(s);
                            }
                        }
                        PseudoClassV4::NthChild(_, Some(l))
                        | PseudoClassV4::NthLastChild(_, Some(l)) => {
                            for s in &l.selectors {
                                self.visit_complex(s);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_plus_b_basics() {
        assert_eq!(AnPlusB::parse("odd").unwrap(), AnPlusB::new(2, 1));
        assert_eq!(AnPlusB::parse("even").unwrap(), AnPlusB::new(2, 0));
        assert_eq!(AnPlusB::parse("-n+3").unwrap().matching_indices(6), vec![1, 2, 3]);
        assert_eq!(AnPlusB::parse("3n + 1").unwrap().matching_indices(10), vec![1, 4, 7, 10]);
        assert!(AnPlusB::parse("2n+1").unwrap().matches_index(5));
        assert!(!AnPlusB::parse("2n+1").unwrap().matches_index(4));
    }

    #[test]
    fn specificity_is_where_not_has_nth_of() {
        let s_is = parse_complex_selector_v4(":is(#hero, .card, div)").unwrap();
        assert_eq!(s_is.specificity(), Specificity::new(1, 0, 0));

        let s_where = parse_complex_selector_v4(":where(#hero, .card, div)").unwrap();
        assert_eq!(s_where.specificity(), Specificity::new(0, 0, 0));

        let s_not = parse_complex_selector_v4("li:not(.disabled, #special)").unwrap();
        assert_eq!(s_not.specificity(), Specificity::new(1, 0, 1));

        let s_has = parse_complex_selector_v4("article:has(> h2.title, #lead)").unwrap();
        assert_eq!(s_has.specificity(), Specificity::new(1, 0, 1));

        let s_nth = parse_complex_selector_v4("li:nth-child(2n+1 of .featured, #top)").unwrap();
        assert_eq!(s_nth.specificity(), Specificity::new(1, 1, 1));
    }
}
