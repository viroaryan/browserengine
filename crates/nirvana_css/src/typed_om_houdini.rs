//! W3C CSS Typed OM Level 1, CSS Properties & Values API Level 1 (`@property`),
//! and CSS Color Module Level 4 & 5 (`color-mix()`, Relative Color Syntax,
//! `contrast-color()`, and OKLCH chroma-reduction gamut mapping).
//!
//! This module provides:
//! 1. **CSS Typed OM Level 1**: Full dimensional type algebra (`CssNumericType`),
//!    unit values and conversions (`CssUnit`, `CssUnitValue`), math expressions
//!    (`CssNumericValue`, `CssMathSum`, `CssMathProduct`, `CssMathMin`, `CssMathMax`,
//!    `CssMathClamp`, `CssMathNegate`, `CssMathInvert`), 2D/3D transforms and 4x4
//!    matrix evaluation/decomposition (`CssTransformComponent`, `CssTransformValue`,
//!    `Matrix4x4`), keyword/unparsed/image/position values (`CssStyleValue`), and
//!    typed property maps (`StylePropertyMap`).
//! 2. **CSS Properties & Values API (`@property`)**: Full syntax string parsing
//!    (`SyntaxDefinition`, `SyntaxComponent`, `SyntaxMultiplier`), strict
//!    computationally-independent `initial-value` validation
//!    (`RegisteredPropertyValidator`), registry and inheritance resolution
//!    (`PropertyRegistry`, `PropertyDefinition`), and smooth typed animation
//!    interpolation (`TypedPropertyInterpolator`).
//! 3. **CSS Color 5**: Exact double-precision conversions across all 14 W3C color
//!    spaces (`Color5Space`, `Color5Value`), premultiplied alpha `color-mix()`
//!    (`ColorMixExpr`), relative color syntax with full `calc()` channel math
//!    (`RelativeColorExpr`), WCAG 2.1 luminance & `contrast-color()`
//!    (`ContrastColorExpr`, `Color5Evaluator`), and CSS Color 4 binary-search OKLCH
//!    chroma-reduction gamut mapping (`GamutMapper`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::f64::consts::PI;
use std::fmt;

// ============================================================================
// Section 1: Error Types & Diagnostics
// ============================================================================

/// Errors produced by CSS Typed OM, `@property` registration/validation, and
/// CSS Color 5 parsing/evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypedOmError {
    /// Dimensional mismatch, incompatible unit conversion, or invalid operand type.
    TypeError(String),
    /// Malformed CSS syntax, invalid `@property` syntax string, or invalid color syntax.
    SyntaxError(String),
    /// Out-of-range value, division by zero, singular matrix, or non-finite result.
    RangeError(String),
    /// Duplicate `@property` registration or attempt to mutate a read-only map.
    InvalidModificationError(String),
    /// Custom property name does not start with `--` or is otherwise invalid.
    InvalidPropertyName(String),
    /// `@property` `initial-value` is not computationally independent (e.g. uses `em` or `var()`).
    ComputationallyDependentInitialValue(String),
    /// Unrecognized CSS unit identifier.
    UnknownUnit(String),
    /// Unrecognized CSS color space identifier.
    UnknownColorSpace(String),
    /// Gamut mapping could not converge or target space does not have bounded gamut.
    GamutMappingFailed(String),
}

impl TypedOmError {
    /// Constructs a `TypeError`.
    pub fn type_error(msg: impl Into<String>) -> Self {
        Self::TypeError(msg.into())
    }

    /// Constructs a `SyntaxError`.
    pub fn syntax_error(msg: impl Into<String>) -> Self {
        Self::SyntaxError(msg.into())
    }

    /// Constructs a `RangeError`.
    pub fn range_error(msg: impl Into<String>) -> Self {
        Self::RangeError(msg.into())
    }

    /// Constructs an `InvalidModificationError`.
    pub fn invalid_modification(msg: impl Into<String>) -> Self {
        Self::InvalidModificationError(msg.into())
    }

    /// Constructs an `InvalidPropertyName`.
    pub fn invalid_property_name(msg: impl Into<String>) -> Self {
        Self::InvalidPropertyName(msg.into())
    }

    /// Constructs a `ComputationallyDependentInitialValue`.
    pub fn computationally_dependent(msg: impl Into<String>) -> Self {
        Self::ComputationallyDependentInitialValue(msg.into())
    }

    /// Constructs an `UnknownUnit`.
    pub fn unknown_unit(unit: impl Into<String>) -> Self {
        Self::UnknownUnit(unit.into())
    }

    /// Constructs an `UnknownColorSpace`.
    pub fn unknown_color_space(space: impl Into<String>) -> Self {
        Self::UnknownColorSpace(space.into())
    }

    /// Constructs a `GamutMappingFailed`.
    pub fn gamut_mapping_failed(msg: impl Into<String>) -> Self {
        Self::GamutMappingFailed(msg.into())
    }

    /// Returns the W3C DOMException / Error name corresponding to this error.
    pub fn error_name(&self) -> &'static str {
        match self {
            Self::TypeError(_) => "TypeError",
            Self::SyntaxError(_) => "SyntaxError",
            Self::RangeError(_) => "RangeError",
            Self::InvalidModificationError(_) => "InvalidModificationError",
            Self::InvalidPropertyName(_) => "SyntaxError",
            Self::ComputationallyDependentInitialValue(_) => "SyntaxError",
            Self::UnknownUnit(_) => "TypeError",
            Self::UnknownColorSpace(_) => "SyntaxError",
            Self::GamutMappingFailed(_) => "RangeError",
        }
    }
}

impl fmt::Display for TypedOmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TypeError(m) => write!(f, "TypeError: {m}"),
            Self::SyntaxError(m) => write!(f, "SyntaxError: {m}"),
            Self::RangeError(m) => write!(f, "RangeError: {m}"),
            Self::InvalidModificationError(m) => write!(f, "InvalidModificationError: {m}"),
            Self::InvalidPropertyName(m) => write!(f, "InvalidPropertyName: {m}"),
            Self::ComputationallyDependentInitialValue(m) => {
                write!(f, "ComputationallyDependentInitialValue: {m}")
            }
            Self::UnknownUnit(u) => write!(f, "UnknownUnit: '{u}'"),
            Self::UnknownColorSpace(s) => write!(f, "UnknownColorSpace: '{s}'"),
            Self::GamutMappingFailed(m) => write!(f, "GamutMappingFailed: {m}"),
        }
    }
}

impl Error for TypedOmError {}

/// Formats a floating-point number cleanly for CSS serialization without
/// trailing `.0` noise or `-0`.
fn format_css_number(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let normalized = if v.abs() < 1e-12 { 0.0 } else { v };
    let rounded = (normalized * 1_000_000.0).round() / 1_000_000.0;
    if (rounded - rounded.trunc()).abs() < 1e-9 {
        format!("{}", rounded as i64)
    } else {
        let s = format!("{rounded:.6}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" || trimmed.is_empty() {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

// ============================================================================
// Section 2: W3C CSS Typed OM Level 1 — Units, Dimensions & Type Algebra
// ============================================================================

/// W3C CSS Typed OM Level 1 base dimensional categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CssBaseType {
    Length,
    Angle,
    Time,
    Frequency,
    Resolution,
    Flex,
    Percent,
}

impl CssBaseType {
    /// Returns the CSS Typed OM dictionary key name for this base type.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Length => "length",
            Self::Angle => "angle",
            Self::Time => "time",
            Self::Frequency => "frequency",
            Self::Resolution => "resolution",
            Self::Flex => "flex",
            Self::Percent => "percent",
        }
    }

    /// Returns the canonical CSS unit for this base type.
    pub fn canonical_unit(self) -> CssUnit {
        match self {
            Self::Length => CssUnit::Px,
            Self::Angle => CssUnit::Deg,
            Self::Time => CssUnit::S,
            Self::Frequency => CssUnit::Hz,
            Self::Resolution => CssUnit::Dppx,
            Self::Flex => CssUnit::Fr,
            Self::Percent => CssUnit::Percent,
        }
    }
}

impl fmt::Display for CssBaseType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Complete set of CSS Values & Units Level 4 unit identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CssUnit {
    // Dimensionless & percentage
    Number,
    Percent,

    // Absolute lengths
    Px,
    Cm,
    Mm,
    Q,
    In,
    Pt,
    Pc,

    // Font-relative lengths
    Em,
    Rem,
    Ex,
    Rex,
    Cap,
    Rcap,
    Ch,
    Rch,
    Ic,
    Ric,
    Lh,
    Rlh,

    // Viewport-relative lengths (default, small, large, dynamic)
    Vw,
    Vh,
    Vi,
    Vb,
    Vmin,
    Vmax,
    Svw,
    Svh,
    Svi,
    Svb,
    Svmin,
    Svmax,
    Lvw,
    Lvh,
    Lvi,
    Lvb,
    Lvmin,
    Lvmax,
    Dvw,
    Dvh,
    Dvi,
    Dvb,
    Dvmin,
    Dvmax,

    // Container query lengths
    Cqw,
    Cqh,
    Cqi,
    Cqb,
    Cqmin,
    Cqmax,

    // Angles
    Deg,
    Rad,
    Grad,
    Turn,

    // Times
    S,
    Ms,

    // Frequencies
    Hz,
    Khz,

    // Resolutions
    Dpi,
    Dpcm,
    Dppx,

    // Grid flex
    Fr,
}

impl CssUnit {
    /// Parses a CSS unit token (case-insensitive per CSS Values & Units).
    /// Also accepts `"number"` and `"percent"` as used in CSS Typed OM JS constructors.
    pub fn parse(raw: &str) -> Result<Self, TypedOmError> {
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "" | "number" => Ok(Self::Number),
            "%" | "percent" => Ok(Self::Percent),
            // Absolute lengths
            "px" => Ok(Self::Px),
            "cm" => Ok(Self::Cm),
            "mm" => Ok(Self::Mm),
            "q" => Ok(Self::Q),
            "in" => Ok(Self::In),
            "pt" => Ok(Self::Pt),
            "pc" => Ok(Self::Pc),
            // Font-relative lengths
            "em" => Ok(Self::Em),
            "rem" => Ok(Self::Rem),
            "ex" => Ok(Self::Ex),
            "rex" => Ok(Self::Rex),
            "cap" => Ok(Self::Cap),
            "rcap" => Ok(Self::Rcap),
            "ch" => Ok(Self::Ch),
            "rch" => Ok(Self::Rch),
            "ic" => Ok(Self::Ic),
            "ric" => Ok(Self::Ric),
            "lh" => Ok(Self::Lh),
            "rlh" => Ok(Self::Rlh),
            // Viewport-relative lengths
            "vw" => Ok(Self::Vw),
            "vh" => Ok(Self::Vh),
            "vi" => Ok(Self::Vi),
            "vb" => Ok(Self::Vb),
            "vmin" => Ok(Self::Vmin),
            "vmax" => Ok(Self::Vmax),
            "svw" => Ok(Self::Svw),
            "svh" => Ok(Self::Svh),
            "svi" => Ok(Self::Svi),
            "svb" => Ok(Self::Svb),
            "svmin" => Ok(Self::Svmin),
            "svmax" => Ok(Self::Svmax),
            "lvw" => Ok(Self::Lvw),
            "lvh" => Ok(Self::Lvh),
            "lvi" => Ok(Self::Lvi),
            "lvb" => Ok(Self::Lvb),
            "lvmin" => Ok(Self::Lvmin),
            "lvmax" => Ok(Self::Lvmax),
            "dvw" => Ok(Self::Dvw),
            "dvh" => Ok(Self::Dvh),
            "dvi" => Ok(Self::Dvi),
            "dvb" => Ok(Self::Dvb),
            "dvmin" => Ok(Self::Dvmin),
            "dvmax" => Ok(Self::Dvmax),
            // Container query lengths
            "cqw" => Ok(Self::Cqw),
            "cqh" => Ok(Self::Cqh),
            "cqi" => Ok(Self::Cqi),
            "cqb" => Ok(Self::Cqb),
            "cqmin" => Ok(Self::Cqmin),
            "cqmax" => Ok(Self::Cqmax),
            // Angles
            "deg" => Ok(Self::Deg),
            "rad" => Ok(Self::Rad),
            "grad" => Ok(Self::Grad),
            "turn" => Ok(Self::Turn),
            // Times
            "s" => Ok(Self::S),
            "ms" => Ok(Self::Ms),
            // Frequencies
            "hz" => Ok(Self::Hz),
            "khz" => Ok(Self::Khz),
            // Resolutions
            "dpi" => Ok(Self::Dpi),
            "dpcm" => Ok(Self::Dpcm),
            "dppx" | "x" => Ok(Self::Dppx),
            // Flex
            "fr" => Ok(Self::Fr),
            _ => Err(TypedOmError::unknown_unit(raw)),
        }
    }

    /// Returns the CSS serialization suffix for this unit (`""` for `Number`, `"%"` for `Percent`).
    pub fn css_suffix(self) -> &'static str {
        match self {
            Self::Number => "",
            Self::Percent => "%",
            Self::Px => "px",
            Self::Cm => "cm",
            Self::Mm => "mm",
            Self::Q => "q",
            Self::In => "in",
            Self::Pt => "pt",
            Self::Pc => "pc",
            Self::Em => "em",
            Self::Rem => "rem",
            Self::Ex => "ex",
            Self::Rex => "rex",
            Self::Cap => "cap",
            Self::Rcap => "rcap",
            Self::Ch => "ch",
            Self::Rch => "rch",
            Self::Ic => "ic",
            Self::Ric => "ric",
            Self::Lh => "lh",
            Self::Rlh => "rlh",
            Self::Vw => "vw",
            Self::Vh => "vh",
            Self::Vi => "vi",
            Self::Vb => "vb",
            Self::Vmin => "vmin",
            Self::Vmax => "vmax",
            Self::Svw => "svw",
            Self::Svh => "svh",
            Self::Svi => "svi",
            Self::Svb => "svb",
            Self::Svmin => "svmin",
            Self::Svmax => "svmax",
            Self::Lvw => "lvw",
            Self::Lvh => "lvh",
            Self::Lvi => "lvi",
            Self::Lvb => "lvb",
            Self::Lvmin => "lvmin",
            Self::Lvmax => "lvmax",
            Self::Dvw => "dvw",
            Self::Dvh => "dvh",
            Self::Dvi => "dvi",
            Self::Dvb => "dvb",
            Self::Dvmin => "dvmin",
            Self::Dvmax => "dvmax",
            Self::Cqw => "cqw",
            Self::Cqh => "cqh",
            Self::Cqi => "cqi",
            Self::Cqb => "cqb",
            Self::Cqmin => "cqmin",
            Self::Cqmax => "cqmax",
            Self::Deg => "deg",
            Self::Rad => "rad",
            Self::Grad => "grad",
            Self::Turn => "turn",
            Self::S => "s",
            Self::Ms => "ms",
            Self::Hz => "hz",
            Self::Khz => "khz",
            Self::Dpi => "dpi",
            Self::Dpcm => "dpcm",
            Self::Dppx => "dppx",
            Self::Fr => "fr",
        }
    }

    /// Returns the Typed OM `CSSUnitValue.unit` string (`"number"`, `"percent"`, `"px"`, etc.).
    pub fn typed_om_name(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::Percent => "percent",
            other => other.css_suffix(),
        }
    }

    /// Returns the dimensional base type for this unit, or `None` for dimensionless `Number`.
    pub fn base_type(self) -> Option<CssBaseType> {
        match self {
            Self::Number => None,
            Self::Percent => Some(CssBaseType::Percent),
            Self::Px
            | Self::Cm
            | Self::Mm
            | Self::Q
            | Self::In
            | Self::Pt
            | Self::Pc
            | Self::Em
            | Self::Rem
            | Self::Ex
            | Self::Rex
            | Self::Cap
            | Self::Rcap
            | Self::Ch
            | Self::Rch
            | Self::Ic
            | Self::Ric
            | Self::Lh
            | Self::Rlh
            | Self::Vw
            | Self::Vh
            | Self::Vi
            | Self::Vb
            | Self::Vmin
            | Self::Vmax
            | Self::Svw
            | Self::Svh
            | Self::Svi
            | Self::Svb
            | Self::Svmin
            | Self::Svmax
            | Self::Lvw
            | Self::Lvh
            | Self::Lvi
            | Self::Lvb
            | Self::Lvmin
            | Self::Lvmax
            | Self::Dvw
            | Self::Dvh
            | Self::Dvi
            | Self::Dvb
            | Self::Dvmin
            | Self::Dvmax
            | Self::Cqw
            | Self::Cqh
            | Self::Cqi
            | Self::Cqb
            | Self::Cqmin
            | Self::Cqmax => Some(CssBaseType::Length),
            Self::Deg | Self::Rad | Self::Grad | Self::Turn => Some(CssBaseType::Angle),
            Self::S | Self::Ms => Some(CssBaseType::Time),
            Self::Hz | Self::Khz => Some(CssBaseType::Frequency),
            Self::Dpi | Self::Dpcm | Self::Dppx => Some(CssBaseType::Resolution),
            Self::Fr => Some(CssBaseType::Flex),
        }
    }

    /// Returns the canonical unit for this unit's dimension, if convertible without layout context.
    pub fn canonical_unit(self) -> Option<Self> {
        match self {
            Self::Number => Some(Self::Number),
            Self::Percent => Some(Self::Percent),
            Self::Px | Self::Cm | Self::Mm | Self::Q | Self::In | Self::Pt | Self::Pc => {
                Some(Self::Px)
            }
            Self::Deg | Self::Rad | Self::Grad | Self::Turn => Some(Self::Deg),
            Self::S | Self::Ms => Some(Self::S),
            Self::Hz | Self::Khz => Some(Self::Hz),
            Self::Dpi | Self::Dpcm | Self::Dppx => Some(Self::Dppx),
            Self::Fr => Some(Self::Fr),
            _ => None,
        }
    }

    /// Returns `true` if this unit is an absolute length (`px`, `cm`, `mm`, `q`, `in`, `pt`, `pc`).
    pub fn is_absolute_length(self) -> bool {
        matches!(
            self,
            Self::Px | Self::Cm | Self::Mm | Self::Q | Self::In | Self::Pt | Self::Pc
        )
    }

    /// Returns `true` if this unit is font-relative (`em`, `rem`, `ex`, `ch`, `lh`, etc.).
    pub fn is_font_relative(self) -> bool {
        matches!(
            self,
            Self::Em
                | Self::Rem
                | Self::Ex
                | Self::Rex
                | Self::Cap
                | Self::Rcap
                | Self::Ch
                | Self::Rch
                | Self::Ic
                | Self::Ric
                | Self::Lh
                | Self::Rlh
        )
    }

    /// Returns `true` if this unit is viewport-relative (`vw`, `vh`, `svw`, `lvh`, `dvw`, etc.).
    pub fn is_viewport_relative(self) -> bool {
        matches!(
            self,
            Self::Vw
                | Self::Vh
                | Self::Vi
                | Self::Vb
                | Self::Vmin
                | Self::Vmax
                | Self::Svw
                | Self::Svh
                | Self::Svi
                | Self::Svb
                | Self::Svmin
                | Self::Svmax
                | Self::Lvw
                | Self::Lvh
                | Self::Lvi
                | Self::Lvb
                | Self::Lvmin
                | Self::Lvmax
                | Self::Dvw
                | Self::Dvh
                | Self::Dvi
                | Self::Dvb
                | Self::Dvmin
                | Self::Dvmax
        )
    }

    /// Returns `true` if this unit is container-query-relative (`cqw`, `cqh`, etc.).
    pub fn is_container_relative(self) -> bool {
        matches!(
            self,
            Self::Cqw | Self::Cqh | Self::Cqi | Self::Cqb | Self::Cqmin | Self::Cqmax
        )
    }

    /// Returns `true` if this unit is computationally independent per CSS Properties & Values Level 1.
    ///
    /// Relative length units (`em`, `rem`, `vw`, `vh`, `cqw`, etc.) are NOT computationally
    /// independent because they depend on element/root font metrics or viewport/container size.
    pub fn is_computationally_independent(self) -> bool {
        !self.is_font_relative() && !self.is_viewport_relative() && !self.is_container_relative()
    }

    /// Returns the multiplicative factor to convert a value in `self` to its canonical unit.
    ///
    /// Canonical units per W3C CSS Values & Units Level 4:
    /// - Absolute lengths -> `px` (`1in = 96px`, `1cm = 96/2.54 px`, `1mm = 96/25.4 px`,
    ///   `1q = 96/101.6 px`, `1pt = 96/72 px`, `1pc = 16px`)
    /// - Angles -> `deg` (`1rad = 180/pi deg`, `1grad = 0.9 deg`, `1turn = 360 deg`)
    /// - Times -> `s` (`1ms = 0.001 s`)
    /// - Frequencies -> `hz` (`1khz = 1000 hz`)
    /// - Resolutions -> `dppx` (`1dpi = 1/96 dppx`, `1dpcm = 2.54/96 dppx`)
    pub fn factor_to_canonical(self) -> Option<f64> {
        match self {
            Self::Number | Self::Percent | Self::Px | Self::Deg | Self::S | Self::Hz | Self::Dppx | Self::Fr => {
                Some(1.0)
            }
            // Absolute lengths -> px
            Self::In => Some(96.0),
            Self::Cm => Some(96.0 / 2.54),
            Self::Mm => Some(96.0 / 25.4),
            Self::Q => Some(96.0 / 101.6),
            Self::Pt => Some(96.0 / 72.0),
            Self::Pc => Some(16.0),
            // Angles -> deg
            Self::Rad => Some(180.0 / PI),
            Self::Grad => Some(0.9),
            Self::Turn => Some(360.0),
            // Times -> s
            Self::Ms => Some(0.001),
            // Frequencies -> hz
            Self::Khz => Some(1000.0),
            // Resolutions -> dppx
            Self::Dpi => Some(1.0 / 96.0),
            Self::Dpcm => Some(2.54 / 96.0),
            // Relative lengths have no fixed canonical factor
            _ => None,
        }
    }

    /// Returns `true` if `self` can be directly converted to `target` without layout context.
    pub fn is_compatible_with(self, target: Self) -> bool {
        if self == target {
            return true;
        }
        match (self.canonical_unit(), target.canonical_unit()) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }

    /// Converts a scalar value from `self` to `target` if they are compatible units.
    pub fn convert_value(self, value: f64, target: Self) -> Result<f64, TypedOmError> {
        if self == target {
            return Ok(value);
        }
        let (Some(c_from), Some(c_to)) = (self.canonical_unit(), target.canonical_unit()) else {
            return Err(TypedOmError::type_error(format!(
                "Cannot convert between '{}' and '{}' without layout context",
                self.typed_om_name(),
                target.typed_om_name()
            )));
        };
        if c_from != c_to {
            return Err(TypedOmError::type_error(format!(
                "Incompatible CSS units: '{}' and '{}'",
                self.typed_om_name(),
                target.typed_om_name()
            )));
        }
        let f_from = self.factor_to_canonical().ok_or_else(|| {
            TypedOmError::type_error(format!("Unit '{}' has no canonical factor", self.typed_om_name()))
        })?;
        let f_to = target.factor_to_canonical().ok_or_else(|| {
            TypedOmError::type_error(format!("Unit '{}' has no canonical factor", target.typed_om_name()))
        })?;
        Ok(value * f_from / f_to)
    }
}

impl fmt::Display for CssUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.typed_om_name())
    }
}

/// W3C CSS Typed OM Level 1 dimensional type map (`CSSNumericType`).
///
/// Tracks integer exponents for the 7 CSS dimensional categories plus an
/// optional `percent_hint` indicating what base type percentages resolve to
/// in mixed expressions (e.g. `calc(10px + 50%)` has `length: 1, percent_hint: Some(Length)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct CssNumericType {
    pub length: i32,
    pub angle: i32,
    pub time: i32,
    pub frequency: i32,
    pub resolution: i32,
    pub flex: i32,
    pub percent: i32,
    pub percent_hint: Option<CssBaseType>,
}

impl CssNumericType {
    /// Returns the dimensionless `<number>` type (all exponents 0, no percent hint).
    pub const fn number() -> Self {
        Self {
            length: 0,
            angle: 0,
            time: 0,
            frequency: 0,
            resolution: 0,
            flex: 0,
            percent: 0,
            percent_hint: None,
        }
    }

    /// Creates a `CssNumericType` with exponent `+1` for a single base type.
    pub const fn from_base_type(base: CssBaseType) -> Self {
        let mut t = Self::number();
        match base {
            CssBaseType::Length => t.length = 1,
            CssBaseType::Angle => t.angle = 1,
            CssBaseType::Time => t.time = 1,
            CssBaseType::Frequency => t.frequency = 1,
            CssBaseType::Resolution => t.resolution = 1,
            CssBaseType::Flex => t.flex = 1,
            CssBaseType::Percent => t.percent = 1,
        }
        t
    }

    /// Creates the `CssNumericType` for a given `CssUnit`.
    pub fn from_unit(unit: CssUnit) -> Self {
        match unit.base_type() {
            Some(base) => Self::from_base_type(base),
            None => Self::number(),
        }
    }

    /// Returns the exponent of `base`.
    pub const fn exponent(self, base: CssBaseType) -> i32 {
        match base {
            CssBaseType::Length => self.length,
            CssBaseType::Angle => self.angle,
            CssBaseType::Time => self.time,
            CssBaseType::Frequency => self.frequency,
            CssBaseType::Resolution => self.resolution,
            CssBaseType::Flex => self.flex,
            CssBaseType::Percent => self.percent,
        }
    }

    /// Sets the exponent of `base`.
    pub fn set_exponent(&mut self, base: CssBaseType, value: i32) {
        match base {
            CssBaseType::Length => self.length = value,
            CssBaseType::Angle => self.angle = value,
            CssBaseType::Time => self.time = value,
            CssBaseType::Frequency => self.frequency = value,
            CssBaseType::Resolution => self.resolution = value,
            CssBaseType::Flex => self.flex = value,
            CssBaseType::Percent => self.percent = value,
        }
    }

    /// Returns `true` if all exponents are zero.
    pub const fn is_all_zero(self) -> bool {
        self.length == 0
            && self.angle == 0
            && self.time == 0
            && self.frequency == 0
            && self.resolution == 0
            && self.flex == 0
            && self.percent == 0
    }

    /// Returns `true` if this type matches `<number>` (all exponents zero, no percent hint).
    pub const fn matches_number(self) -> bool {
        self.is_all_zero() && self.percent_hint.is_none()
    }

    /// Returns `true` if this type matches `<percentage>` (`percent == 1`, all others 0, no hint).
    pub const fn matches_percentage(self) -> bool {
        self.percent == 1
            && self.length == 0
            && self.angle == 0
            && self.time == 0
            && self.frequency == 0
            && self.resolution == 0
            && self.flex == 0
            && self.percent_hint.is_none()
    }

    /// Returns `true` if this type matches `<base>` directly (exponent 1 for `base`, 0 for all others, no hint).
    pub const fn matches_base_type(self, base: CssBaseType) -> bool {
        if self.percent_hint.is_some() {
            return false;
        }
        let target = Self::from_base_type(base);
        self.length == target.length
            && self.angle == target.angle
            && self.time == target.time
            && self.frequency == target.frequency
            && self.resolution == target.resolution
            && self.flex == target.flex
            && self.percent == target.percent
    }

    /// Returns `true` if this type matches `<base-percentage>` (e.g. `<length-percentage>`):
    /// either matches `<base>`, matches `<percentage>`, or has `base == 1` with `percent_hint == Some(base)`.
    pub const fn matches_base_or_percentage(self, base: CssBaseType) -> bool {
        if self.matches_percentage() {
            return true;
        }
        let target = Self::from_base_type(base);
        let exponents_match = self.length == target.length
            && self.angle == target.angle
            && self.time == target.time
            && self.frequency == target.frequency
            && self.resolution == target.resolution
            && self.flex == target.flex
            && self.percent == target.percent;
        if !exponents_match {
            return false;
        }
        match self.percent_hint {
            None => true,
            Some(hint) => matches!(
                (hint, base),
                (CssBaseType::Length, CssBaseType::Length)
                    | (CssBaseType::Angle, CssBaseType::Angle)
                    | (CssBaseType::Time, CssBaseType::Time)
                    | (CssBaseType::Frequency, CssBaseType::Frequency)
                    | (CssBaseType::Resolution, CssBaseType::Resolution)
                    | (CssBaseType::Flex, CssBaseType::Flex)
                    | (CssBaseType::Percent, CssBaseType::Percent)
            ),
        }
    }

    /// Returns the number of non-zero base type exponents.
    pub const fn non_zero_count(self) -> usize {
        (self.length != 0) as usize
            + (self.angle != 0) as usize
            + (self.time != 0) as usize
            + (self.frequency != 0) as usize
            + (self.resolution != 0) as usize
            + (self.flex != 0) as usize
            + (self.percent != 0) as usize
    }

    /// Returns the single non-zero base type if exactly one exponent is non-zero.
    pub const fn single_non_zero_base(self) -> Option<(CssBaseType, i32)> {
        if self.non_zero_count() != 1 {
            return None;
        }
        if self.length != 0 {
            Some((CssBaseType::Length, self.length))
        } else if self.angle != 0 {
            Some((CssBaseType::Angle, self.angle))
        } else if self.time != 0 {
            Some((CssBaseType::Time, self.time))
        } else if self.frequency != 0 {
            Some((CssBaseType::Frequency, self.frequency))
        } else if self.resolution != 0 {
            Some((CssBaseType::Resolution, self.resolution))
        } else if self.flex != 0 {
            Some((CssBaseType::Flex, self.flex))
        } else if self.percent != 0 {
            Some((CssBaseType::Percent, self.percent))
        } else {
            None
        }
    }

    /// W3C CSS Typed OM §4.1.2 "apply the percent hint":
    /// Moves any `percent` exponent into `hint` and records `percent_hint = Some(hint)`.
    pub fn apply_percent_hint(&mut self, hint: CssBaseType) {
        if self.percent != 0 && hint != CssBaseType::Percent {
            let current = self.exponent(hint);
            self.set_exponent(hint, current + self.percent);
            self.percent = 0;
        }
        self.percent_hint = Some(hint);
    }

    /// Returns `true` if the non-hint exponent maps are identical.
    pub const fn same_exponents(self, other: Self) -> bool {
        self.length == other.length
            && self.angle == other.angle
            && self.time == other.time
            && self.frequency == other.frequency
            && self.resolution == other.resolution
            && self.flex == other.flex
            && self.percent == other.percent
    }

    /// W3C CSS Typed OM §4.1.2 "add two types".
    pub fn add_type(self, other: Self) -> Result<Self, TypedOmError> {
        let mut t1 = self;
        let mut t2 = other;

        match (t1.percent_hint, t2.percent_hint) {
            (Some(h1), Some(h2)) if h1 != h2 => {
                return Err(TypedOmError::type_error(format!(
                    "Cannot add numeric types with conflicting percent hints: '{h1}' vs '{h2}'"
                )));
            }
            (Some(h1), None) => {
                t2.apply_percent_hint(h1);
            }
            (None, Some(h2)) => {
                t1.apply_percent_hint(h2);
            }
            _ => {}
        }

        if t1.same_exponents(t2) {
            return Ok(t1);
        }

        // If one has percent != 0 and the other has a single non-percent dimension,
        // apply that dimension as the percent hint to both.
        if (t1.percent != 0 || t2.percent != 0) && t1.percent_hint.is_none() {
            let candidate_hint = Self::infer_percent_hint(t1, t2);
            if let Some(hint) = candidate_hint {
                let mut a = t1;
                let mut b = t2;
                a.apply_percent_hint(hint);
                b.apply_percent_hint(hint);
                if a.same_exponents(b) {
                    return Ok(a);
                }
            }
        }

        Err(TypedOmError::type_error(format!(
            "Cannot add incompatible CSS numeric types: ({self}) and ({other})"
        )))
    }

    fn infer_percent_hint(t1: Self, t2: Self) -> Option<CssBaseType> {
        let all_bases = [
            CssBaseType::Length,
            CssBaseType::Angle,
            CssBaseType::Time,
            CssBaseType::Frequency,
            CssBaseType::Resolution,
            CssBaseType::Flex,
        ];
        all_bases
            .into_iter()
            .find(|&base| t1.exponent(base) != t2.exponent(base))
    }

    /// W3C CSS Typed OM §4.1.2 "multiply two types".
    pub fn multiply(self, other: Self) -> Result<Self, TypedOmError> {
        let mut t1 = self;
        let mut t2 = other;

        match (t1.percent_hint, t2.percent_hint) {
            (Some(h1), Some(h2)) if h1 != h2 => {
                return Err(TypedOmError::type_error(format!(
                    "Cannot multiply numeric types with conflicting percent hints: '{h1}' vs '{h2}'"
                )));
            }
            (Some(h1), None) => {
                t2.apply_percent_hint(h1);
            }
            (None, Some(h2)) => {
                t1.apply_percent_hint(h2);
            }
            _ => {}
        }

        Ok(Self {
            length: t1.length + t2.length,
            angle: t1.angle + t2.angle,
            time: t1.time + t2.time,
            frequency: t1.frequency + t2.frequency,
            resolution: t1.resolution + t2.resolution,
            flex: t1.flex + t2.flex,
            percent: t1.percent + t2.percent,
            percent_hint: t1.percent_hint,
        })
    }

    /// W3C CSS Typed OM §4.1.2 "invert a type" (negates all exponents).
    pub const fn invert(self) -> Self {
        Self {
            length: -self.length,
            angle: -self.angle,
            time: -self.time,
            frequency: -self.frequency,
            resolution: -self.resolution,
            flex: -self.flex,
            percent: -self.percent,
            percent_hint: self.percent_hint,
        }
    }

    /// Divides `self` by `other` (`self * other.invert()`).
    pub fn divide(self, other: Self) -> Result<Self, TypedOmError> {
        self.multiply(other.invert())
    }

    /// Raises `self` to an integer power.
    pub const fn pow(self, exp: i32) -> Self {
        Self {
            length: self.length * exp,
            angle: self.angle * exp,
            time: self.time * exp,
            frequency: self.frequency * exp,
            resolution: self.resolution * exp,
            flex: self.flex * exp,
            percent: self.percent * exp,
            percent_hint: self.percent_hint,
        }
    }

    /// Returns the sum of absolute values of all exponents.
    pub const fn total_degree(self) -> i32 {
        self.length.abs()
            + self.angle.abs()
            + self.time.abs()
            + self.frequency.abs()
            + self.resolution.abs()
            + self.flex.abs()
            + self.percent.abs()
    }
}

impl fmt::Display for CssNumericType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if self.length != 0 {
            parts.push(format!("length: {}", self.length));
        }
        if self.angle != 0 {
            parts.push(format!("angle: {}", self.angle));
        }
        if self.time != 0 {
            parts.push(format!("time: {}", self.time));
        }
        if self.frequency != 0 {
            parts.push(format!("frequency: {}", self.frequency));
        }
        if self.resolution != 0 {
            parts.push(format!("resolution: {}", self.resolution));
        }
        if self.flex != 0 {
            parts.push(format!("flex: {}", self.flex));
        }
        if self.percent != 0 {
            parts.push(format!("percent: {}", self.percent));
        }
        if let Some(hint) = self.percent_hint {
            parts.push(format!("percentHint: {hint}"));
        }
        if parts.is_empty() {
            f.write_str("number")
        } else {
            f.write_str(&parts.join(", "))
        }
    }
}

/// Layout/font/viewport context used to resolve relative CSS units into pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolutionContext {
    pub font_size_px: f64,
    pub root_font_size_px: f64,
    pub line_height_px: f64,
    pub root_line_height_px: f64,
    pub x_height_ratio: f64,
    pub cap_height_ratio: f64,
    pub ch_width_ratio: f64,
    pub ic_width_ratio: f64,
    pub viewport_width_px: f64,
    pub viewport_height_px: f64,
    pub small_viewport_width_px: f64,
    pub small_viewport_height_px: f64,
    pub large_viewport_width_px: f64,
    pub large_viewport_height_px: f64,
    pub dynamic_viewport_width_px: f64,
    pub dynamic_viewport_height_px: f64,
    pub container_width_px: f64,
    pub container_height_px: f64,
    pub percentage_basis_px: Option<f64>,
}

impl Default for ResolutionContext {
    fn default() -> Self {
        Self {
            font_size_px: 16.0,
            root_font_size_px: 16.0,
            line_height_px: 19.2,
            root_line_height_px: 19.2,
            x_height_ratio: 0.5,
            cap_height_ratio: 0.7,
            ch_width_ratio: 0.5,
            ic_width_ratio: 1.0,
            viewport_width_px: 1280.0,
            viewport_height_px: 720.0,
            small_viewport_width_px: 1280.0,
            small_viewport_height_px: 720.0,
            large_viewport_width_px: 1280.0,
            large_viewport_height_px: 720.0,
            dynamic_viewport_width_px: 1280.0,
            dynamic_viewport_height_px: 720.0,
            container_width_px: 1280.0,
            container_height_px: 720.0,
            percentage_basis_px: None,
        }
    }
}

impl ResolutionContext {
    /// Creates a resolution context with specific viewport and font sizes.
    pub fn with_viewport_and_font(viewport_w: f64, viewport_h: f64, font_size: f64) -> Self {
        Self {
            font_size_px: font_size,
            root_font_size_px: font_size,
            line_height_px: font_size * 1.2,
            root_line_height_px: font_size * 1.2,
            viewport_width_px: viewport_w,
            viewport_height_px: viewport_h,
            small_viewport_width_px: viewport_w,
            small_viewport_height_px: viewport_h,
            large_viewport_width_px: viewport_w,
            large_viewport_height_px: viewport_h,
            dynamic_viewport_width_px: viewport_w,
            dynamic_viewport_height_px: viewport_h,
            container_width_px: viewport_w,
            container_height_px: viewport_h,
            ..Self::default()
        }
    }

    /// Resolves any length (or percentage if `percentage_basis_px` is set) to CSS pixels.
    pub fn resolve_length_to_px(&self, value: f64, unit: CssUnit) -> Result<f64, TypedOmError> {
        match unit {
            CssUnit::Px => Ok(value),
            CssUnit::Cm | CssUnit::Mm | CssUnit::Q | CssUnit::In | CssUnit::Pt | CssUnit::Pc => {
                unit.convert_value(value, CssUnit::Px)
            }
            CssUnit::Em => Ok(value * self.font_size_px),
            CssUnit::Rem => Ok(value * self.root_font_size_px),
            CssUnit::Ex => Ok(value * self.font_size_px * self.x_height_ratio),
            CssUnit::Rex => Ok(value * self.root_font_size_px * self.x_height_ratio),
            CssUnit::Cap => Ok(value * self.font_size_px * self.cap_height_ratio),
            CssUnit::Rcap => Ok(value * self.root_font_size_px * self.cap_height_ratio),
            CssUnit::Ch => Ok(value * self.font_size_px * self.ch_width_ratio),
            CssUnit::Rch => Ok(value * self.root_font_size_px * self.ch_width_ratio),
            CssUnit::Ic => Ok(value * self.font_size_px * self.ic_width_ratio),
            CssUnit::Ric => Ok(value * self.root_font_size_px * self.ic_width_ratio),
            CssUnit::Lh => Ok(value * self.line_height_px),
            CssUnit::Rlh => Ok(value * self.root_line_height_px),
            CssUnit::Vw | CssUnit::Vi => Ok(value * self.viewport_width_px / 100.0),
            CssUnit::Vh | CssUnit::Vb => Ok(value * self.viewport_height_px / 100.0),
            CssUnit::Vmin => {
                Ok(value * self.viewport_width_px.min(self.viewport_height_px) / 100.0)
            }
            CssUnit::Vmax => {
                Ok(value * self.viewport_width_px.max(self.viewport_height_px) / 100.0)
            }
            CssUnit::Svw | CssUnit::Svi => Ok(value * self.small_viewport_width_px / 100.0),
            CssUnit::Svh | CssUnit::Svb => Ok(value * self.small_viewport_height_px / 100.0),
            CssUnit::Svmin => {
                Ok(value * self.small_viewport_width_px.min(self.small_viewport_height_px) / 100.0)
            }
            CssUnit::Svmax => {
                Ok(value * self.small_viewport_width_px.max(self.small_viewport_height_px) / 100.0)
            }
            CssUnit::Lvw | CssUnit::Lvi => Ok(value * self.large_viewport_width_px / 100.0),
            CssUnit::Lvh | CssUnit::Lvb => Ok(value * self.large_viewport_height_px / 100.0),
            CssUnit::Lvmin => {
                Ok(value * self.large_viewport_width_px.min(self.large_viewport_height_px) / 100.0)
            }
            CssUnit::Lvmax => {
                Ok(value * self.large_viewport_width_px.max(self.large_viewport_height_px) / 100.0)
            }
            CssUnit::Dvw | CssUnit::Dvi => Ok(value * self.dynamic_viewport_width_px / 100.0),
            CssUnit::Dvh | CssUnit::Dvb => Ok(value * self.dynamic_viewport_height_px / 100.0),
            CssUnit::Dvmin => Ok(
                value * self.dynamic_viewport_width_px.min(self.dynamic_viewport_height_px) / 100.0,
            ),
            CssUnit::Dvmax => Ok(
                value * self.dynamic_viewport_width_px.max(self.dynamic_viewport_height_px) / 100.0,
            ),
            CssUnit::Cqw | CssUnit::Cqi => Ok(value * self.container_width_px / 100.0),
            CssUnit::Cqh | CssUnit::Cqb => Ok(value * self.container_height_px / 100.0),
            CssUnit::Cqmin => {
                Ok(value * self.container_width_px.min(self.container_height_px) / 100.0)
            }
            CssUnit::Cqmax => {
                Ok(value * self.container_width_px.max(self.container_height_px) / 100.0)
            }
            CssUnit::Percent => match self.percentage_basis_px {
                Some(basis) => Ok(value * basis / 100.0),
                None => Err(TypedOmError::type_error(
                    "Cannot resolve percentage to px without a percentage_basis_px",
                )),
            },
            other => Err(TypedOmError::type_error(format!(
                "Unit '{}' is not a length unit",
                other.typed_om_name()
            ))),
        }
    }
}

/// W3C CSS Typed OM Level 1 `CSSUnitValue`: a numeric value paired with a `CssUnit`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CssUnitValue {
    pub value: f64,
    pub unit: CssUnit,
}

impl CssUnitValue {
    /// Creates a new `CssUnitValue`, rejecting non-finite numbers.
    pub fn new(value: f64, unit: CssUnit) -> Result<Self, TypedOmError> {
        if !value.is_finite() {
            return Err(TypedOmError::range_error(
                "CssUnitValue requires a finite floating-point number",
            ));
        }
        Ok(Self { value, unit })
    }

    /// Creates a dimensionless `number` unit value.
    pub const fn number(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Number,
        }
    }

    /// Creates a `percent` unit value.
    pub const fn percent(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Percent,
        }
    }

    /// Creates a `px` unit value.
    pub const fn px(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Px,
        }
    }

    /// Creates an `em` unit value.
    pub const fn em(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Em,
        }
    }

    /// Creates a `rem` unit value.
    pub const fn rem(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Rem,
        }
    }

    /// Creates a `deg` unit value.
    pub const fn deg(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Deg,
        }
    }

    /// Creates a `rad` unit value.
    pub const fn rad(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Rad,
        }
    }

    /// Creates a `grad` unit value.
    pub const fn grad(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Grad,
        }
    }

    /// Creates a `turn` unit value.
    pub const fn turn(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Turn,
        }
    }

    /// Creates a `s` (seconds) unit value.
    pub const fn s(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::S,
        }
    }

    /// Creates an `ms` (milliseconds) unit value.
    pub const fn ms(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Ms,
        }
    }

    /// Creates an `hz` unit value.
    pub const fn hz(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Hz,
        }
    }

    /// Creates a `khz` unit value.
    pub const fn khz(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Khz,
        }
    }

    /// Creates a `dpi` unit value.
    pub const fn dpi(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Dpi,
        }
    }

    /// Creates a `dpcm` unit value.
    pub const fn dpcm(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Dpcm,
        }
    }

    /// Creates a `dppx` unit value.
    pub const fn dppx(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Dppx,
        }
    }

    /// Creates an `fr` unit value.
    pub const fn fr(value: f64) -> Self {
        Self {
            value,
            unit: CssUnit::Fr,
        }
    }

    /// Returns the dimensional `CssNumericType` of this unit value.
    pub fn numeric_type(self) -> CssNumericType {
        CssNumericType::from_unit(self.unit)
    }

    /// Converts this `CssUnitValue` to `target` unit if compatible.
    pub fn to(self, target: CssUnit) -> Result<Self, TypedOmError> {
        let converted = self.unit.convert_value(self.value, target)?;
        Ok(Self {
            value: converted,
            unit: target,
        })
    }

    /// Converts this `CssUnitValue` to its canonical unit (if it has one).
    pub fn to_canonical(self) -> Self {
        match self.unit.canonical_unit() {
            Some(canon) => self.to(canon).unwrap_or(self),
            None => self,
        }
    }

    /// Resolves this unit value to CSS pixels using `ctx` if it is a length or percentage.
    pub fn resolve_to_px(self, ctx: &ResolutionContext) -> Result<f64, TypedOmError> {
        ctx.resolve_length_to_px(self.value, self.unit)
    }

    /// Resolves this unit value to radians if it is an angle.
    pub fn to_radians(self) -> Result<f64, TypedOmError> {
        Ok(self.to(CssUnit::Rad)?.value)
    }

    /// Resolves this unit value to degrees if it is an angle.
    pub fn to_degrees(self) -> Result<f64, TypedOmError> {
        Ok(self.to(CssUnit::Deg)?.value)
    }

    /// Returns `true` if `self` and `other` have the same unit and values within `eps`.
    pub fn approx_eq(self, other: Self, eps: f64) -> bool {
        self.unit == other.unit && (self.value - other.value).abs() <= eps
    }

    /// Parses a single CSS dimension, percentage, or number token (e.g. `"12.5px"`, `"50%"`, `"-3.14"`).
    pub fn parse(input: &str) -> Result<Self, TypedOmError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(TypedOmError::syntax_error("Empty numeric value"));
        }
        let bytes = trimmed.as_bytes();
        let mut idx = 0;
        if idx < bytes.len() && (bytes[idx] == b'+' || bytes[idx] == b'-') {
            idx += 1;
        }
        let mut has_digit = false;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            has_digit = true;
            idx += 1;
        }
        if idx < bytes.len() && bytes[idx] == b'.' {
            idx += 1;
            while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                has_digit = true;
                idx += 1;
            }
        }
        if !has_digit {
            return Err(TypedOmError::syntax_error(format!(
                "Invalid numeric literal: '{trimmed}'"
            )));
        }
        // Optional scientific notation exponent (e.g. 1e-3, 2.5E+2)
        if idx < bytes.len() && (bytes[idx] == b'e' || bytes[idx] == b'E') {
            let save = idx;
            idx += 1;
            if idx < bytes.len() && (bytes[idx] == b'+' || bytes[idx] == b'-') {
                idx += 1;
            }
            let exp_start = idx;
            while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                idx += 1;
            }
            if idx == exp_start {
                // Not an exponent; e.g. "2em" or "1ex"
                idx = save;
            }
        }
        let num_str = &trimmed[..idx];
        let unit_str = &trimmed[idx..];
        let value: f64 = num_str.parse().map_err(|_| {
            TypedOmError::syntax_error(format!("Failed to parse number '{num_str}'"))
        })?;
        let unit = CssUnit::parse(unit_str)?;
        Self::new(value, unit)
    }

    /// Serializes this `CssUnitValue` to canonical CSS text (e.g. `"16px"`, `"50%"`, `"1.5"`).
    pub fn to_css_string(self) -> String {
        format!("{}{}", format_css_number(self.value), self.unit.css_suffix())
    }
}

impl fmt::Display for CssUnitValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_css_string())
    }
}

// ============================================================================
// Section 2B: W3C CSS Typed OM Math Expressions & Algebraic Simplification
// ============================================================================

/// W3C CSS Typed OM Level 1 `CSSNumericValue` hierarchy.
#[derive(Debug, Clone, PartialEq)]
pub enum CssNumericValue {
    Unit(CssUnitValue),
    Sum(CssMathSum),
    Product(CssMathProduct),
    Min(CssMathMin),
    Max(CssMathMax),
    Clamp(CssMathClamp),
    Negate(CssMathNegate),
    Invert(CssMathInvert),
}

/// W3C CSS Typed OM Level 1 `CSSMathSum`: sum of one or more `CssNumericValue`s.
#[derive(Debug, Clone, PartialEq)]
pub struct CssMathSum {
    pub values: Vec<CssNumericValue>,
    pub numeric_type: CssNumericType,
}

impl CssMathSum {
    /// Creates a validated `CssMathSum`, checking dimensional type compatibility per W3C §4.2.
    pub fn new(values: Vec<CssNumericValue>) -> Result<Self, TypedOmError> {
        if values.is_empty() {
            return Err(TypedOmError::syntax_error(
                "CssMathSum requires at least one operand",
            ));
        }
        let mut acc_type = values[0].numeric_type();
        for item in &values[1..] {
            acc_type = acc_type.add_type(item.numeric_type())?;
        }
        Ok(Self {
            values,
            numeric_type: acc_type,
        })
    }
}

/// W3C CSS Typed OM Level 1 `CSSMathProduct`: product of one or more `CssNumericValue`s.
#[derive(Debug, Clone, PartialEq)]
pub struct CssMathProduct {
    pub values: Vec<CssNumericValue>,
    pub numeric_type: CssNumericType,
}

impl CssMathProduct {
    /// Creates a validated `CssMathProduct`, multiplying dimensional types per W3C §4.2.
    pub fn new(values: Vec<CssNumericValue>) -> Result<Self, TypedOmError> {
        if values.is_empty() {
            return Err(TypedOmError::syntax_error(
                "CssMathProduct requires at least one operand",
            ));
        }
        let mut acc_type = values[0].numeric_type();
        for item in &values[1..] {
            acc_type = acc_type.multiply(item.numeric_type())?;
        }
        Ok(Self {
            values,
            numeric_type: acc_type,
        })
    }
}

/// W3C CSS Typed OM Level 1 `CSSMathMin`: minimum of one or more `CssNumericValue`s.
#[derive(Debug, Clone, PartialEq)]
pub struct CssMathMin {
    pub values: Vec<CssNumericValue>,
    pub numeric_type: CssNumericType,
}

impl CssMathMin {
    /// Creates a validated `CssMathMin`.
    pub fn new(values: Vec<CssNumericValue>) -> Result<Self, TypedOmError> {
        if values.is_empty() {
            return Err(TypedOmError::syntax_error(
                "CssMathMin requires at least one operand",
            ));
        }
        let mut acc_type = values[0].numeric_type();
        for item in &values[1..] {
            acc_type = acc_type.add_type(item.numeric_type())?;
        }
        Ok(Self {
            values,
            numeric_type: acc_type,
        })
    }
}

/// W3C CSS Typed OM Level 1 `CSSMathMax`: maximum of one or more `CssNumericValue`s.
#[derive(Debug, Clone, PartialEq)]
pub struct CssMathMax {
    pub values: Vec<CssNumericValue>,
    pub numeric_type: CssNumericType,
}

impl CssMathMax {
    /// Creates a validated `CssMathMax`.
    pub fn new(values: Vec<CssNumericValue>) -> Result<Self, TypedOmError> {
        if values.is_empty() {
            return Err(TypedOmError::syntax_error(
                "CssMathMax requires at least one operand",
            ));
        }
        let mut acc_type = values[0].numeric_type();
        for item in &values[1..] {
            acc_type = acc_type.add_type(item.numeric_type())?;
        }
        Ok(Self {
            values,
            numeric_type: acc_type,
        })
    }
}

/// W3C CSS Typed OM Level 1 `CSSMathClamp`: `clamp(lower, value, upper)`.
#[derive(Debug, Clone, PartialEq)]
pub struct CssMathClamp {
    pub lower: Box<CssNumericValue>,
    pub value: Box<CssNumericValue>,
    pub upper: Box<CssNumericValue>,
    pub numeric_type: CssNumericType,
}

impl CssMathClamp {
    /// Creates a validated `CssMathClamp`.
    pub fn new(
        lower: CssNumericValue,
        value: CssNumericValue,
        upper: CssNumericValue,
    ) -> Result<Self, TypedOmError> {
        let t = lower
            .numeric_type()
            .add_type(value.numeric_type())?
            .add_type(upper.numeric_type())?;
        Ok(Self {
            lower: Box::new(lower),
            value: Box::new(value),
            upper: Box::new(upper),
            numeric_type: t,
        })
    }
}

/// W3C CSS Typed OM Level 1 `CSSMathNegate`: unary negation `-x`.
#[derive(Debug, Clone, PartialEq)]
pub struct CssMathNegate {
    pub value: Box<CssNumericValue>,
}

impl CssMathNegate {
    /// Creates a `CssMathNegate`.
    pub fn new(value: CssNumericValue) -> Self {
        Self {
            value: Box::new(value),
        }
    }

    /// Returns the numeric type (identical to the inner value's type).
    pub fn numeric_type(&self) -> CssNumericType {
        self.value.numeric_type()
    }
}

/// W3C CSS Typed OM Level 1 `CSSMathInvert`: multiplicative inverse `1 / x`.
#[derive(Debug, Clone, PartialEq)]
pub struct CssMathInvert {
    pub value: Box<CssNumericValue>,
    pub numeric_type: CssNumericType,
}

impl CssMathInvert {
    /// Creates a `CssMathInvert`, inverting all dimensional exponents.
    pub fn new(value: CssNumericValue) -> Self {
        let numeric_type = value.numeric_type().invert();
        Self {
            value: Box::new(value),
            numeric_type,
        }
    }
}

/// Canonical term in a W3C CSS Typed OM sum-of-products (`create a sum value`).
#[derive(Debug, Clone, PartialEq)]
pub struct SumValueItem {
    pub value: f64,
    pub units: BTreeMap<String, i32>,
}

impl SumValueItem {
    /// Returns `true` if this term has no unit factors (dimensionless scalar).
    pub fn is_dimensionless(&self) -> bool {
        self.units.is_empty()
    }

    /// Multiplies two `SumValueItem`s by multiplying coefficients and adding unit exponents.
    pub fn multiply(&self, other: &Self) -> Self {
        let mut units = self.units.clone();
        for (unit, exp) in &other.units {
            let entry = units.entry(unit.clone()).or_insert(0);
            *entry += *exp;
            if *entry == 0 {
                units.remove(unit);
            }
        }
        Self {
            value: self.value * other.value,
            units,
        }
    }

    /// Attempts to convert a single-unit (`exp == 1`) or dimensionless `SumValueItem` to `CssUnitValue`.
    pub fn to_unit_value(&self) -> Result<CssUnitValue, TypedOmError> {
        if self.units.is_empty() {
            return CssUnitValue::new(self.value, CssUnit::Number);
        }
        if self.units.len() == 1 {
            let (unit_name, &exp) = self.units.iter().next().expect("len == 1");
            if exp == 1 {
                let unit = CssUnit::parse(unit_name)?;
                return CssUnitValue::new(self.value, unit);
            }
        }
        Err(TypedOmError::type_error(
            "SumValueItem cannot be represented as a single CssUnitValue",
        ))
    }
}

impl CssNumericValue {
    /// Convenience constructor wrapping a `CssUnitValue`.
    pub const fn unit(u: CssUnitValue) -> Self {
        Self::Unit(u)
    }

    /// Returns the dimensional `CssNumericType` of this expression.
    pub fn numeric_type(&self) -> CssNumericType {
        match self {
            Self::Unit(u) => u.numeric_type(),
            Self::Sum(s) => s.numeric_type,
            Self::Product(p) => p.numeric_type,
            Self::Min(m) => m.numeric_type,
            Self::Max(m) => m.numeric_type,
            Self::Clamp(c) => c.numeric_type,
            Self::Negate(n) => n.numeric_type(),
            Self::Invert(i) => i.numeric_type,
        }
    }

    /// Returns `true` if every unit in this expression is computationally independent.
    pub fn is_computationally_independent(&self) -> bool {
        match self {
            Self::Unit(u) => u.unit.is_computationally_independent(),
            Self::Sum(s) => s.values.iter().all(Self::is_computationally_independent),
            Self::Product(p) => p.values.iter().all(Self::is_computationally_independent),
            Self::Min(m) => m.values.iter().all(Self::is_computationally_independent),
            Self::Max(m) => m.values.iter().all(Self::is_computationally_independent),
            Self::Clamp(c) => {
                c.lower.is_computationally_independent()
                    && c.value.is_computationally_independent()
                    && c.upper.is_computationally_independent()
            }
            Self::Negate(n) => n.value.is_computationally_independent(),
            Self::Invert(i) => i.value.is_computationally_independent(),
        }
    }

    /// Adds `other` to `self`, returning a simplified `CssNumericValue`.
    pub fn checked_add(self, other: Self) -> Result<Self, TypedOmError> {
        let sum = CssMathSum::new(vec![self, other])?;
        Ok(Self::Sum(sum).simplify())
    }

    /// Subtracts `other` from `self`, returning a simplified `CssNumericValue`.
    pub fn checked_sub(self, other: Self) -> Result<Self, TypedOmError> {
        let neg = Self::Negate(CssMathNegate::new(other));
        self.checked_add(neg)
    }

    /// Multiplies `self` by `other`, returning a simplified `CssNumericValue`.
    pub fn checked_mul(self, other: Self) -> Result<Self, TypedOmError> {
        let prod = CssMathProduct::new(vec![self, other])?;
        Ok(Self::Product(prod).simplify())
    }

    /// Divides `self` by `other`, returning a simplified `CssNumericValue`.
    pub fn checked_div(self, other: Self) -> Result<Self, TypedOmError> {
        let inv = Self::Invert(CssMathInvert::new(other));
        self.checked_mul(inv)
    }

    /// Negates `self`.
    pub fn negate(self) -> Self {
        Self::Negate(CssMathNegate::new(self)).simplify()
    }

    /// Multiplicatively inverts `self` (`1 / self`).
    pub fn invert(self) -> Self {
        Self::Invert(CssMathInvert::new(self)).simplify()
    }

    /// W3C CSS Typed OM §4.2 "create a sum value": expands algebraic sums and products
    /// into a canonical list of `SumValueItem`s with combined like terms.
    pub fn to_sum_value(&self) -> Result<Vec<SumValueItem>, TypedOmError> {
        match self {
            Self::Unit(u) => {
                let canonical = u.to_canonical();
                let mut units = BTreeMap::new();
                if canonical.unit != CssUnit::Number {
                    units.insert(canonical.unit.typed_om_name().to_string(), 1);
                }
                Ok(vec![SumValueItem {
                    value: canonical.value,
                    units,
                }])
            }
            Self::Negate(n) => {
                let mut items = n.value.to_sum_value()?;
                for item in &mut items {
                    item.value = -item.value;
                }
                Ok(items)
            }
            Self::Invert(inv) => {
                let items = inv.value.to_sum_value()?;
                if items.len() != 1 {
                    return Err(TypedOmError::type_error(
                        "Cannot invert a multi-term CSS sum into a sum value",
                    ));
                }
                let item = &items[0];
                if item.value == 0.0 {
                    return Err(TypedOmError::range_error("Division by zero in CSS invert"));
                }
                let mut units = BTreeMap::new();
                for (u, &e) in &item.units {
                    units.insert(u.clone(), -e);
                }
                Ok(vec![SumValueItem {
                    value: 1.0 / item.value,
                    units,
                }])
            }
            Self::Sum(sum) => {
                let mut combined: Vec<SumValueItem> = Vec::new();
                for child in &sum.values {
                    for term in child.to_sum_value()? {
                        if let Some(existing) = combined.iter_mut().find(|e| e.units == term.units)
                        {
                            existing.value += term.value;
                        } else {
                            combined.push(term);
                        }
                    }
                }
                Ok(combined)
            }
            Self::Product(prod) => {
                let mut acc = vec![SumValueItem {
                    value: 1.0,
                    units: BTreeMap::new(),
                }];
                for child in &prod.values {
                    let rhs_terms = child.to_sum_value()?;
                    let mut next: Vec<SumValueItem> = Vec::new();
                    for a in &acc {
                        for b in &rhs_terms {
                            let multiplied = a.multiply(b);
                            if let Some(existing) =
                                next.iter_mut().find(|e| e.units == multiplied.units)
                            {
                                existing.value += multiplied.value;
                            } else {
                                next.push(multiplied);
                            }
                        }
                    }
                    acc = next;
                }
                Ok(acc)
            }
            Self::Min(_) | Self::Max(_) | Self::Clamp(_) => Err(TypedOmError::type_error(
                "min()/max()/clamp() cannot be expanded into a static sum value without evaluation",
            )),
        }
    }

    /// Simplifies the expression algebraically:
    /// - Flattens nested sums and products
    /// - Combines like-unit and convertible-unit terms in sums
    /// - Folds numeric scalars and unit products
    /// - Eliminates double negation and double inversion
    /// - Folds constant `min()`, `max()`, and `clamp()` when all operands are convertible
    pub fn simplify(self) -> Self {
        match self {
            Self::Unit(u) => Self::Unit(u),
            Self::Negate(n) => {
                let inner = n.value.simplify();
                match inner {
                    Self::Unit(u) => Self::Unit(CssUnitValue {
                        value: -u.value,
                        unit: u.unit,
                    }),
                    Self::Negate(inner_neg) => *inner_neg.value,
                    Self::Sum(sum) => {
                        let negated: Vec<Self> = sum.values.into_iter().map(Self::negate).collect();
                        CssMathSum::new(negated)
                            .map(Self::Sum)
                            .unwrap_or_else(|_| Self::Negate(CssMathNegate::new(inner_placeholder())))
                    }
                    other => Self::Negate(CssMathNegate::new(other)),
                }
            }
            Self::Invert(inv) => {
                let inner = inv.value.simplify();
                match inner {
                    Self::Unit(u) if u.unit == CssUnit::Number && u.value != 0.0 => {
                        Self::Unit(CssUnitValue::number(1.0 / u.value))
                    }
                    Self::Invert(inner_inv) => *inner_inv.value,
                    other => Self::Invert(CssMathInvert::new(other)),
                }
            }
            Self::Sum(sum) => Self::simplify_sum(sum),
            Self::Product(prod) => Self::simplify_product(prod),
            Self::Min(min) => Self::simplify_min_max(min.values, true),
            Self::Max(max) => Self::simplify_min_max(max.values, false),
            Self::Clamp(clamp) => {
                let lo = clamp.lower.simplify();
                let val = clamp.value.simplify();
                let hi = clamp.upper.simplify();
                if let (Self::Unit(u_lo), Self::Unit(u_val), Self::Unit(u_hi)) = (&lo, &val, &hi)
                    && let (Ok(c_lo), Ok(c_hi)) = (u_lo.to(u_val.unit), u_hi.to(u_val.unit))
                {
                    let clamped = u_val.value.min(c_hi.value).max(c_lo.value);
                    return Self::Unit(CssUnitValue {
                        value: clamped,
                        unit: u_val.unit,
                    });
                }
                CssMathClamp::new(lo, val, hi)
                    .map(Self::Clamp)
                    .unwrap_or_else(|_| Self::Unit(CssUnitValue::number(0.0)))
            }
        }
    }

    fn simplify_sum(sum: CssMathSum) -> Self {
        let mut flat: Vec<Self> = Vec::new();
        for item in sum.values {
            let s = item.simplify();
            match s {
                Self::Sum(inner_sum) => flat.extend(inner_sum.values),
                other => flat.push(other),
            }
        }

        // Combine unit terms that share a canonical unit (preserving the first encountered unit).
        let mut units_acc: Vec<CssUnitValue> = Vec::new();
        let mut non_units: Vec<Self> = Vec::new();

        for item in flat {
            match item {
                Self::Unit(u) => {
                    let mut merged = false;
                    for existing in &mut units_acc {
                        if u.unit.is_compatible_with(existing.unit)
                            && let Ok(converted) = u.to(existing.unit)
                        {
                            existing.value += converted.value;
                            merged = true;
                            break;
                        }
                    }
                    if !merged {
                        units_acc.push(u);
                    }
                }
                other => non_units.push(other),
            }
        }

        let mut result: Vec<Self> = units_acc.into_iter().map(Self::Unit).collect();
        result.extend(non_units);

        if result.len() == 1 {
            return result.pop().expect("len == 1");
        }
        CssMathSum::new(result)
            .map(Self::Sum)
            .unwrap_or_else(|_| Self::Unit(CssUnitValue::number(0.0)))
    }

    fn simplify_product(prod: CssMathProduct) -> Self {
        let mut flat: Vec<Self> = Vec::new();
        for item in prod.values {
            let s = item.simplify();
            match s {
                Self::Product(inner) => flat.extend(inner.values),
                other => flat.push(other),
            }
        }

        let mut scalar = 1.0_f64;
        let mut dimensional: Vec<Self> = Vec::new();

        for item in flat {
            match item {
                Self::Unit(u) if u.unit == CssUnit::Number => {
                    scalar *= u.value;
                }
                Self::Invert(inv) => match *inv.value {
                    Self::Unit(u) if u.unit == CssUnit::Number && u.value != 0.0 => {
                        scalar /= u.value;
                    }
                    other => dimensional.push(Self::Invert(CssMathInvert::new(other))),
                },
                other => dimensional.push(other),
            }
        }

        if dimensional.is_empty() {
            return Self::Unit(CssUnitValue::number(scalar));
        }

        // If there is a single Unit in dimensional, fold the scalar directly into it.
        if dimensional.len() == 1 {
            if let Self::Unit(u) = dimensional[0] {
                return Self::Unit(CssUnitValue {
                    value: u.value * scalar,
                    unit: u.unit,
                });
            }
            if (scalar - 1.0).abs() < 1e-12 {
                return dimensional.pop().expect("len == 1");
            }
        }

        // Check if dimensional contains cancelling Unit * Invert(Unit) with compatible units.
        let mut remaining: Vec<Self> = Vec::new();
        for item in dimensional {
            if let Self::Invert(ref inv) = item
                && let Self::Unit(den_u) = *inv.value
                && let Some(pos) = remaining.iter().position(|r| {
                    matches!(r, Self::Unit(num_u) if num_u.unit.is_compatible_with(den_u.unit))
                })
                && let Self::Unit(num_u) = remaining[pos]
                && let Ok(converted_den) = den_u.to(num_u.unit)
                && converted_den.value != 0.0
            {
                remaining.remove(pos);
                scalar *= num_u.value / converted_den.value;
                continue;
            }
            remaining.push(item);
        }

        if remaining.is_empty() {
            return Self::Unit(CssUnitValue::number(scalar));
        }
        if remaining.len() == 1 {
            if let Self::Unit(u) = remaining[0] {
                return Self::Unit(CssUnitValue {
                    value: u.value * scalar,
                    unit: u.unit,
                });
            }
            if (scalar - 1.0).abs() < 1e-12 {
                return remaining.pop().expect("len == 1");
            }
        }

        let mut final_terms = Vec::with_capacity(remaining.len() + 1);
        if (scalar - 1.0).abs() >= 1e-12 {
            final_terms.push(Self::Unit(CssUnitValue::number(scalar)));
        }
        final_terms.extend(remaining);
        if final_terms.len() == 1 {
            return final_terms.pop().expect("len == 1");
        }
        CssMathProduct::new(final_terms)
            .map(Self::Product)
            .unwrap_or_else(|_| Self::Unit(CssUnitValue::number(scalar)))
    }

    fn simplify_min_max(values: Vec<Self>, is_min: bool) -> Self {
        let simplified: Vec<Self> = values.into_iter().map(Self::simplify).collect();
        if simplified.len() == 1 {
            return simplified.into_iter().next().expect("len == 1");
        }
        // If all values are compatible CssUnitValues, fold completely.
        if let Self::Unit(first) = simplified[0] {
            let mut all_compatible = true;
            let mut best = first.value;
            for item in &simplified[1..] {
                if let Self::Unit(u) = item
                    && let Ok(conv) = u.to(first.unit)
                {
                    if is_min {
                        best = best.min(conv.value);
                    } else {
                        best = best.max(conv.value);
                    }
                } else {
                    all_compatible = false;
                    break;
                }
            }
            if all_compatible {
                return Self::Unit(CssUnitValue {
                    value: best,
                    unit: first.unit,
                });
            }
        }
        if is_min {
            CssMathMin::new(simplified)
                .map(Self::Min)
                .unwrap_or_else(|_| Self::Unit(CssUnitValue::number(0.0)))
        } else {
            CssMathMax::new(simplified)
                .map(Self::Max)
                .unwrap_or_else(|_| Self::Unit(CssUnitValue::number(0.0)))
        }
    }

    /// Converts this `CssNumericValue` to a `CssUnitValue` in `target` unit if possible.
    pub fn to(&self, target: CssUnit) -> Result<CssUnitValue, TypedOmError> {
        let simplified = self.clone().simplify();
        if let Self::Unit(u) = simplified {
            return u.to(target);
        }
        let sum_items = simplified.to_sum_value()?;
        if sum_items.len() != 1 {
            return Err(TypedOmError::type_error(format!(
                "Cannot convert multi-term expression to '{}'",
                target.typed_om_name()
            )));
        }
        let uv = sum_items[0].to_unit_value()?;
        uv.to(target)
    }

    /// Evaluates the full `CssNumericValue` expression to a concrete `CssUnitValue`
    /// by resolving relative units against `ctx`.
    pub fn evaluate(&self, ctx: &ResolutionContext) -> Result<CssUnitValue, TypedOmError> {
        match self {
            Self::Unit(u) => {
                if u.unit.is_font_relative()
                    || u.unit.is_viewport_relative()
                    || u.unit.is_container_relative()
                    || (u.unit == CssUnit::Percent && ctx.percentage_basis_px.is_some())
                {
                    let px = u.resolve_to_px(ctx)?;
                    CssUnitValue::new(px, CssUnit::Px)
                } else {
                    Ok(u.to_canonical())
                }
            }
            Self::Negate(n) => {
                let inner = n.value.evaluate(ctx)?;
                CssUnitValue::new(-inner.value, inner.unit)
            }
            Self::Invert(inv) => {
                let inner = inv.value.evaluate(ctx)?;
                if inner.value == 0.0 {
                    return Err(TypedOmError::range_error("Division by zero during evaluation"));
                }
                if inner.unit == CssUnit::Number {
                    CssUnitValue::new(1.0 / inner.value, CssUnit::Number)
                } else {
                    Err(TypedOmError::type_error(format!(
                        "Cannot represent inverse of '{}' as a single CssUnitValue",
                        inner.unit.typed_om_name()
                    )))
                }
            }
            Self::Sum(sum) => {
                let first = sum.values[0].evaluate(ctx)?;
                let mut total = first.value;
                for item in &sum.values[1..] {
                    let ev = item.evaluate(ctx)?;
                    let conv = ev.to(first.unit)?;
                    total += conv.value;
                }
                CssUnitValue::new(total, first.unit)
            }
            Self::Product(prod) => {
                let mut acc_val = 1.0_f64;
                let mut acc_unit = CssUnit::Number;
                for item in &prod.values {
                    if let Self::Invert(inv) = item {
                        let ev = inv.value.evaluate(ctx)?;
                        if ev.value == 0.0 {
                            return Err(TypedOmError::range_error("Division by zero in product"));
                        }
                        if ev.unit == CssUnit::Number {
                            acc_val /= ev.value;
                        } else if acc_unit != CssUnit::Number
                            && ev.unit.is_compatible_with(acc_unit)
                        {
                            let conv = ev.to(acc_unit)?;
                            acc_val /= conv.value;
                            acc_unit = CssUnit::Number;
                        } else {
                            return Err(TypedOmError::type_error(
                                "Product produces compound non-CSS unit",
                            ));
                        }
                    } else {
                        let ev = item.evaluate(ctx)?;
                        if ev.unit == CssUnit::Number {
                            acc_val *= ev.value;
                        } else if acc_unit == CssUnit::Number {
                            acc_val *= ev.value;
                            acc_unit = ev.unit;
                        } else {
                            return Err(TypedOmError::type_error(
                                "Product produces higher-order dimensional unit",
                            ));
                        }
                    }
                }
                CssUnitValue::new(acc_val, acc_unit)
            }
            Self::Min(min) => {
                let first = min.values[0].evaluate(ctx)?;
                let mut best = first.value;
                for item in &min.values[1..] {
                    let ev = item.evaluate(ctx)?.to(first.unit)?;
                    best = best.min(ev.value);
                }
                CssUnitValue::new(best, first.unit)
            }
            Self::Max(max) => {
                let first = max.values[0].evaluate(ctx)?;
                let mut best = first.value;
                for item in &max.values[1..] {
                    let ev = item.evaluate(ctx)?.to(first.unit)?;
                    best = best.max(ev.value);
                }
                CssUnitValue::new(best, first.unit)
            }
            Self::Clamp(clamp) => {
                let lo = clamp.lower.evaluate(ctx)?;
                let val = clamp.value.evaluate(ctx)?.to(lo.unit)?;
                let hi = clamp.upper.evaluate(ctx)?.to(lo.unit)?;
                CssUnitValue::new(val.value.min(hi.value).max(lo.value), lo.unit)
            }
        }
    }

    /// Serializes this `CssNumericValue` to valid CSS syntax (`16px`, `calc(...)`, `min(...)`, etc.).
    pub fn to_css_string(&self) -> String {
        self.serialize_inner(true)
    }

    fn serialize_inner(&self, top_level: bool) -> String {
        match self {
            Self::Unit(u) => u.to_css_string(),
            Self::Sum(sum) => {
                let mut out = String::new();
                for (i, item) in sum.values.iter().enumerate() {
                    if i == 0 {
                        out.push_str(&item.serialize_inner(false));
                    } else if let Self::Negate(neg) = item {
                        out.push_str(" - ");
                        out.push_str(&neg.value.serialize_inner(false));
                    } else if let Self::Unit(u) = item
                        && u.value < 0.0
                    {
                        let pos = CssUnitValue {
                            value: -u.value,
                            unit: u.unit,
                        };
                        out.push_str(" - ");
                        out.push_str(&pos.to_css_string());
                    } else {
                        out.push_str(" + ");
                        out.push_str(&item.serialize_inner(false));
                    }
                }
                if top_level {
                    format!("calc({out})")
                } else {
                    format!("({out})")
                }
            }
            Self::Product(prod) => {
                let mut out = String::new();
                for (i, item) in prod.values.iter().enumerate() {
                    if i == 0 {
                        out.push_str(&item.serialize_inner(false));
                    } else if let Self::Invert(inv) = item {
                        out.push_str(" / ");
                        out.push_str(&inv.value.serialize_inner(false));
                    } else {
                        out.push_str(" * ");
                        out.push_str(&item.serialize_inner(false));
                    }
                }
                if top_level {
                    format!("calc({out})")
                } else {
                    format!("({out})")
                }
            }
            Self::Min(min) => {
                let args: Vec<String> = min.values.iter().map(|v| v.serialize_inner(false)).collect();
                format!("min({})", args.join(", "))
            }
            Self::Max(max) => {
                let args: Vec<String> = max.values.iter().map(|v| v.serialize_inner(false)).collect();
                format!("max({})", args.join(", "))
            }
            Self::Clamp(clamp) => {
                format!(
                    "clamp({}, {}, {})",
                    clamp.lower.serialize_inner(false),
                    clamp.value.serialize_inner(false),
                    clamp.upper.serialize_inner(false)
                )
            }
            Self::Negate(neg) => {
                let inner = neg.value.serialize_inner(false);
                if top_level {
                    format!("calc(-1 * {inner})")
                } else {
                    format!("(-1 * {inner})")
                }
            }
            Self::Invert(inv) => {
                let inner = inv.value.serialize_inner(false);
                if top_level {
                    format!("calc(1 / {inner})")
                } else {
                    format!("(1 / {inner})")
                }
            }
        }
    }

    /// Parses a CSS numeric expression including unit values, `calc()`, `min()`,
    /// `max()`, `clamp()`, parenthesized sub-expressions, and `+`, `-`, `*`, `/`.
    pub fn parse(input: &str) -> Result<Self, TypedOmError> {
        let mut parser = NumericExprParser::new(input);
        let value = parser.parse_entry()?;
        parser.skip_ws();
        if !parser.is_eof() {
            return Err(TypedOmError::syntax_error(format!(
                "Unexpected trailing tokens in numeric expression: '{}'",
                parser.remaining()
            )));
        }
        Ok(value)
    }
}

impl fmt::Display for CssNumericValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_css_string())
    }
}

fn inner_placeholder() -> CssNumericValue {
    CssNumericValue::Unit(CssUnitValue::number(0.0))
}

/// Recursive-descent parser for CSS Typed OM numeric & math expressions.
struct NumericExprParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> NumericExprParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn remaining(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn starts_with_ignore_ascii_case(&self, prefix: &str) -> bool {
        self.remaining()
            .get(..prefix.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
    }

    fn parse_entry(&mut self) -> Result<CssNumericValue, TypedOmError> {
        self.skip_ws();
        if self.starts_with_ignore_ascii_case("calc(") {
            self.pos += 5;
            let expr = self.parse_sum()?;
            self.expect_char(b')')?;
            Ok(expr)
        } else if self.starts_with_ignore_ascii_case("min(") {
            self.pos += 4;
            let args = self.parse_comma_args()?;
            self.expect_char(b')')?;
            Ok(CssNumericValue::Min(CssMathMin::new(args)?))
        } else if self.starts_with_ignore_ascii_case("max(") {
            self.pos += 4;
            let args = self.parse_comma_args()?;
            self.expect_char(b')')?;
            Ok(CssNumericValue::Max(CssMathMax::new(args)?))
        } else if self.starts_with_ignore_ascii_case("clamp(") {
            self.pos += 6;
            let mut args = self.parse_comma_args()?;
            self.expect_char(b')')?;
            if args.len() != 3 {
                return Err(TypedOmError::syntax_error(format!(
                    "clamp() requires exactly 3 arguments, got {}",
                    args.len()
                )));
            }
            let upper = args.pop().expect("len == 3");
            let val = args.pop().expect("len == 2");
            let lower = args.pop().expect("len == 1");
            Ok(CssNumericValue::Clamp(CssMathClamp::new(lower, val, upper)?))
        } else {
            self.parse_atom_unit()
        }
    }

    fn parse_comma_args(&mut self) -> Result<Vec<CssNumericValue>, TypedOmError> {
        let mut args = Vec::new();
        loop {
            self.skip_ws();
            args.push(self.parse_sum()?);
            self.skip_ws();
            if self.peek() == Some(b',') {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(args)
    }

    fn parse_sum(&mut self) -> Result<CssNumericValue, TypedOmError> {
        let mut terms = vec![self.parse_product()?];
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    terms.push(self.parse_product()?);
                }
                Some(b'-') => {
                    self.pos += 1;
                    let rhs = self.parse_product()?;
                    terms.push(CssNumericValue::Negate(CssMathNegate::new(rhs)));
                }
                _ => break,
            }
        }
        if terms.len() == 1 {
            Ok(terms.pop().expect("len == 1"))
        } else {
            Ok(CssNumericValue::Sum(CssMathSum::new(terms)?))
        }
    }

    fn parse_product(&mut self) -> Result<CssNumericValue, TypedOmError> {
        let mut factors = vec![self.parse_unary()?];
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    factors.push(self.parse_unary()?);
                }
                Some(b'/') => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    factors.push(CssNumericValue::Invert(CssMathInvert::new(rhs)));
                }
                _ => break,
            }
        }
        if factors.len() == 1 {
            Ok(factors.pop().expect("len == 1"))
        } else {
            Ok(CssNumericValue::Product(CssMathProduct::new(factors)?))
        }
    }

    fn parse_unary(&mut self) -> Result<CssNumericValue, TypedOmError> {
        self.skip_ws();
        if self.peek() == Some(b'(') {
            self.pos += 1;
            let inner = self.parse_sum()?;
            self.expect_char(b')')?;
            return Ok(inner);
        }
        if self.starts_with_ignore_ascii_case("calc(")
            || self.starts_with_ignore_ascii_case("min(")
            || self.starts_with_ignore_ascii_case("max(")
            || self.starts_with_ignore_ascii_case("clamp(")
        {
            return self.parse_entry();
        }
        // Handle unary '-' before parenthesized or function expressions
        if self.peek() == Some(b'-') {
            let next = self.src.as_bytes().get(self.pos + 1).copied();
            if matches!(next, Some(b'(') | Some(b'a'..=b'z') | Some(b'A'..=b'Z')) {
                self.pos += 1;
                let inner = self.parse_unary()?;
                return Ok(CssNumericValue::Negate(CssMathNegate::new(inner)));
            }
        }
        if self.peek() == Some(b'+') {
            let next = self.src.as_bytes().get(self.pos + 1).copied();
            if matches!(next, Some(b'(') | Some(b'a'..=b'z') | Some(b'A'..=b'Z')) {
                self.pos += 1;
                return self.parse_unary();
            }
        }
        self.parse_atom_unit()
    }

    fn parse_atom_unit(&mut self) -> Result<CssNumericValue, TypedOmError> {
        self.skip_ws();
        let start = self.pos;
        let bytes = self.src.as_bytes();
        if self.pos < bytes.len() && (bytes[self.pos] == b'+' || bytes[self.pos] == b'-') {
            self.pos += 1;
        }
        let mut has_digit = false;
        while self.pos < bytes.len() && bytes[self.pos].is_ascii_digit() {
            has_digit = true;
            self.pos += 1;
        }
        if self.pos < bytes.len() && bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < bytes.len() && bytes[self.pos].is_ascii_digit() {
                has_digit = true;
                self.pos += 1;
            }
        }
        if !has_digit {
            // Check CSS Math constants pi / e
            let rem = &self.src[start..];
            if rem.len() >= 2
                && rem.as_bytes()[..2].eq_ignore_ascii_case(b"pi")
                && !rem.as_bytes().get(2).is_some_and(u8::is_ascii_alphanumeric)
            {
                self.pos = start + 2;
                return Ok(CssNumericValue::Unit(CssUnitValue::number(PI)));
            }
            if (rem.starts_with('e') || rem.starts_with('E'))
                && !rem.as_bytes().get(1).is_some_and(u8::is_ascii_alphanumeric)
            {
                self.pos = start + 1;
                return Ok(CssNumericValue::Unit(CssUnitValue::number(
                    std::f64::consts::E,
                )));
            }
            return Err(TypedOmError::syntax_error(format!(
                "Expected numeric literal near '{}'",
                &self.src[start..]
            )));
        }
        // Optional scientific exponent
        if self.pos < bytes.len() && (bytes[self.pos] == b'e' || bytes[self.pos] == b'E') {
            let save = self.pos;
            self.pos += 1;
            if self.pos < bytes.len() && (bytes[self.pos] == b'+' || bytes[self.pos] == b'-') {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while self.pos < bytes.len() && bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if self.pos == exp_start {
                self.pos = save;
            }
        }
        // Unit suffix: `%` or ASCII letters
        if self.pos < bytes.len() && bytes[self.pos] == b'%' {
            self.pos += 1;
        } else {
            while self.pos < bytes.len() && bytes[self.pos].is_ascii_alphabetic() {
                self.pos += 1;
            }
        }
        let token = &self.src[start..self.pos];
        let uv = CssUnitValue::parse(token)?;
        Ok(CssNumericValue::Unit(uv))
    }

    fn expect_char(&mut self, expected: u8) -> Result<(), TypedOmError> {
        self.skip_ws();
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(TypedOmError::syntax_error(format!(
                "Expected '{}' near '{}'",
                expected as char,
                self.remaining()
            )))
        }
    }
}

// ============================================================================
// Section 3: W3C CSS Typed OM Transforms, 4x4 Matrices & StylePropertyMap
// ============================================================================

/// Unit quaternion used for CSS Transforms Level 2 3D matrix decomposition and SLERP.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quaternion {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Quaternion {
    /// Identity quaternion (no rotation).
    pub const fn identity() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        }
    }

    /// Creates a unit quaternion from a rotation axis and angle in radians.
    pub fn from_axis_angle(ax: f64, ay: f64, az: f64, angle_rad: f64) -> Self {
        let len = (ax * ax + ay * ay + az * az).sqrt();
        if len < 1e-12 {
            return Self::identity();
        }
        let half = angle_rad * 0.5;
        let s = half.sin() / len;
        Self {
            x: ax * s,
            y: ay * s,
            z: az * s,
            w: half.cos(),
        }
    }

    /// Normalizes the quaternion to unit length.
    pub fn normalize(self) -> Self {
        let len = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if len < 1e-12 {
            return Self::identity();
        }
        Self {
            x: self.x / len,
            y: self.y / len,
            z: self.z / len,
            w: self.w / len,
        }
    }

    /// Dot product of two quaternions.
    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y + self.z * other.z + self.w * other.w
    }

    /// Spherical linear interpolation (SLERP) per W3C CSS Transforms Level 2 §2.3.
    pub fn slerp(self, other: Self, t: f64) -> Self {
        let qa = self.normalize();
        let mut qb = other.normalize();
        let mut product = qa.dot(qb);
        if product < 0.0 {
            product = -product;
            qb = Self {
                x: -qb.x,
                y: -qb.y,
                z: -qb.z,
                w: -qb.w,
            };
        }
        product = product.clamp(-1.0, 1.0);
        if (1.0 - product).abs() < 1e-7 {
            return Self {
                x: qa.x + (qb.x - qa.x) * t,
                y: qa.y + (qb.y - qa.y) * t,
                z: qa.z + (qb.z - qa.z) * t,
                w: qa.w + (qb.w - qa.w) * t,
            }
            .normalize();
        }
        let theta = product.acos();
        let sin_theta = theta.sin();
        let w1 = ((1.0 - t) * theta).sin() / sin_theta;
        let w2 = (t * theta).sin() / sin_theta;
        Self {
            x: qa.x * w1 + qb.x * w2,
            y: qa.y * w1 + qb.y * w2,
            z: qa.z * w1 + qb.z * w2,
            w: qa.w * w1 + qb.w * w2,
        }
        .normalize()
    }

    /// Converts this quaternion into a column-major 4x4 rotation matrix.
    pub fn to_matrix4x4(self) -> Matrix4x4 {
        let q = self.normalize();
        let xx = q.x * q.x;
        let yy = q.y * q.y;
        let zz = q.z * q.z;
        let xy = q.x * q.y;
        let xz = q.x * q.z;
        let yz = q.y * q.z;
        let wx = q.w * q.x;
        let wy = q.w * q.y;
        let wz = q.w * q.z;

        Matrix4x4 {
            m: [
                1.0 - 2.0 * (yy + zz),
                2.0 * (xy + wz),
                2.0 * (xz - wy),
                0.0,
                2.0 * (xy - wz),
                1.0 - 2.0 * (xx + zz),
                2.0 * (yz + wx),
                0.0,
                2.0 * (xz + wy),
                2.0 * (yz - wx),
                1.0 - 2.0 * (xx + yy),
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
            ],
        }
    }
}

/// Column-major 4x4 transformation matrix (`m[col * 4 + row]`), matching
/// W3C `DOMMatrix` / CSS Transforms Level 2 layout:
/// ```text
/// [ m[0]  m[4]  m[8]   m[12] ]
/// [ m[1]  m[5]  m[9]   m[13] ]
/// [ m[2]  m[6]  m[10]  m[14] ]
/// [ m[3]  m[7]  m[11]  m[15] ]
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix4x4 {
    pub m: [f64; 16],
}

impl Default for Matrix4x4 {
    fn default() -> Self {
        Self::identity()
    }
}

impl Matrix4x4 {
    /// 4x4 identity matrix.
    pub const fn identity() -> Self {
        Self {
            m: [
                1.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
                0.0, 0.0, 0.0, 1.0,
            ],
        }
    }

    /// Constructs a 2D affine matrix from CSS `matrix(a, b, c, d, e, f)`.
    pub const fn from_2d(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Self {
            m: [
                a,   b,   0.0, 0.0,
                c,   d,   0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
                e,   f,   0.0, 1.0,
            ],
        }
    }

    /// Constructs a 4x4 matrix from 16 column-major entries (`matrix3d(...)`).
    pub const fn from_cols(m: [f64; 16]) -> Self {
        Self { m }
    }

    /// Gets entry at `(row, col)` (0-indexed).
    #[inline]
    pub const fn get(&self, row: usize, col: usize) -> f64 {
        self.m[col * 4 + row]
    }

    /// Sets entry at `(row, col)` (0-indexed).
    #[inline]
    pub fn set(&mut self, row: usize, col: usize, value: f64) {
        self.m[col * 4 + row] = value;
    }

    /// Returns `true` if this matrix represents a pure 2D affine transformation.
    pub fn is_2d(&self) -> bool {
        const EPS: f64 = 1e-12;
        self.m[2].abs() < EPS
            && self.m[3].abs() < EPS
            && self.m[6].abs() < EPS
            && self.m[7].abs() < EPS
            && self.m[8].abs() < EPS
            && self.m[9].abs() < EPS
            && (self.m[10] - 1.0).abs() < EPS
            && self.m[11].abs() < EPS
            && self.m[14].abs() < EPS
            && (self.m[15] - 1.0).abs() < EPS
    }

    /// Returns `true` if this matrix is within `eps` of the identity matrix.
    pub fn is_identity(&self, eps: f64) -> bool {
        let id = Self::identity();
        self.approx_eq(&id, eps)
    }

    /// Returns `true` if every element of `self` is within `eps` of `other`.
    pub fn approx_eq(&self, other: &Self, eps: f64) -> bool {
        self.m
            .iter()
            .zip(other.m.iter())
            .all(|(a, b)| (a - b).abs() <= eps)
    }

    /// Translation matrix `translate3d(tx, ty, tz)`.
    pub const fn translation(tx: f64, ty: f64, tz: f64) -> Self {
        Self {
            m: [
                1.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
                tx,  ty,  tz,  1.0,
            ],
        }
    }

    /// Scale matrix `scale3d(sx, sy, sz)`.
    pub const fn scaling(sx: f64, sy: f64, sz: f64) -> Self {
        Self {
            m: [
                sx,  0.0, 0.0, 0.0,
                0.0, sy,  0.0, 0.0,
                0.0, 0.0, sz,  0.0,
                0.0, 0.0, 0.0, 1.0,
            ],
        }
    }

    /// 2D rotation matrix around Z axis by `angle_rad`.
    pub fn rotation_z(angle_rad: f64) -> Self {
        let (s, c) = angle_rad.sin_cos();
        Self::from_2d(c, s, -s, c, 0.0, 0.0)
    }

    /// 3D axis-angle rotation matrix (`rotate3d(x, y, z, angle_rad)`) per W3C CSS Transforms L2.
    pub fn rotation_3d(x: f64, y: f64, z: f64, angle_rad: f64) -> Self {
        Quaternion::from_axis_angle(x, y, z, angle_rad).to_matrix4x4()
    }

    /// 2D skew matrix `skew(ax_rad, ay_rad)`.
    pub fn skew(ax_rad: f64, ay_rad: f64) -> Self {
        Self::from_2d(1.0, ay_rad.tan(), ax_rad.tan(), 1.0, 0.0, 0.0)
    }

    /// Perspective matrix `perspective(d)`.
    pub fn perspective(d: f64) -> Result<Self, TypedOmError> {
        if d <= 0.0 || !d.is_finite() {
            return Err(TypedOmError::range_error(
                "perspective() distance must be a positive finite length",
            ));
        }
        let mut mat = Self::identity();
        mat.set(3, 2, -1.0 / d);
        Ok(mat)
    }

    /// Multiplies `self * rhs` (standard column-major 4x4 matrix product).
    pub fn multiply(&self, rhs: &Self) -> Self {
        let mut out = [0.0_f64; 16];
        for col in 0..4 {
            for row in 0..4 {
                let mut sum = 0.0;
                for k in 0..4 {
                    sum += self.get(row, k) * rhs.get(k, col);
                }
                out[col * 4 + row] = sum;
            }
        }
        Self { m: out }
    }

    /// Transposes the 4x4 matrix.
    pub fn transpose(&self) -> Self {
        let mut out = [0.0_f64; 16];
        for col in 0..4 {
            for row in 0..4 {
                out[row * 4 + col] = self.get(row, col);
            }
        }
        Self { m: out }
    }

    /// Computes the determinant of this 4x4 matrix via 2x2 sub-determinants.
    pub fn determinant(&self) -> f64 {
        let m = &self.m;
        let s0 = m[0] * m[5] - m[4] * m[1];
        let s1 = m[0] * m[9] - m[8] * m[1];
        let s2 = m[0] * m[13] - m[12] * m[1];
        let s3 = m[4] * m[9] - m[8] * m[5];
        let s4 = m[4] * m[13] - m[12] * m[5];
        let s5 = m[8] * m[13] - m[12] * m[9];

        let c5 = m[10] * m[15] - m[14] * m[11];
        let c4 = m[6] * m[15] - m[14] * m[7];
        let c3 = m[6] * m[11] - m[10] * m[7];
        let c2 = m[2] * m[15] - m[14] * m[3];
        let c1 = m[2] * m[11] - m[10] * m[3];
        let c0 = m[2] * m[7] - m[6] * m[3];

        s0 * c5 - s1 * c4 + s2 * c3 + s3 * c2 - s4 * c1 + s5 * c0
    }

    /// Computes the exact 4x4 matrix inverse, or returns `RangeError` if singular.
    pub fn inverse(&self) -> Result<Self, TypedOmError> {
        let m = &self.m;
        let s0 = m[0] * m[5] - m[4] * m[1];
        let s1 = m[0] * m[9] - m[8] * m[1];
        let s2 = m[0] * m[13] - m[12] * m[1];
        let s3 = m[4] * m[9] - m[8] * m[5];
        let s4 = m[4] * m[13] - m[12] * m[5];
        let s5 = m[8] * m[13] - m[12] * m[9];

        let c5 = m[10] * m[15] - m[14] * m[11];
        let c4 = m[6] * m[15] - m[14] * m[7];
        let c3 = m[6] * m[11] - m[10] * m[7];
        let c2 = m[2] * m[15] - m[14] * m[3];
        let c1 = m[2] * m[11] - m[10] * m[3];
        let c0 = m[2] * m[7] - m[6] * m[3];

        let det = s0 * c5 - s1 * c4 + s2 * c3 + s3 * c2 - s4 * c1 + s5 * c0;
        if det.abs() < 1e-14 {
            return Err(TypedOmError::range_error(
                "Matrix4x4 is singular and cannot be inverted",
            ));
        }
        let inv_det = 1.0 / det;
        Ok(Self {
            m: [
                (m[5] * c5 - m[9] * c4 + m[13] * c3) * inv_det,
                (-m[1] * c5 + m[9] * c2 - m[13] * c1) * inv_det,
                (m[1] * c4 - m[5] * c2 + m[13] * c0) * inv_det,
                (-m[1] * c3 + m[5] * c1 - m[9] * c0) * inv_det,
                (-m[4] * c5 + m[8] * c4 - m[12] * c3) * inv_det,
                (m[0] * c5 - m[8] * c2 + m[12] * c1) * inv_det,
                (-m[0] * c4 + m[4] * c2 - m[12] * c0) * inv_det,
                (m[0] * c3 - m[4] * c1 + m[8] * c0) * inv_det,
                (m[7] * s5 - m[11] * s4 + m[15] * s3) * inv_det,
                (-m[3] * s5 + m[11] * s2 - m[15] * s1) * inv_det,
                (m[3] * s4 - m[7] * s2 + m[15] * s0) * inv_det,
                (-m[3] * s3 + m[7] * s1 - m[11] * s0) * inv_det,
                (-m[6] * s5 + m[10] * s4 - m[14] * s3) * inv_det,
                (m[2] * s5 - m[10] * s2 + m[14] * s1) * inv_det,
                (-m[2] * s4 + m[6] * s2 - m[14] * s0) * inv_det,
                (m[2] * s3 - m[6] * s1 + m[10] * s0) * inv_det,
            ],
        })
    }

    /// Transforms a 4D homogeneous vector `[x, y, z, w]`.
    pub fn transform_vec4(&self, v: [f64; 4]) -> [f64; 4] {
        [
            self.m[0] * v[0] + self.m[4] * v[1] + self.m[8] * v[2] + self.m[12] * v[3],
            self.m[1] * v[0] + self.m[5] * v[1] + self.m[9] * v[2] + self.m[13] * v[3],
            self.m[2] * v[0] + self.m[6] * v[1] + self.m[10] * v[2] + self.m[14] * v[3],
            self.m[3] * v[0] + self.m[7] * v[1] + self.m[11] * v[2] + self.m[15] * v[3],
        ]
    }

    /// Transforms a 2D point `(x, y)` (with perspective division if `w != 1`).
    pub fn transform_point_2d(&self, x: f64, y: f64) -> (f64, f64) {
        let out = self.transform_vec4([x, y, 0.0, 1.0]);
        if (out[3] - 1.0).abs() > 1e-12 && out[3].abs() > 1e-12 {
            (out[0] / out[3], out[1] / out[3])
        } else {
            (out[0], out[1])
        }
    }

    /// Transforms a 3D point `(x, y, z)` (with perspective division if `w != 1`).
    pub fn transform_point_3d(&self, x: f64, y: f64, z: f64) -> (f64, f64, f64) {
        let out = self.transform_vec4([x, y, z, 1.0]);
        if (out[3] - 1.0).abs() > 1e-12 && out[3].abs() > 1e-12 {
            (out[0] / out[3], out[1] / out[3], out[2] / out[3])
        } else {
            (out[0], out[1], out[2])
        }
    }

    /// Decomposes a 2D affine matrix per W3C CSS Transforms Level 1 §20.
    pub fn decompose_2d(&self) -> Result<DecomposedTransform2D, TypedOmError> {
        let mut r0 = [self.m[0], self.m[1]];
        let mut r1 = [self.m[4], self.m[5]];
        let det = r0[0] * r1[1] - r0[1] * r1[0];
        if det.abs() < 1e-14 {
            return Err(TypedOmError::range_error(
                "Singular 2D transform matrix cannot be decomposed",
            ));
        }
        let mut scale_x = (r0[0] * r0[0] + r0[1] * r0[1]).sqrt();
        if scale_x > 1e-12 {
            r0[0] /= scale_x;
            r0[1] /= scale_x;
        }
        let mut skew_xy = r0[0] * r1[0] + r0[1] * r1[1];
        r1[0] -= r0[0] * skew_xy;
        r1[1] -= r0[1] * skew_xy;

        let mut scale_y = (r1[0] * r1[0] + r1[1] * r1[1]).sqrt();
        if scale_y > 1e-12 {
            r1[0] /= scale_y;
            r1[1] /= scale_y;
            skew_xy /= scale_y;
        }

        if r0[0] * r1[1] < r0[1] * r1[0] {
            scale_x = -scale_x;
            r0[0] = -r0[0];
            r0[1] = -r0[1];
        }

        let angle_rad = r0[1].atan2(r0[0]);
        if scale_x < 0.0 && scale_y < 0.0 {
            scale_x = -scale_x;
            scale_y = -scale_y;
        }

        Ok(DecomposedTransform2D {
            translate: [self.m[12], self.m[13]],
            scale: [scale_x, scale_y],
            skew_xy,
            angle_rad,
        })
    }

    /// Decomposes a 3D matrix per W3C CSS Transforms Level 2 §2.3.
    pub fn decompose_3d(&self) -> Result<DecomposedTransform3D, TypedOmError> {
        if self.m[15].abs() < 1e-14 {
            return Err(TypedOmError::range_error(
                "Matrix4x4 has zero m[15] and cannot be decomposed",
            ));
        }
        let mut norm = *self;
        for v in &mut norm.m {
            *v /= self.m[15];
        }

        // Compute perspective vector
        let mut persp_mat = norm;
        persp_mat.set(3, 0, 0.0);
        persp_mat.set(3, 1, 0.0);
        persp_mat.set(3, 2, 0.0);
        persp_mat.set(3, 3, 1.0);
        if persp_mat.determinant().abs() < 1e-14 {
            return Err(TypedOmError::range_error(
                "Singular 3D transform matrix cannot be decomposed",
            ));
        }

        let perspective = if norm.get(3, 0).abs() > 1e-12
            || norm.get(3, 1).abs() > 1e-12
            || norm.get(3, 2).abs() > 1e-12
        {
            let rhs = [norm.get(3, 0), norm.get(3, 1), norm.get(3, 2), norm.get(3, 3)];
            let inv_t = persp_mat.inverse()?.transpose();
            inv_t.transform_vec4(rhs)
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };

        let translate = [norm.m[12], norm.m[13], norm.m[14]];

        // Extract upper-left 3x3 columns
        let mut c0 = [norm.m[0], norm.m[1], norm.m[2]];
        let mut c1 = [norm.m[4], norm.m[5], norm.m[6]];
        let mut c2 = [norm.m[8], norm.m[9], norm.m[10]];

        let scale_x = vec3_len(c0);
        c0 = vec3_scale(c0, 1.0 / scale_x.max(1e-14));

        let mut skew_xy = vec3_dot(c0, c1);
        c1 = vec3_combine(c1, 1.0, c0, -skew_xy);

        let scale_y = vec3_len(c1);
        c1 = vec3_scale(c1, 1.0 / scale_y.max(1e-14));
        skew_xy /= scale_y.max(1e-14);

        let mut skew_xz = vec3_dot(c0, c2);
        c2 = vec3_combine(c2, 1.0, c0, -skew_xz);
        let mut skew_yz = vec3_dot(c1, c2);
        c2 = vec3_combine(c2, 1.0, c1, -skew_yz);

        let scale_z = vec3_len(c2);
        c2 = vec3_scale(c2, 1.0 / scale_z.max(1e-14));
        skew_xz /= scale_z.max(1e-14);
        skew_yz /= scale_z.max(1e-14);

        let mut scale = [scale_x, scale_y, scale_z];
        let pdum3 = vec3_cross(c1, c2);
        if vec3_dot(c0, pdum3) < 0.0 {
            scale[0] = -scale[0];
            scale[1] = -scale[1];
            scale[2] = -scale[2];
            c0 = vec3_scale(c0, -1.0);
            c1 = vec3_scale(c1, -1.0);
            c2 = vec3_scale(c2, -1.0);
        }

        // Convert orthogonal 3x3 [c0, c1, c2] to unit quaternion
        let trace = c0[0] + c1[1] + c2[2];
        let quaternion = if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            Quaternion {
                w: 0.25 * s,
                x: (c1[2] - c2[1]) / s,
                y: (c2[0] - c0[2]) / s,
                z: (c0[1] - c1[0]) / s,
            }
        } else if c0[0] > c1[1] && c0[0] > c2[2] {
            let s = (1.0 + c0[0] - c1[1] - c2[2]).sqrt() * 2.0;
            Quaternion {
                w: (c1[2] - c2[1]) / s,
                x: 0.25 * s,
                y: (c1[0] + c0[1]) / s,
                z: (c2[0] + c0[2]) / s,
            }
        } else if c1[1] > c2[2] {
            let s = (1.0 + c1[1] - c0[0] - c2[2]).sqrt() * 2.0;
            Quaternion {
                w: (c2[0] - c0[2]) / s,
                x: (c1[0] + c0[1]) / s,
                y: 0.25 * s,
                z: (c2[1] + c1[2]) / s,
            }
        } else {
            let s = (1.0 + c2[2] - c0[0] - c1[1]).sqrt() * 2.0;
            Quaternion {
                w: (c0[1] - c1[0]) / s,
                x: (c2[0] + c0[2]) / s,
                y: (c2[1] + c1[2]) / s,
                z: 0.25 * s,
            }
        }
        .normalize();

        Ok(DecomposedTransform3D {
            translate,
            scale,
            skew: [skew_xy, skew_xz, skew_yz],
            perspective,
            quaternion,
        })
    }

    /// Interpolates between `self` and `other` via CSS Transforms 2D or 3D decomposition.
    pub fn interpolate(&self, other: &Self, t: f64) -> Result<Self, TypedOmError> {
        if self.is_2d() && other.is_2d() {
            let a = self.decompose_2d()?;
            let b = other.decompose_2d()?;
            Ok(a.interpolate(&b, t).recompose())
        } else {
            let a = self.decompose_3d()?;
            let b = other.decompose_3d()?;
            Ok(a.interpolate(&b, t).recompose())
        }
    }
}

/// Decomposed 2D affine transform components for CSS interpolation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecomposedTransform2D {
    pub translate: [f64; 2],
    pub scale: [f64; 2],
    pub skew_xy: f64,
    pub angle_rad: f64,
}

impl DecomposedTransform2D {
    /// Linearly interpolates decomposed 2D components at progress `t`.
    pub fn interpolate(&self, other: &Self, t: f64) -> Self {
        Self {
            translate: [
                lerp(self.translate[0], other.translate[0], t),
                lerp(self.translate[1], other.translate[1], t),
            ],
            scale: [
                lerp(self.scale[0], other.scale[0], t),
                lerp(self.scale[1], other.scale[1], t),
            ],
            skew_xy: lerp(self.skew_xy, other.skew_xy, t),
            angle_rad: lerp(self.angle_rad, other.angle_rad, t),
        }
    }

    /// Recomposes into a `Matrix4x4`.
    pub fn recompose(&self) -> Matrix4x4 {
        let t = Matrix4x4::translation(self.translate[0], self.translate[1], 0.0);
        let r = Matrix4x4::rotation_z(self.angle_rad);
        let k = Matrix4x4::from_2d(1.0, 0.0, self.skew_xy, 1.0, 0.0, 0.0);
        let s = Matrix4x4::scaling(self.scale[0], self.scale[1], 1.0);
        t.multiply(&r).multiply(&k).multiply(&s)
    }
}

/// Decomposed 3D transform components per W3C CSS Transforms Level 2 §2.3.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecomposedTransform3D {
    pub translate: [f64; 3],
    pub scale: [f64; 3],
    pub skew: [f64; 3],
    pub perspective: [f64; 4],
    pub quaternion: Quaternion,
}

impl DecomposedTransform3D {
    /// Interpolates decomposed 3D components (using quaternion SLERP for rotation).
    pub fn interpolate(&self, other: &Self, t: f64) -> Self {
        Self {
            translate: [
                lerp(self.translate[0], other.translate[0], t),
                lerp(self.translate[1], other.translate[1], t),
                lerp(self.translate[2], other.translate[2], t),
            ],
            scale: [
                lerp(self.scale[0], other.scale[0], t),
                lerp(self.scale[1], other.scale[1], t),
                lerp(self.scale[2], other.scale[2], t),
            ],
            skew: [
                lerp(self.skew[0], other.skew[0], t),
                lerp(self.skew[1], other.skew[1], t),
                lerp(self.skew[2], other.skew[2], t),
            ],
            perspective: [
                lerp(self.perspective[0], other.perspective[0], t),
                lerp(self.perspective[1], other.perspective[1], t),
                lerp(self.perspective[2], other.perspective[2], t),
                lerp(self.perspective[3], other.perspective[3], t),
            ],
            quaternion: self.quaternion.slerp(other.quaternion, t),
        }
    }

    /// Recomposes into a `Matrix4x4` per W3C CSS Transforms Level 2 §2.3.
    pub fn recompose(&self) -> Matrix4x4 {
        let mut mat = Matrix4x4::identity();
        mat.set(3, 0, self.perspective[0]);
        mat.set(3, 1, self.perspective[1]);
        mat.set(3, 2, self.perspective[2]);
        mat.set(3, 3, self.perspective[3]);

        mat = mat.multiply(&Matrix4x4::translation(
            self.translate[0],
            self.translate[1],
            self.translate[2],
        ));
        mat = mat.multiply(&self.quaternion.to_matrix4x4());

        if self.skew[2].abs() > 1e-12 {
            let mut tmp = Matrix4x4::identity();
            tmp.set(1, 2, self.skew[2]);
            mat = mat.multiply(&tmp);
        }
        if self.skew[1].abs() > 1e-12 {
            let mut tmp = Matrix4x4::identity();
            tmp.set(0, 2, self.skew[1]);
            mat = mat.multiply(&tmp);
        }
        if self.skew[0].abs() > 1e-12 {
            let mut tmp = Matrix4x4::identity();
            tmp.set(0, 1, self.skew[0]);
            mat = mat.multiply(&tmp);
        }

        mat.multiply(&Matrix4x4::scaling(
            self.scale[0],
            self.scale[1],
            self.scale[2],
        ))
    }
}

#[inline]
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

#[inline]
fn vec3_dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn vec3_len(a: [f64; 3]) -> f64 {
    vec3_dot(a, a).sqrt()
}

#[inline]
fn vec3_scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn vec3_combine(a: [f64; 3], sa: f64, b: [f64; 3], sb: f64) -> [f64; 3] {
    [
        a[0] * sa + b[0] * sb,
        a[1] * sa + b[1] * sb,
        a[2] * sa + b[2] * sb,
    ]
}

#[inline]
fn vec3_cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// W3C CSS Typed OM Level 1 `CSSTransformComponent`.
#[derive(Debug, Clone, PartialEq)]
pub enum CssTransformComponent {
    Translate {
        x: CssNumericValue,
        y: CssNumericValue,
        z: Option<CssNumericValue>,
    },
    Rotate {
        x: f64,
        y: f64,
        z: f64,
        angle: CssNumericValue,
        is_2d: bool,
    },
    Scale {
        x: f64,
        y: f64,
        z: Option<f64>,
    },
    Skew {
        ax: CssNumericValue,
        ay: CssNumericValue,
    },
    SkewX {
        ax: CssNumericValue,
    },
    SkewY {
        ay: CssNumericValue,
    },
    Perspective {
        length: CssNumericValue,
    },
    Matrix {
        matrix: Matrix4x4,
        is_2d: bool,
    },
}

impl CssTransformComponent {
    /// Returns `true` if this transform component is 2D (`CSSTransformComponent.is2D`).
    pub fn is_2d(&self) -> bool {
        match self {
            Self::Translate { z, .. } => z.is_none(),
            Self::Rotate { is_2d, .. } => *is_2d,
            Self::Scale { z, .. } => z.is_none(),
            Self::Skew { .. } | Self::SkewX { .. } | Self::SkewY { .. } => true,
            Self::Perspective { .. } => false,
            Self::Matrix { is_2d, .. } => *is_2d,
        }
    }

    /// Returns `true` if all numeric operands are computationally independent.
    pub fn is_computationally_independent(&self) -> bool {
        match self {
            Self::Translate { x, y, z } => {
                x.is_computationally_independent()
                    && y.is_computationally_independent()
                    && z.as_ref()
                        .is_none_or(CssNumericValue::is_computationally_independent)
            }
            Self::Rotate { angle, .. } => angle.is_computationally_independent(),
            Self::Scale { .. } | Self::Matrix { .. } => true,
            Self::Skew { ax, ay } => {
                ax.is_computationally_independent() && ay.is_computationally_independent()
            }
            Self::SkewX { ax } => ax.is_computationally_independent(),
            Self::SkewY { ay } => ay.is_computationally_independent(),
            Self::Perspective { length } => length.is_computationally_independent(),
        }
    }

    /// Evaluates this transform component to a column-major 4x4 matrix.
    pub fn to_matrix(&self, ctx: &ResolutionContext) -> Result<Matrix4x4, TypedOmError> {
        match self {
            Self::Translate { x, y, z } => {
                let tx = x.evaluate(ctx)?.resolve_to_px(ctx)?;
                let ty = y.evaluate(ctx)?.resolve_to_px(ctx)?;
                let tz = match z {
                    Some(zv) => zv.evaluate(ctx)?.resolve_to_px(ctx)?,
                    None => 0.0,
                };
                Ok(Matrix4x4::translation(tx, ty, tz))
            }
            Self::Rotate {
                x,
                y,
                z,
                angle,
                is_2d,
            } => {
                let rad = angle.evaluate(ctx)?.to_radians()?;
                if *is_2d {
                    Ok(Matrix4x4::rotation_z(rad))
                } else {
                    Ok(Matrix4x4::rotation_3d(*x, *y, *z, rad))
                }
            }
            Self::Scale { x, y, z } => Ok(Matrix4x4::scaling(*x, *y, z.unwrap_or(1.0))),
            Self::Skew { ax, ay } => {
                let rx = ax.evaluate(ctx)?.to_radians()?;
                let ry = ay.evaluate(ctx)?.to_radians()?;
                Ok(Matrix4x4::skew(rx, ry))
            }
            Self::SkewX { ax } => {
                let rx = ax.evaluate(ctx)?.to_radians()?;
                Ok(Matrix4x4::skew(rx, 0.0))
            }
            Self::SkewY { ay } => {
                let ry = ay.evaluate(ctx)?.to_radians()?;
                Ok(Matrix4x4::skew(0.0, ry))
            }
            Self::Perspective { length } => {
                let d = length.evaluate(ctx)?.resolve_to_px(ctx)?;
                Matrix4x4::perspective(d)
            }
            Self::Matrix { matrix, .. } => Ok(*matrix),
        }
    }

    /// Serializes this component to valid CSS transform function text.
    pub fn to_css_string(&self) -> String {
        match self {
            Self::Translate { x, y, z } => match z {
                Some(zv) => format!(
                    "translate3d({}, {}, {})",
                    x.to_css_string(),
                    y.to_css_string(),
                    zv.to_css_string()
                ),
                None => format!("translate({}, {})", x.to_css_string(), y.to_css_string()),
            },
            Self::Rotate {
                x,
                y,
                z,
                angle,
                is_2d,
            } => {
                if *is_2d {
                    format!("rotate({})", angle.to_css_string())
                } else {
                    format!(
                        "rotate3d({}, {}, {}, {})",
                        format_css_number(*x),
                        format_css_number(*y),
                        format_css_number(*z),
                        angle.to_css_string()
                    )
                }
            }
            Self::Scale { x, y, z } => match z {
                Some(zv) => format!(
                    "scale3d({}, {}, {})",
                    format_css_number(*x),
                    format_css_number(*y),
                    format_css_number(*zv)
                ),
                None => format!("scale({}, {})", format_css_number(*x), format_css_number(*y)),
            },
            Self::Skew { ax, ay } => {
                format!("skew({}, {})", ax.to_css_string(), ay.to_css_string())
            }
            Self::SkewX { ax } => format!("skewX({})", ax.to_css_string()),
            Self::SkewY { ay } => format!("skewY({})", ay.to_css_string()),
            Self::Perspective { length } => format!("perspective({})", length.to_css_string()),
            Self::Matrix { matrix, is_2d } => {
                if *is_2d {
                    format!(
                        "matrix({}, {}, {}, {}, {}, {})",
                        format_css_number(matrix.m[0]),
                        format_css_number(matrix.m[1]),
                        format_css_number(matrix.m[4]),
                        format_css_number(matrix.m[5]),
                        format_css_number(matrix.m[12]),
                        format_css_number(matrix.m[13])
                    )
                } else {
                    let vals: Vec<String> = matrix.m.iter().map(|v| format_css_number(*v)).collect();
                    format!("matrix3d({})", vals.join(", "))
                }
            }
        }
    }
}

/// W3C CSS Typed OM Level 1 `CSSTransformValue`: ordered list of transform components.
#[derive(Debug, Clone, PartialEq)]
pub struct CssTransformValue {
    pub components: Vec<CssTransformComponent>,
}

impl CssTransformValue {
    /// Creates a validated `CssTransformValue` (W3C Typed OM requires at least one component).
    pub fn new(components: Vec<CssTransformComponent>) -> Result<Self, TypedOmError> {
        if components.is_empty() {
            return Err(TypedOmError::type_error(
                "CssTransformValue requires at least one transform component",
            ));
        }
        Ok(Self { components })
    }

    /// Returns `true` if all components are 2D.
    pub fn is_2d(&self) -> bool {
        self.components.iter().all(CssTransformComponent::is_2d)
    }

    /// Returns `true` if all components are computationally independent.
    pub fn is_computationally_independent(&self) -> bool {
        self.components
            .iter()
            .all(CssTransformComponent::is_computationally_independent)
    }

    /// Evaluates the full transform list to a single column-major 4x4 matrix
    /// (left-to-right multiplication per CSS Transforms specification).
    pub fn to_matrix(&self, ctx: &ResolutionContext) -> Result<Matrix4x4, TypedOmError> {
        let mut acc = Matrix4x4::identity();
        for comp in &self.components {
            let m = comp.to_matrix(ctx)?;
            acc = acc.multiply(&m);
        }
        Ok(acc)
    }

    /// Interpolates between two `CssTransformValue`s at progress `t` via matrix decomposition.
    pub fn interpolate(
        &self,
        other: &Self,
        t: f64,
        ctx: &ResolutionContext,
    ) -> Result<Self, TypedOmError> {
        let m1 = self.to_matrix(ctx)?;
        let m2 = other.to_matrix(ctx)?;
        let blended = m1.interpolate(&m2, t)?;
        let is_2d = blended.is_2d();
        Ok(Self {
            components: vec![CssTransformComponent::Matrix {
                matrix: blended,
                is_2d,
            }],
        })
    }

    /// Serializes the transform list as space-separated CSS transform functions.
    pub fn to_css_string(&self) -> String {
        self.components
            .iter()
            .map(CssTransformComponent::to_css_string)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Parses a CSS transform list string (e.g. `"translateX(20px) rotate(45deg) scale(2)"`).
    pub fn parse(input: &str) -> Result<Self, TypedOmError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(TypedOmError::syntax_error("Empty transform value"));
        }
        let funcs = split_top_level_functions(trimmed)?;
        if funcs.is_empty() {
            return Err(TypedOmError::syntax_error(format!(
                "No transform functions found in '{trimmed}'"
            )));
        }
        let mut components = Vec::with_capacity(funcs.len());
        for (name, args_raw) in funcs {
            components.push(parse_single_transform_function(&name, &args_raw)?);
        }
        Self::new(components)
    }
}

impl fmt::Display for CssTransformValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_css_string())
    }
}

/// Splits a string of consecutive CSS function calls `fn1(...) fn2(...)` into `(name, inner_args)`.
fn split_top_level_functions(input: &str) -> Result<Vec<(String, String)>, TypedOmError> {
    let bytes = input.as_bytes();
    let mut pos = 0;
    let mut out = Vec::new();
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let name_start = pos;
        while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'-') {
            pos += 1;
        }
        if pos == name_start || pos >= bytes.len() || bytes[pos] != b'(' {
            return Err(TypedOmError::syntax_error(format!(
                "Expected transform function call near '{}'",
                &input[name_start..]
            )));
        }
        let name = input[name_start..pos].to_ascii_lowercase();
        pos += 1; // skip '('
        let args_start = pos;
        let mut depth = 1usize;
        while pos < bytes.len() && depth > 0 {
            match bytes[pos] {
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            pos += 1;
        }
        if depth != 0 {
            return Err(TypedOmError::syntax_error(format!(
                "Unclosed parenthesis in transform function '{name}'"
            )));
        }
        let args = input[args_start..pos - 1].trim().to_string();
        out.push((name, args));
    }
    Ok(out)
}

/// Splits comma-separated arguments at top-level parenthesis depth.
fn split_top_level_commas(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(input[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

fn parse_single_transform_function(
    name: &str,
    args_raw: &str,
) -> Result<CssTransformComponent, TypedOmError> {
    let args = split_top_level_commas(args_raw);
    let zero_px = || CssNumericValue::Unit(CssUnitValue::px(0.0));
    let zero_deg = || CssNumericValue::Unit(CssUnitValue::deg(0.0));

    match name {
        "translate" => match args.len() {
            1 => Ok(CssTransformComponent::Translate {
                x: parse_length_or_pct_arg(&args[0])?,
                y: zero_px(),
                z: None,
            }),
            2 => Ok(CssTransformComponent::Translate {
                x: parse_length_or_pct_arg(&args[0])?,
                y: parse_length_or_pct_arg(&args[1])?,
                z: None,
            }),
            _ => Err(TypedOmError::syntax_error("translate() expects 1 or 2 arguments")),
        },
        "translatex" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("translateX() expects 1 argument"));
            }
            Ok(CssTransformComponent::Translate {
                x: parse_length_or_pct_arg(&args[0])?,
                y: zero_px(),
                z: None,
            })
        }
        "translatey" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("translateY() expects 1 argument"));
            }
            Ok(CssTransformComponent::Translate {
                x: zero_px(),
                y: parse_length_or_pct_arg(&args[0])?,
                z: None,
            })
        }
        "translatez" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("translateZ() expects 1 argument"));
            }
            let z = parse_length_arg(&args[0])?;
            Ok(CssTransformComponent::Translate {
                x: zero_px(),
                y: zero_px(),
                z: Some(z),
            })
        }
        "translate3d" => {
            if args.len() != 3 {
                return Err(TypedOmError::syntax_error("translate3d() expects 3 arguments"));
            }
            Ok(CssTransformComponent::Translate {
                x: parse_length_or_pct_arg(&args[0])?,
                y: parse_length_or_pct_arg(&args[1])?,
                z: Some(parse_length_arg(&args[2])?),
            })
        }
        "rotate" | "rotatez" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("rotate() expects 1 angle argument"));
            }
            Ok(CssTransformComponent::Rotate {
                x: 0.0,
                y: 0.0,
                z: 1.0,
                angle: parse_angle_arg(&args[0])?,
                is_2d: name == "rotate",
            })
        }
        "rotatex" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("rotateX() expects 1 angle argument"));
            }
            Ok(CssTransformComponent::Rotate {
                x: 1.0,
                y: 0.0,
                z: 0.0,
                angle: parse_angle_arg(&args[0])?,
                is_2d: false,
            })
        }
        "rotatey" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("rotateY() expects 1 angle argument"));
            }
            Ok(CssTransformComponent::Rotate {
                x: 0.0,
                y: 1.0,
                z: 0.0,
                angle: parse_angle_arg(&args[0])?,
                is_2d: false,
            })
        }
        "rotate3d" => {
            if args.len() != 4 {
                return Err(TypedOmError::syntax_error("rotate3d() expects 4 arguments"));
            }
            let x = parse_scalar_number(&args[0])?;
            let y = parse_scalar_number(&args[1])?;
            let z = parse_scalar_number(&args[2])?;
            let angle = parse_angle_arg(&args[3])?;
            Ok(CssTransformComponent::Rotate {
                x,
                y,
                z,
                angle,
                is_2d: false,
            })
        }
        "scale" => match args.len() {
            1 => {
                let s = parse_scale_factor(&args[0])?;
                Ok(CssTransformComponent::Scale { x: s, y: s, z: None })
            }
            2 => Ok(CssTransformComponent::Scale {
                x: parse_scale_factor(&args[0])?,
                y: parse_scale_factor(&args[1])?,
                z: None,
            }),
            _ => Err(TypedOmError::syntax_error("scale() expects 1 or 2 arguments")),
        },
        "scalex" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("scaleX() expects 1 argument"));
            }
            Ok(CssTransformComponent::Scale {
                x: parse_scale_factor(&args[0])?,
                y: 1.0,
                z: None,
            })
        }
        "scaley" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("scaleY() expects 1 argument"));
            }
            Ok(CssTransformComponent::Scale {
                x: 1.0,
                y: parse_scale_factor(&args[0])?,
                z: None,
            })
        }
        "scalez" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("scaleZ() expects 1 argument"));
            }
            Ok(CssTransformComponent::Scale {
                x: 1.0,
                y: 1.0,
                z: Some(parse_scale_factor(&args[0])?),
            })
        }
        "scale3d" => {
            if args.len() != 3 {
                return Err(TypedOmError::syntax_error("scale3d() expects 3 arguments"));
            }
            Ok(CssTransformComponent::Scale {
                x: parse_scale_factor(&args[0])?,
                y: parse_scale_factor(&args[1])?,
                z: Some(parse_scale_factor(&args[2])?),
            })
        }
        "skew" => match args.len() {
            1 => Ok(CssTransformComponent::Skew {
                ax: parse_angle_arg(&args[0])?,
                ay: zero_deg(),
            }),
            2 => Ok(CssTransformComponent::Skew {
                ax: parse_angle_arg(&args[0])?,
                ay: parse_angle_arg(&args[1])?,
            }),
            _ => Err(TypedOmError::syntax_error("skew() expects 1 or 2 arguments")),
        },
        "skewx" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("skewX() expects 1 argument"));
            }
            Ok(CssTransformComponent::SkewX {
                ax: parse_angle_arg(&args[0])?,
            })
        }
        "skewy" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("skewY() expects 1 argument"));
            }
            Ok(CssTransformComponent::SkewY {
                ay: parse_angle_arg(&args[0])?,
            })
        }
        "perspective" => {
            if args.len() != 1 {
                return Err(TypedOmError::syntax_error("perspective() expects 1 length argument"));
            }
            Ok(CssTransformComponent::Perspective {
                length: parse_length_arg(&args[0])?,
            })
        }
        "matrix" => {
            if args.len() != 6 {
                return Err(TypedOmError::syntax_error("matrix() expects 6 numeric arguments"));
            }
            let mut v = [0.0; 6];
            for (i, arg) in args.iter().enumerate() {
                v[i] = parse_scalar_number(arg)?;
            }
            Ok(CssTransformComponent::Matrix {
                matrix: Matrix4x4::from_2d(v[0], v[1], v[2], v[3], v[4], v[5]),
                is_2d: true,
            })
        }
        "matrix3d" => {
            if args.len() != 16 {
                return Err(TypedOmError::syntax_error(
                    "matrix3d() expects 16 numeric arguments",
                ));
            }
            let mut v = [0.0; 16];
            for (i, arg) in args.iter().enumerate() {
                v[i] = parse_scalar_number(arg)?;
            }
            Ok(CssTransformComponent::Matrix {
                matrix: Matrix4x4::from_cols(v),
                is_2d: false,
            })
        }
        other => Err(TypedOmError::syntax_error(format!(
            "Unknown CSS transform function '{other}'"
        ))),
    }
}

fn parse_length_or_pct_arg(raw: &str) -> Result<CssNumericValue, TypedOmError> {
    let val = CssNumericValue::parse(raw)?;
    if let CssNumericValue::Unit(u) = val
        && u.unit == CssUnit::Number
        && u.value == 0.0
    {
        return Ok(CssNumericValue::Unit(CssUnitValue::px(0.0)));
    }
    if val
        .numeric_type()
        .matches_base_or_percentage(CssBaseType::Length)
    {
        Ok(val)
    } else {
        Err(TypedOmError::type_error(format!(
            "Expected <length-percentage>, got '{raw}'"
        )))
    }
}

fn parse_length_arg(raw: &str) -> Result<CssNumericValue, TypedOmError> {
    let val = CssNumericValue::parse(raw)?;
    if let CssNumericValue::Unit(u) = val
        && u.unit == CssUnit::Number
        && u.value == 0.0
    {
        return Ok(CssNumericValue::Unit(CssUnitValue::px(0.0)));
    }
    if val.numeric_type().matches_base_type(CssBaseType::Length) {
        Ok(val)
    } else {
        Err(TypedOmError::type_error(format!(
            "Expected <length>, got '{raw}'"
        )))
    }
}

fn parse_angle_arg(raw: &str) -> Result<CssNumericValue, TypedOmError> {
    let val = CssNumericValue::parse(raw)?;
    if let CssNumericValue::Unit(u) = val
        && u.unit == CssUnit::Number
        && u.value == 0.0
    {
        return Ok(CssNumericValue::Unit(CssUnitValue::deg(0.0)));
    }
    if val.numeric_type().matches_base_type(CssBaseType::Angle) {
        Ok(val)
    } else {
        Err(TypedOmError::type_error(format!(
            "Expected <angle>, got '{raw}'"
        )))
    }
}

fn parse_scalar_number(raw: &str) -> Result<f64, TypedOmError> {
    let uv = CssUnitValue::parse(raw)?;
    if uv.unit != CssUnit::Number {
        return Err(TypedOmError::type_error(format!(
            "Expected unitless <number>, got '{raw}'"
        )));
    }
    Ok(uv.value)
}

fn parse_scale_factor(raw: &str) -> Result<f64, TypedOmError> {
    let uv = CssUnitValue::parse(raw)?;
    match uv.unit {
        CssUnit::Number => Ok(uv.value),
        CssUnit::Percent => Ok(uv.value / 100.0),
        _ => Err(TypedOmError::type_error(format!(
            "Expected <number> or <percentage> for scale, got '{raw}'"
        ))),
    }
}

/// W3C CSS Typed OM Level 1 `CSSKeywordValue`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CssKeywordValue {
    pub value: String,
}

impl CssKeywordValue {
    /// Creates a `CssKeywordValue`, rejecting empty strings.
    pub fn new(value: impl Into<String>) -> Result<Self, TypedOmError> {
        let v = value.into();
        let trimmed = v.trim();
        if trimmed.is_empty() {
            return Err(TypedOmError::type_error(
                "CssKeywordValue cannot be empty",
            ));
        }
        Ok(Self {
            value: trimmed.to_string(),
        })
    }
}

impl fmt::Display for CssKeywordValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.value)
    }
}

/// W3C CSS Typed OM Level 1 `CSSVariableReferenceValue`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssVariableReference {
    pub variable: String,
    pub fallback: Option<Vec<CssUnparsedSegment>>,
}

/// Segment inside a `CssUnparsedValue`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CssUnparsedSegment {
    Text(String),
    Variable(CssVariableReference),
}

/// W3C CSS Typed OM Level 1 `CSSUnparsedValue` (used for custom properties and `var()` values).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CssUnparsedValue {
    pub segments: Vec<CssUnparsedSegment>,
}

impl CssUnparsedValue {
    /// Creates a `CssUnparsedValue` from a plain raw string.
    pub fn from_raw(raw: impl Into<String>) -> Self {
        Self {
            segments: vec![CssUnparsedSegment::Text(raw.into())],
        }
    }

    /// Serializes the unparsed segments back to CSS text.
    pub fn to_css_string(&self) -> String {
        let mut out = String::new();
        for seg in &self.segments {
            match seg {
                CssUnparsedSegment::Text(t) => out.push_str(t),
                CssUnparsedSegment::Variable(v) => {
                    out.push_str("var(");
                    out.push_str(&v.variable);
                    if let Some(fb) = &v.fallback {
                        out.push_str(", ");
                        let sub = Self {
                            segments: fb.clone(),
                        };
                        out.push_str(&sub.to_css_string());
                    }
                    out.push(')');
                }
            }
        }
        out
    }
}

/// W3C CSS Typed OM Level 1 `CSSImageValue`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssImageValue {
    pub raw: String,
}

impl CssImageValue {
    /// Parses a CSS `<url>` or gradient `<image>` value.
    pub fn parse(input: &str) -> Result<Self, TypedOmError> {
        let trimmed = input.trim();
        let lower = trimmed.to_ascii_lowercase();
        if (lower.starts_with("url(")
            || lower.starts_with("linear-gradient(")
            || lower.starts_with("radial-gradient(")
            || lower.starts_with("conic-gradient(")
            || lower.starts_with("repeating-linear-gradient(")
            || lower.starts_with("repeating-radial-gradient(")
            || lower.starts_with("repeating-conic-gradient(")
            || lower.starts_with("image-set("))
            && trimmed.ends_with(')')
        {
            Ok(Self {
                raw: trimmed.to_string(),
            })
        } else {
            Err(TypedOmError::syntax_error(format!(
                "Invalid CSS <image> value: '{trimmed}'"
            )))
        }
    }
}

/// W3C CSS Typed OM Level 1 `CSSPositionValue`.
#[derive(Debug, Clone, PartialEq)]
pub struct CssPositionValue {
    pub x: CssNumericValue,
    pub y: CssNumericValue,
}

impl CssPositionValue {
    /// Creates a `CssPositionValue`.
    pub fn new(x: CssNumericValue, y: CssNumericValue) -> Self {
        Self { x, y }
    }

    /// Serializes to CSS `"<x> <y>"`.
    pub fn to_css_string(&self) -> String {
        format!("{} {}", self.x.to_css_string(), self.y.to_css_string())
    }
}

/// W3C CSS Typed OM Level 1 `CSSStyleValue` polymorphic value hierarchy.
#[derive(Debug, Clone, PartialEq)]
pub enum CssStyleValue {
    Keyword(CssKeywordValue),
    Numeric(CssNumericValue),
    Transform(CssTransformValue),
    Color(Color5Value),
    Image(CssImageValue),
    Position(CssPositionValue),
    Unparsed(CssUnparsedValue),
    List(Vec<CssStyleValue>),
}

impl CssStyleValue {
    /// Serializes this `CssStyleValue` to valid CSS text.
    pub fn to_css_string(&self) -> String {
        match self {
            Self::Keyword(k) => k.value.clone(),
            Self::Numeric(n) => n.to_css_string(),
            Self::Transform(t) => t.to_css_string(),
            Self::Color(c) => c.to_css_string(),
            Self::Image(img) => img.raw.clone(),
            Self::Position(p) => p.to_css_string(),
            Self::Unparsed(u) => u.to_css_string(),
            Self::List(items) => items
                .iter()
                .map(Self::to_css_string)
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    /// Parses a CSS value string for a given property name (`CSSStyleValue.parse()`).
    pub fn parse(property: &str, css_text: &str) -> Result<Self, TypedOmError> {
        let prop = property.trim();
        let trimmed = css_text.trim();
        if prop.is_empty() {
            return Err(TypedOmError::type_error("Property name cannot be empty"));
        }
        if prop.starts_with("--") {
            return Ok(Self::Unparsed(CssUnparsedValue::from_raw(trimmed)));
        }
        if trimmed.is_empty() {
            return Err(TypedOmError::syntax_error(format!(
                "Empty CSS value for property '{prop}'"
            )));
        }
        let lower_prop = prop.to_ascii_lowercase();
        let lower_val = trimmed.to_ascii_lowercase();

        // CSS-wide keywords apply to every property
        if matches!(
            lower_val.as_str(),
            "initial" | "inherit" | "unset" | "revert" | "revert-layer"
        ) {
            return Ok(Self::Keyword(CssKeywordValue::new(lower_val)?));
        }

        // var() anywhere makes standard properties unparsed
        if lower_val.contains("var(") {
            return Ok(Self::Unparsed(CssUnparsedValue::from_raw(trimmed)));
        }

        if lower_prop == "transform" {
            if lower_val == "none" {
                return Ok(Self::Keyword(CssKeywordValue::new("none")?));
            }
            return Ok(Self::Transform(CssTransformValue::parse(trimmed)?));
        }

        if is_color_property(&lower_prop)
            && let Ok(color) = Color5Evaluator::evaluate_str(trimmed)
        {
            return Ok(Self::Color(color));
        }

        if is_image_property(&lower_prop) {
            if lower_val == "none" {
                return Ok(Self::Keyword(CssKeywordValue::new("none")?));
            }
            if let Ok(img) = CssImageValue::parse(trimmed) {
                return Ok(Self::Image(img));
            }
        }

        if let Ok(num) = CssNumericValue::parse(trimmed) {
            return Ok(Self::Numeric(num));
        }

        if let Ok(color) = Color5Evaluator::evaluate_str(trimmed) {
            return Ok(Self::Color(color));
        }

        if is_valid_css_ident(trimmed) {
            return Ok(Self::Keyword(CssKeywordValue::new(trimmed)?));
        }

        Ok(Self::Unparsed(CssUnparsedValue::from_raw(trimmed)))
    }
}

impl fmt::Display for CssStyleValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_css_string())
    }
}

fn is_color_property(prop: &str) -> bool {
    matches!(
        prop,
        "color"
            | "background-color"
            | "border-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "outline-color"
            | "fill"
            | "stroke"
            | "caret-color"
            | "accent-color"
            | "text-decoration-color"
            | "column-rule-color"
    )
}

fn is_image_property(prop: &str) -> bool {
    matches!(
        prop,
        "background-image" | "list-style-image" | "border-image-source" | "mask-image"
    )
}

fn is_list_valued_property(prop: &str) -> bool {
    matches!(
        prop,
        "background-image"
            | "background-position"
            | "background-size"
            | "background-repeat"
            | "background-attachment"
            | "background-origin"
            | "background-clip"
            | "transition-property"
            | "transition-duration"
            | "transition-timing-function"
            | "transition-delay"
            | "animation-name"
            | "animation-duration"
            | "animation-timing-function"
            | "animation-delay"
            | "animation-iteration-count"
            | "animation-direction"
            | "animation-fill-mode"
            | "animation-play-state"
            | "box-shadow"
            | "text-shadow"
            | "font-family"
            | "mask-image"
            | "will-change"
    )
}

/// W3C CSS Typed OM Level 1 `StylePropertyMap` (mutable typed declaration map).
///
/// Standard property names are normalized to ASCII lowercase, while `--custom`
/// properties preserve exact case per CSS Custom Properties Level 1.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StylePropertyMap {
    entries: HashMap<String, Vec<CssStyleValue>>,
    order: Vec<String>,
    read_only: bool,
}

impl StylePropertyMap {
    /// Creates an empty mutable `StylePropertyMap`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a read-only snapshot (`StylePropertyMapReadOnly` semantics).
    pub fn into_read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Returns `true` if this map is read-only.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Normalizes a CSS property name (case-sensitive for `--*`, lowercase otherwise).
    pub fn normalize_property_name(property: &str) -> Result<String, TypedOmError> {
        let trimmed = property.trim();
        if trimmed.is_empty() {
            return Err(TypedOmError::type_error("CSS property name cannot be empty"));
        }
        if trimmed.starts_with("--") {
            if trimmed.len() <= 2 {
                return Err(TypedOmError::invalid_property_name(
                    "Custom property name '--' must have at least one character after '--'",
                ));
            }
            Ok(trimmed.to_string())
        } else {
            Ok(trimmed.to_ascii_lowercase())
        }
    }

    /// Returns the first `CssStyleValue` for `property`, or `None` if absent (`StylePropertyMapReadOnly.get`).
    pub fn get(&self, property: &str) -> Option<&CssStyleValue> {
        let key = Self::normalize_property_name(property).ok()?;
        self.entries.get(&key).and_then(|v| v.first())
    }

    /// Returns all `CssStyleValue`s for `property` (`StylePropertyMapReadOnly.getAll`).
    pub fn get_all(&self, property: &str) -> Vec<CssStyleValue> {
        let Ok(key) = Self::normalize_property_name(property) else {
            return Vec::new();
        };
        self.entries.get(&key).cloned().unwrap_or_default()
    }

    /// Returns `true` if `property` is present in the map (`StylePropertyMapReadOnly.has`).
    pub fn has(&self, property: &str) -> bool {
        Self::normalize_property_name(property)
            .ok()
            .is_some_and(|k| self.entries.contains_key(&k))
    }

    /// Returns the number of properties currently in the map (`StylePropertyMapReadOnly.size`).
    pub fn size(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the map has no properties.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns property names in deterministic insertion order.
    pub fn keys(&self) -> &[String] {
        &self.order
    }

    /// Iterates over `(property_name, values)` pairs in insertion order.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &[CssStyleValue])> {
        self.order.iter().filter_map(|k| {
            self.entries
                .get(k)
                .map(|v| (k.as_str(), v.as_slice()))
        })
    }

    /// Sets `property` to one or more `CssStyleValue`s (`StylePropertyMap.set`).
    pub fn set(
        &mut self,
        property: &str,
        values: Vec<CssStyleValue>,
    ) -> Result<(), TypedOmError> {
        if self.read_only {
            return Err(TypedOmError::invalid_modification(
                "Cannot mutate a read-only StylePropertyMap",
            ));
        }
        if values.is_empty() {
            return Err(TypedOmError::type_error(
                "StylePropertyMap.set requires at least one CssStyleValue",
            ));
        }
        let key = Self::normalize_property_name(property)?;
        if values.len() > 1 && !key.starts_with("--") && !is_list_valued_property(&key) {
            return Err(TypedOmError::type_error(format!(
                "Property '{key}' is not list-valued and cannot accept {} values",
                values.len()
            )));
        }
        if !self.entries.contains_key(&key) {
            self.order.push(key.clone());
        }
        self.entries.insert(key, values);
        Ok(())
    }

    /// Convenience helper to set a single `CssStyleValue`.
    pub fn set_one(&mut self, property: &str, value: CssStyleValue) -> Result<(), TypedOmError> {
        self.set(property, vec![value])
    }

    /// Parses raw CSS text and stores the typed value under `property`.
    pub fn set_css_text(&mut self, property: &str, css_text: &str) -> Result<(), TypedOmError> {
        let parsed = CssStyleValue::parse(property, css_text)?;
        self.set_one(property, parsed)
    }

    /// Appends one or more values to a list-valued property (`StylePropertyMap.append`).
    pub fn append(
        &mut self,
        property: &str,
        values: Vec<CssStyleValue>,
    ) -> Result<(), TypedOmError> {
        if self.read_only {
            return Err(TypedOmError::invalid_modification(
                "Cannot mutate a read-only StylePropertyMap",
            ));
        }
        if values.is_empty() {
            return Err(TypedOmError::type_error(
                "StylePropertyMap.append requires at least one CssStyleValue",
            ));
        }
        let key = Self::normalize_property_name(property)?;
        if !key.starts_with("--") && !is_list_valued_property(&key) {
            return Err(TypedOmError::type_error(format!(
                "Cannot append to non-list-valued CSS property '{key}'"
            )));
        }
        if !self.entries.contains_key(&key) {
            self.order.push(key.clone());
            self.entries.insert(key, values);
        } else if let Some(existing) = self.entries.get_mut(&key) {
            existing.extend(values);
        }
        Ok(())
    }

    /// Deletes `property` from the map (`StylePropertyMap.delete`).
    pub fn delete(&mut self, property: &str) -> Result<bool, TypedOmError> {
        if self.read_only {
            return Err(TypedOmError::invalid_modification(
                "Cannot mutate a read-only StylePropertyMap",
            ));
        }
        let key = Self::normalize_property_name(property)?;
        let existed = self.entries.remove(&key).is_some();
        if existed {
            self.order.retain(|k| k != &key);
        }
        Ok(existed)
    }

    /// Clears all properties from the map (`StylePropertyMap.clear`).
    pub fn clear(&mut self) -> Result<(), TypedOmError> {
        if self.read_only {
            return Err(TypedOmError::invalid_modification(
                "Cannot mutate a read-only StylePropertyMap",
            ));
        }
        self.entries.clear();
        self.order.clear();
        Ok(())
    }

    /// Serializes all declarations in insertion order as a CSS declaration block.
    pub fn serialize_declaration_block(&self) -> String {
        let mut parts = Vec::with_capacity(self.order.len());
        for key in &self.order {
            if let Some(vals) = self.entries.get(key) {
                let serialized: Vec<String> = vals.iter().map(CssStyleValue::to_css_string).collect();
                parts.push(format!("{key}: {};", serialized.join(", ")));
            }
        }
        parts.join(" ")
    }
}

// ============================================================================
// Section 4: W3C CSS Properties & Values API Level 1 (`@property`)
// ============================================================================

/// Supported CSS Properties & Values API Level 1 `<syntax>` data types.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SyntaxDataType {
    Length,
    Number,
    Percentage,
    LengthPercentage,
    Color,
    Image,
    Url,
    Integer,
    Angle,
    Time,
    Resolution,
    TransformFunction,
    TransformList,
    String,
    CustomIdent(String),
}

impl SyntaxDataType {
    /// Parses a `<type-name>` inside angle brackets (without `<` and `>`).
    pub fn from_type_name(name: &str) -> Result<Self, TypedOmError> {
        match name {
            "length" => Ok(Self::Length),
            "number" => Ok(Self::Number),
            "percentage" => Ok(Self::Percentage),
            "length-percentage" => Ok(Self::LengthPercentage),
            "color" => Ok(Self::Color),
            "image" => Ok(Self::Image),
            "url" => Ok(Self::Url),
            "integer" => Ok(Self::Integer),
            "angle" => Ok(Self::Angle),
            "time" => Ok(Self::Time),
            "resolution" => Ok(Self::Resolution),
            "transform-function" => Ok(Self::TransformFunction),
            "transform-list" => Ok(Self::TransformList),
            "string" => Ok(Self::String),
            "custom-ident" => Ok(Self::CustomIdent(String::new())),
            other => Err(TypedOmError::syntax_error(format!(
                "Unknown @property syntax data type '<{other}>'"
            ))),
        }
    }

    /// Serializes this data type back into CSS syntax string form.
    pub fn to_syntax_string(&self) -> String {
        match self {
            Self::Length => "<length>".to_string(),
            Self::Number => "<number>".to_string(),
            Self::Percentage => "<percentage>".to_string(),
            Self::LengthPercentage => "<length-percentage>".to_string(),
            Self::Color => "<color>".to_string(),
            Self::Image => "<image>".to_string(),
            Self::Url => "<url>".to_string(),
            Self::Integer => "<integer>".to_string(),
            Self::Angle => "<angle>".to_string(),
            Self::Time => "<time>".to_string(),
            Self::Resolution => "<resolution>".to_string(),
            Self::TransformFunction => "<transform-function>".to_string(),
            Self::TransformList => "<transform-list>".to_string(),
            Self::String => "<string>".to_string(),
            Self::CustomIdent(ident) => {
                if ident.is_empty() {
                    "<custom-ident>".to_string()
                } else {
                    ident.clone()
                }
            }
        }
    }
}

/// Multiplicity qualifier on a `@property` syntax component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxMultiplier {
    /// Single occurrence (no multiplier).
    None,
    /// Space-separated list of one or more occurrences (`+`).
    SpaceSeparated,
    /// Comma-separated list of one or more occurrences (`#`).
    CommaSeparated,
}

impl SyntaxMultiplier {
    /// Returns the CSS suffix (`""`, `"+"`, or `"#"`).
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::None => "",
            Self::SpaceSeparated => "+",
            Self::CommaSeparated => "#",
        }
    }
}

/// A single syntax component (e.g. `<length>`, `<color>#`, `<length-percentage>+`, `auto`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SyntaxComponent {
    pub data_type: SyntaxDataType,
    pub multiplier: SyntaxMultiplier,
}

impl SyntaxComponent {
    /// Creates a single-occurrence `SyntaxComponent`.
    pub fn single(data_type: SyntaxDataType) -> Self {
        Self {
            data_type,
            multiplier: SyntaxMultiplier::None,
        }
    }

    /// Serializes this component to CSS syntax string form.
    pub fn to_syntax_string(&self) -> String {
        format!(
            "{}{}",
            self.data_type.to_syntax_string(),
            self.multiplier.suffix()
        )
    }
}

/// Parsed W3C CSS Properties & Values Level 1 `<syntax>` definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntaxDefinition {
    /// Universal syntax `"*"` accepting any valid CSS token stream.
    Universal,
    /// Alternation (`|`) of one or more typed `SyntaxComponent`s.
    Components(Vec<SyntaxComponent>),
}

impl SyntaxDefinition {
    /// Parses a W3C CSS Properties & Values Level 1 syntax string
    /// (e.g. `"*"`, `"<length>"`, `"<length-percentage> | auto"`, `"<color>#"`).
    pub fn parse(input: &str) -> Result<Self, TypedOmError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(TypedOmError::syntax_error(
                "@property syntax string cannot be empty",
            ));
        }
        if trimmed == "*" {
            return Ok(Self::Universal);
        }

        let mut components = Vec::new();
        for raw_part in trimmed.split('|') {
            let part = raw_part.trim();
            if part.is_empty() {
                return Err(TypedOmError::syntax_error(format!(
                    "Empty alternation branch in @property syntax '{trimmed}'"
                )));
            }
            if part == "*" {
                return Err(TypedOmError::syntax_error(
                    "Universal '*' syntax cannot be combined with '|' alternations",
                ));
            }
            components.push(parse_syntax_component(part)?);
        }
        if components.is_empty() {
            return Err(TypedOmError::syntax_error(
                "@property syntax must contain at least one component",
            ));
        }
        Ok(Self::Components(components))
    }

    /// Returns `true` if this is the universal `"*"` syntax.
    pub fn is_universal(&self) -> bool {
        matches!(self, Self::Universal)
    }

    /// Serializes back to a normalized CSS syntax string.
    pub fn to_syntax_string(&self) -> String {
        match self {
            Self::Universal => "*".to_string(),
            Self::Components(list) => list
                .iter()
                .map(SyntaxComponent::to_syntax_string)
                .collect::<Vec<_>>()
                .join(" | "),
        }
    }
}

impl fmt::Display for SyntaxDefinition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_syntax_string())
    }
}

fn parse_syntax_component(part: &str) -> Result<SyntaxComponent, TypedOmError> {
    // Reject whitespace inside a single component (e.g. "<length> <length>" without '|')
    if part.chars().any(char::is_whitespace) {
        return Err(TypedOmError::syntax_error(format!(
            "Invalid whitespace inside @property syntax component '{part}'"
        )));
    }
    let (core, multiplier) = if let Some(stripped) = part.strip_suffix('+') {
        (stripped, SyntaxMultiplier::SpaceSeparated)
    } else if let Some(stripped) = part.strip_suffix('#') {
        (stripped, SyntaxMultiplier::CommaSeparated)
    } else {
        (part, SyntaxMultiplier::None)
    };

    if core.is_empty() || core.ends_with('+') || core.ends_with('#') {
        return Err(TypedOmError::syntax_error(format!(
            "Invalid multiplier in @property syntax component '{part}'"
        )));
    }

    let data_type = if core.starts_with('<') {
        if !core.ends_with('>') {
            return Err(TypedOmError::syntax_error(format!(
                "Unclosed '<' in @property syntax component '{part}'"
            )));
        }
        let inner = &core[1..core.len() - 1];
        let dt = SyntaxDataType::from_type_name(inner)?;
        // W3C Properties & Values Level 1 §2.1: <transform-list> cannot have a multiplier
        if dt == SyntaxDataType::TransformList && multiplier != SyntaxMultiplier::None {
            return Err(TypedOmError::syntax_error(
                "<transform-list> cannot be combined with '+' or '#' multipliers",
            ));
        }
        dt
    } else {
        if !is_valid_css_ident(core) {
            return Err(TypedOmError::syntax_error(format!(
                "Invalid custom-ident '{core}' in @property syntax"
            )));
        }
        if is_css_wide_keyword(core) {
            return Err(TypedOmError::syntax_error(format!(
                "CSS-wide keyword '{core}' is forbidden as a literal ident in @property syntax"
            )));
        }
        SyntaxDataType::CustomIdent(core.to_string())
    };

    Ok(SyntaxComponent {
        data_type,
        multiplier,
    })
}

fn is_css_wide_keyword(ident: &str) -> bool {
    matches!(
        ident.to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default"
    )
}

fn is_valid_css_ident(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let bytes = s.as_bytes();
    if bytes[0].is_ascii_digit() {
        return false;
    }
    if bytes.len() >= 2 && bytes[0] == b'-' && bytes[1].is_ascii_digit() {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii())
}

/// Complete registration descriptor for a CSS `@property` custom property.
#[derive(Debug, Clone, PartialEq)]
pub struct PropertyDefinition {
    pub name: String,
    pub syntax: SyntaxDefinition,
    pub inherits: bool,
    pub initial_value: Option<String>,
    pub parsed_initial_value: Option<CssStyleValue>,
}

impl PropertyDefinition {
    /// Creates and strictly validates a `PropertyDefinition` per W3C Properties & Values Level 1 §2.3.
    pub fn new(
        name: impl Into<String>,
        syntax_str: &str,
        inherits: bool,
        initial_value: Option<&str>,
    ) -> Result<Self, TypedOmError> {
        let name = name.into();
        RegisteredPropertyValidator::validate_custom_property_name(&name)?;
        let syntax = SyntaxDefinition::parse(syntax_str)?;

        let (initial_str, parsed_initial) = match initial_value {
            Some(raw) => {
                let parsed = RegisteredPropertyValidator::validate_value(&syntax, raw, true)?;
                (Some(raw.trim().to_string()), Some(parsed))
            }
            None => {
                if !syntax.is_universal() {
                    return Err(TypedOmError::syntax_error(format!(
                        "@property '{name}' with non-universal syntax '{syntax}' requires an initial-value"
                    )));
                }
                (None, None)
            }
        };

        Ok(Self {
            name,
            syntax,
            inherits,
            initial_value: initial_str,
            parsed_initial_value: parsed_initial,
        })
    }
}

/// Strict validator for `@property` names, syntax conformance, and
/// computational independence of `initial-value`.
pub struct RegisteredPropertyValidator;

impl RegisteredPropertyValidator {
    /// Validates that `name` is a valid CSS custom property name (`--<ident>`).
    pub fn validate_custom_property_name(name: &str) -> Result<(), TypedOmError> {
        if !name.starts_with("--") || name.len() <= 2 {
            return Err(TypedOmError::invalid_property_name(format!(
                "Custom property name '{name}' must start with '--' followed by at least one character"
            )));
        }
        if name.chars().any(char::is_whitespace) {
            return Err(TypedOmError::invalid_property_name(format!(
                "Custom property name '{name}' cannot contain whitespace"
            )));
        }
        Ok(())
    }

    /// Validates `raw` against `syntax`. When `require_computationally_independent` is `true`
    /// (for `@property` `initial-value`), rejects `var()`, `env()`, `currentcolor`, and any
    /// font-/viewport-/container-relative units.
    pub fn validate_value(
        syntax: &SyntaxDefinition,
        raw: &str,
        require_computationally_independent: bool,
    ) -> Result<CssStyleValue, TypedOmError> {
        let trimmed = raw.trim();
        if require_computationally_independent {
            let lower = trimmed.to_ascii_lowercase();
            if lower.contains("var(") || lower.contains("env(") {
                return Err(TypedOmError::computationally_dependent(format!(
                    "initial-value '{trimmed}' cannot reference var() or env()"
                )));
            }
        }

        match syntax {
            SyntaxDefinition::Universal => Ok(CssStyleValue::Unparsed(CssUnparsedValue::from_raw(
                trimmed,
            ))),
            SyntaxDefinition::Components(components) => {
                if trimmed.is_empty() {
                    return Err(TypedOmError::syntax_error(
                        "Empty value does not match typed @property syntax",
                    ));
                }
                let mut last_err: Option<TypedOmError> = None;
                for comp in components {
                    match Self::validate_component(comp, trimmed, require_computationally_independent)
                    {
                        Ok(val) => return Ok(val),
                        Err(e) => {
                            // Prefer preserving ComputationallyDependentInitialValue over generic SyntaxError
                            if matches!(e, TypedOmError::ComputationallyDependentInitialValue(_))
                                || last_err.is_none()
                            {
                                last_err = Some(e);
                            }
                        }
                    }
                }
                Err(last_err.unwrap_or_else(|| {
                    TypedOmError::syntax_error(format!(
                        "Value '{trimmed}' does not match syntax '{syntax}'"
                    ))
                }))
            }
        }
    }

    fn validate_component(
        comp: &SyntaxComponent,
        raw: &str,
        require_ci: bool,
    ) -> Result<CssStyleValue, TypedOmError> {
        match comp.multiplier {
            SyntaxMultiplier::None => Self::validate_single(&comp.data_type, raw, require_ci),
            SyntaxMultiplier::CommaSeparated => {
                let parts = split_top_level_commas(raw);
                if parts.is_empty() {
                    return Err(TypedOmError::syntax_error("Empty comma-separated list"));
                }
                let mut out = Vec::with_capacity(parts.len());
                for part in &parts {
                    out.push(Self::validate_single(&comp.data_type, part, require_ci)?);
                }
                Ok(CssStyleValue::List(out))
            }
            SyntaxMultiplier::SpaceSeparated => {
                let parts = split_top_level_whitespace(raw);
                if parts.is_empty() {
                    return Err(TypedOmError::syntax_error("Empty space-separated list"));
                }
                let mut out = Vec::with_capacity(parts.len());
                for part in &parts {
                    out.push(Self::validate_single(&comp.data_type, part, require_ci)?);
                }
                Ok(CssStyleValue::List(out))
            }
        }
    }

    fn validate_single(
        data_type: &SyntaxDataType,
        raw: &str,
        require_ci: bool,
    ) -> Result<CssStyleValue, TypedOmError> {
        let trimmed = raw.trim();
        match data_type {
            SyntaxDataType::Length => {
                let num = parse_numeric_allowing_zero_length(trimmed)?;
                if !num.numeric_type().matches_base_type(CssBaseType::Length) {
                    return Err(TypedOmError::type_error(format!(
                        "Expected <length>, got '{trimmed}'"
                    )));
                }
                if require_ci && !num.is_computationally_independent() {
                    return Err(TypedOmError::computationally_dependent(format!(
                        "Length '{trimmed}' uses a relative unit and is not computationally independent"
                    )));
                }
                Ok(CssStyleValue::Numeric(num))
            }
            SyntaxDataType::Number => {
                let num = CssNumericValue::parse(trimmed)?;
                if !num.numeric_type().matches_number() {
                    return Err(TypedOmError::type_error(format!(
                        "Expected <number>, got '{trimmed}'"
                    )));
                }
                Ok(CssStyleValue::Numeric(num))
            }
            SyntaxDataType::Integer => {
                let num = CssNumericValue::parse(trimmed)?;
                if !num.numeric_type().matches_number() {
                    return Err(TypedOmError::type_error(format!(
                        "Expected <integer>, got '{trimmed}'"
                    )));
                }
                let eval = num.evaluate(&ResolutionContext::default())?;
                if (eval.value - eval.value.round()).abs() > 1e-9 {
                    return Err(TypedOmError::syntax_error(format!(
                        "Expected <integer>, got non-integer '{trimmed}'"
                    )));
                }
                Ok(CssStyleValue::Numeric(CssNumericValue::Unit(
                    CssUnitValue::number(eval.value.round()),
                )))
            }
            SyntaxDataType::Percentage => {
                let num = CssNumericValue::parse(trimmed)?;
                if !num.numeric_type().matches_percentage() {
                    return Err(TypedOmError::type_error(format!(
                        "Expected <percentage>, got '{trimmed}'"
                    )));
                }
                Ok(CssStyleValue::Numeric(num))
            }
            SyntaxDataType::LengthPercentage => {
                let num = parse_numeric_allowing_zero_length(trimmed)?;
                if !num
                    .numeric_type()
                    .matches_base_or_percentage(CssBaseType::Length)
                {
                    return Err(TypedOmError::type_error(format!(
                        "Expected <length-percentage>, got '{trimmed}'"
                    )));
                }
                if require_ci && !num.is_computationally_independent() {
                    return Err(TypedOmError::computationally_dependent(format!(
                        "Length-percentage '{trimmed}' uses a relative unit and is not computationally independent"
                    )));
                }
                Ok(CssStyleValue::Numeric(num))
            }
            SyntaxDataType::Angle => {
                let num = parse_numeric_allowing_zero_angle(trimmed)?;
                if !num.numeric_type().matches_base_type(CssBaseType::Angle) {
                    return Err(TypedOmError::type_error(format!(
                        "Expected <angle>, got '{trimmed}'"
                    )));
                }
                Ok(CssStyleValue::Numeric(num))
            }
            SyntaxDataType::Time => {
                let num = CssNumericValue::parse(trimmed)?;
                if !num.numeric_type().matches_base_type(CssBaseType::Time) {
                    return Err(TypedOmError::type_error(format!(
                        "Expected <time>, got '{trimmed}'"
                    )));
                }
                Ok(CssStyleValue::Numeric(num))
            }
            SyntaxDataType::Resolution => {
                let num = CssNumericValue::parse(trimmed)?;
                if !num.numeric_type().matches_base_type(CssBaseType::Resolution) {
                    return Err(TypedOmError::type_error(format!(
                        "Expected <resolution>, got '{trimmed}'"
                    )));
                }
                Ok(CssStyleValue::Numeric(num))
            }
            SyntaxDataType::Color => {
                if require_ci && trimmed.eq_ignore_ascii_case("currentcolor") {
                    return Err(TypedOmError::computationally_dependent(
                        "'currentcolor' is not computationally independent for @property <color> initial-value",
                    ));
                }
                let color = Color5Evaluator::evaluate_str(trimmed)?;
                Ok(CssStyleValue::Color(color))
            }
            SyntaxDataType::Url => {
                let lower = trimmed.to_ascii_lowercase();
                if lower.starts_with("url(") && trimmed.ends_with(')') {
                    Ok(CssStyleValue::Image(CssImageValue {
                        raw: trimmed.to_string(),
                    }))
                } else {
                    Err(TypedOmError::syntax_error(format!(
                        "Expected <url>, got '{trimmed}'"
                    )))
                }
            }
            SyntaxDataType::Image => {
                let img = CssImageValue::parse(trimmed)?;
                Ok(CssStyleValue::Image(img))
            }
            SyntaxDataType::TransformFunction => {
                let tf = CssTransformValue::parse(trimmed)?;
                if tf.components.len() != 1 {
                    return Err(TypedOmError::syntax_error(format!(
                        "Expected single <transform-function>, got {} functions",
                        tf.components.len()
                    )));
                }
                if require_ci && !tf.is_computationally_independent() {
                    return Err(TypedOmError::computationally_dependent(format!(
                        "Transform '{trimmed}' uses relative units"
                    )));
                }
                Ok(CssStyleValue::Transform(tf))
            }
            SyntaxDataType::TransformList => {
                let tf = CssTransformValue::parse(trimmed)?;
                if require_ci && !tf.is_computationally_independent() {
                    return Err(TypedOmError::computationally_dependent(format!(
                        "Transform list '{trimmed}' uses relative units"
                    )));
                }
                Ok(CssStyleValue::Transform(tf))
            }
            SyntaxDataType::String => {
                if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
                    || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
                {
                    Ok(CssStyleValue::Unparsed(CssUnparsedValue::from_raw(trimmed)))
                } else {
                    Err(TypedOmError::syntax_error(format!(
                        "Expected quoted CSS <string>, got '{trimmed}'"
                    )))
                }
            }
            SyntaxDataType::CustomIdent(expected) => {
                if !is_valid_css_ident(trimmed) || is_css_wide_keyword(trimmed) {
                    return Err(TypedOmError::syntax_error(format!(
                        "Expected <custom-ident>, got '{trimmed}'"
                    )));
                }
                if !expected.is_empty() && trimmed != expected {
                    return Err(TypedOmError::syntax_error(format!(
                        "Expected literal ident '{expected}', got '{trimmed}'"
                    )));
                }
                Ok(CssStyleValue::Keyword(CssKeywordValue::new(trimmed)?))
            }
        }
    }
}

fn parse_numeric_allowing_zero_length(raw: &str) -> Result<CssNumericValue, TypedOmError> {
    let val = CssNumericValue::parse(raw)?;
    if let CssNumericValue::Unit(u) = val
        && u.unit == CssUnit::Number
        && u.value == 0.0
    {
        return Ok(CssNumericValue::Unit(CssUnitValue::px(0.0)));
    }
    Ok(val)
}

fn parse_numeric_allowing_zero_angle(raw: &str) -> Result<CssNumericValue, TypedOmError> {
    let val = CssNumericValue::parse(raw)?;
    if let CssNumericValue::Unit(u) = val
        && u.unit == CssUnit::Number
        && u.value == 0.0
    {
        return Ok(CssNumericValue::Unit(CssUnitValue::deg(0.0)));
    }
    Ok(val)
}

fn split_top_level_whitespace(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut start: Option<usize> = None;

    for (i, ch) in input.char_indices() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                if start.is_none() {
                    start = Some(i);
                }
                in_quote = Some(ch);
            }
            '(' => {
                if start.is_none() {
                    start = Some(i);
                }
                depth += 1;
            }
            ')' => {
                depth = depth.saturating_sub(1);
            }
            c if c.is_whitespace() && depth == 0 => {
                if let Some(s) = start.take() {
                    out.push(input[s..i].to_string());
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(s) = start {
        out.push(input[s..].to_string());
    }
    out
}

/// Registry of CSS `@property` / `CSS.registerProperty()` definitions with
/// full cascade, inheritance, and computed-value resolution.
#[derive(Debug, Clone, Default)]
pub struct PropertyRegistry {
    properties: BTreeMap<String, PropertyDefinition>,
}

impl PropertyRegistry {
    /// Creates an empty `PropertyRegistry`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a property via `CSS.registerProperty()` semantics (fails if already registered).
    pub fn register(&mut self, def: PropertyDefinition) -> Result<(), TypedOmError> {
        if self.properties.contains_key(&def.name) {
            return Err(TypedOmError::invalid_modification(format!(
                "Custom property '{}' is already registered",
                def.name
            )));
        }
        self.properties.insert(def.name.clone(), def);
        Ok(())
    }

    /// Registers or replaces a property from a stylesheet `@property` rule (last valid rule wins).
    pub fn register_stylesheet_rule(&mut self, def: PropertyDefinition) {
        self.properties.insert(def.name.clone(), def);
    }

    /// Parses and registers a CSS `@property --name { ... }` at-rule block.
    pub fn register_from_at_rule(&mut self, at_rule_text: &str) -> Result<(), TypedOmError> {
        let def = parse_at_property_rule(at_rule_text)?;
        self.register_stylesheet_rule(def);
        Ok(())
    }

    /// Looks up a registered property definition by exact custom property name.
    pub fn get(&self, name: &str) -> Option<&PropertyDefinition> {
        self.properties.get(name)
    }

    /// Returns `true` if `name` is registered.
    pub fn is_registered(&self, name: &str) -> bool {
        self.properties.contains_key(name)
    }

    /// Returns the number of registered properties.
    pub fn len(&self) -> usize {
        self.properties.len()
    }

    /// Returns `true` if no properties are registered.
    pub fn is_empty(&self) -> bool {
        self.properties.is_empty()
    }

    /// Returns all registered property names in sorted order.
    pub fn names(&self) -> Vec<&str> {
        self.properties.keys().map(String::as_str).collect()
    }

    /// Resolves the computed `CssStyleValue` of a registered custom property on an element,
    /// applying `inherits`, CSS-wide keywords (`initial`/`inherit`/`unset`), syntax validation,
    /// IACVT fallback to `initial-value`, and relative-unit resolution against `ctx`.
    pub fn resolve_computed_value(
        &self,
        name: &str,
        specified: Option<&str>,
        parent_computed: Option<&CssStyleValue>,
        ctx: &ResolutionContext,
    ) -> Result<CssStyleValue, TypedOmError> {
        let def = self.properties.get(name).ok_or_else(|| {
            TypedOmError::syntax_error(format!("Custom property '{name}' is not registered"))
        })?;

        let initial_val = || {
            def.parsed_initial_value
                .clone()
                .unwrap_or_else(|| CssStyleValue::Unparsed(CssUnparsedValue::default()))
        };

        let inherited_or_initial = || {
            if def.inherits {
                parent_computed.cloned().unwrap_or_else(initial_val)
            } else {
                initial_val()
            }
        };

        let Some(raw) = specified else {
            return Ok(inherited_or_initial());
        };
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();

        match lower.as_str() {
            "initial" => return Ok(initial_val()),
            "inherit" => return Ok(parent_computed.cloned().unwrap_or_else(initial_val)),
            "unset" | "revert" | "revert-layer" => return Ok(inherited_or_initial()),
            _ => {}
        }

        // Validate against registered syntax; if invalid at computed-value time (IACVT),
        // CSS Properties & Values Level 1 falls back to inherited/initial value.
        match RegisteredPropertyValidator::validate_value(&def.syntax, trimmed, false) {
            Ok(parsed) => Ok(compute_typed_value(parsed, ctx)),
            Err(_) => Ok(inherited_or_initial()),
        }
    }
}

/// Converts a parsed `CssStyleValue` into its computed representation (resolving relative
/// length units via `ctx` and canonicalizing angles/times/resolutions).
fn compute_typed_value(value: CssStyleValue, ctx: &ResolutionContext) -> CssStyleValue {
    match value {
        CssStyleValue::Numeric(num) => match num.evaluate(ctx) {
            Ok(uv) => CssStyleValue::Numeric(CssNumericValue::Unit(uv)),
            Err(_) => CssStyleValue::Numeric(num.simplify()),
        },
        CssStyleValue::List(items) => CssStyleValue::List(
            items
                .into_iter()
                .map(|item| compute_typed_value(item, ctx))
                .collect(),
        ),
        other => other,
    }
}

/// Parses a CSS `@property --name { syntax: "..."; inherits: true|false; initial-value: ...; }` rule.
pub fn parse_at_property_rule(rule: &str) -> Result<PropertyDefinition, TypedOmError> {
    let trimmed = rule.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("@property") {
        return Err(TypedOmError::syntax_error(
            "Expected '@property' at-rule prefix",
        ));
    }
    let open_brace = trimmed.find('{').ok_or_else(|| {
        TypedOmError::syntax_error("Missing '{' in @property rule")
    })?;
    let close_brace = trimmed.rfind('}').ok_or_else(|| {
        TypedOmError::syntax_error("Missing '}' in @property rule")
    })?;
    if close_brace <= open_brace {
        return Err(TypedOmError::syntax_error("Malformed braces in @property rule"));
    }

    let name = trimmed["@property".len()..open_brace].trim();
    let body = &trimmed[open_brace + 1..close_brace];

    let mut syntax: Option<String> = None;
    let mut inherits: Option<bool> = None;
    let mut initial_value: Option<String> = None;

    for decl in split_top_level_semicolons(body) {
        let decl = decl.trim();
        if decl.is_empty() {
            continue;
        }
        let Some(colon) = decl.find(':') else {
            return Err(TypedOmError::syntax_error(format!(
                "Invalid descriptor '{decl}' inside @property rule"
            )));
        };
        let key = decl[..colon].trim().to_ascii_lowercase();
        let val = decl[colon + 1..].trim();
        match key.as_str() {
            "syntax" => {
                let unquoted = strip_css_quotes(val).ok_or_else(|| {
                    TypedOmError::syntax_error(format!(
                        "@property syntax descriptor must be a quoted string, got '{val}'"
                    ))
                })?;
                syntax = Some(unquoted);
            }
            "inherits" => match val.to_ascii_lowercase().as_str() {
                "true" => inherits = Some(true),
                "false" => inherits = Some(false),
                _ => {
                    return Err(TypedOmError::syntax_error(format!(
                        "@property inherits descriptor must be 'true' or 'false', got '{val}'"
                    )));
                }
            },
            "initial-value" => {
                initial_value = Some(val.to_string());
            }
            _ => {
                // Unknown descriptors are ignored per W3C CSS Properties & Values Level 1 §2.2
            }
        }
    }

    let syntax_str = syntax.ok_or_else(|| {
        TypedOmError::syntax_error("@property rule is missing required 'syntax' descriptor")
    })?;
    let inherits_val = inherits.ok_or_else(|| {
        TypedOmError::syntax_error("@property rule is missing required 'inherits' descriptor")
    })?;

    PropertyDefinition::new(name, &syntax_str, inherits_val, initial_value.as_deref())
}

fn split_top_level_semicolons(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut start = 0usize;
    for (i, ch) in input.char_indices() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ';' if depth == 0 => {
                out.push(&input[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < input.len() {
        out.push(&input[start..]);
    }
    out
}

fn strip_css_quotes(s: &str) -> Option<String> {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        Some(t[1..t.len() - 1].to_string())
    } else {
        None
    }
}

/// Smooth typed interpolation engine for registered `@property` custom properties
/// (enables CSS transitions and `@keyframes` animations on `--custom-properties`).
pub struct TypedPropertyInterpolator;

impl TypedPropertyInterpolator {
    /// Interpolates between two computed `CssStyleValue`s at progress `t`
    /// (`t` may be outside `[0.0, 1.0]` for cubic-bezier / spring overshoot).
    pub fn interpolate(
        from: &CssStyleValue,
        to: &CssStyleValue,
        t: f64,
        color_space: Color5Space,
        ctx: &ResolutionContext,
    ) -> Result<CssStyleValue, TypedOmError> {
        match (from, to) {
            (CssStyleValue::Numeric(a), CssStyleValue::Numeric(b)) => {
                let va = a.evaluate(ctx)?;
                let vb = b.evaluate(ctx)?;
                if va.unit.is_compatible_with(vb.unit) {
                    let vb_in_a = vb.to(va.unit)?;
                    let blended = lerp(va.value, vb_in_a.value, t);
                    Ok(CssStyleValue::Numeric(CssNumericValue::Unit(
                        CssUnitValue::new(blended, va.unit)?,
                    )))
                } else {
                    // Mixed length + percentage without percentage_basis_px:
                    // represent as calc(a * (1 - t) + b * t)
                    let lhs = a.clone().checked_mul(CssNumericValue::Unit(CssUnitValue::number(1.0 - t)))?;
                    let rhs = b.clone().checked_mul(CssNumericValue::Unit(CssUnitValue::number(t)))?;
                    Ok(CssStyleValue::Numeric(lhs.checked_add(rhs)?))
                }
            }
            (CssStyleValue::Color(c1), CssStyleValue::Color(c2)) => {
                let pct2 = t * 100.0;
                let pct1 = (1.0 - t) * 100.0;
                let mixed = Color5Evaluator::interpolate_pair(
                    color_space,
                    HueInterpolationMethod::Shorter,
                    c1,
                    c2,
                    pct1,
                    pct2,
                )?;
                Ok(CssStyleValue::Color(mixed))
            }
            (CssStyleValue::Transform(t1), CssStyleValue::Transform(t2)) => {
                let blended = t1.interpolate(t2, t, ctx)?;
                Ok(CssStyleValue::Transform(blended))
            }
            (CssStyleValue::List(l1), CssStyleValue::List(l2)) if l1.len() == l2.len() => {
                let mut out = Vec::with_capacity(l1.len());
                for (i1, i2) in l1.iter().zip(l2.iter()) {
                    out.push(Self::interpolate(i1, i2, t, color_space, ctx)?);
                }
                Ok(CssStyleValue::List(out))
            }
            (CssStyleValue::Position(p1), CssStyleValue::Position(p2)) => {
                let x = Self::interpolate(
                    &CssStyleValue::Numeric(p1.x.clone()),
                    &CssStyleValue::Numeric(p2.x.clone()),
                    t,
                    color_space,
                    ctx,
                )?;
                let y = Self::interpolate(
                    &CssStyleValue::Numeric(p1.y.clone()),
                    &CssStyleValue::Numeric(p2.y.clone()),
                    t,
                    color_space,
                    ctx,
                )?;
                if let (CssStyleValue::Numeric(nx), CssStyleValue::Numeric(ny)) = (x, y) {
                    Ok(CssStyleValue::Position(CssPositionValue::new(nx, ny)))
                } else {
                    Ok(if t < 0.5 { from.clone() } else { to.clone() })
                }
            }
            _ => {
                // Discrete interpolation per CSS Values & Units: flips at 50%
                Ok(if t < 0.5 { from.clone() } else { to.clone() })
            }
        }
    }

    /// Interpolates a registered `@property` between two raw CSS string values at progress `t`.
    /// Automatically applies integer rounding for `<integer>` properties and uses OKLab for `<color>`.
    pub fn interpolate_registered(
        registry: &PropertyRegistry,
        property_name: &str,
        from_css: &str,
        to_css: &str,
        t: f64,
        ctx: &ResolutionContext,
    ) -> Result<CssStyleValue, TypedOmError> {
        let def = registry.get(property_name).ok_or_else(|| {
            TypedOmError::syntax_error(format!(
                "Cannot interpolate unregistered property '{property_name}'"
            ))
        })?;
        let from_val = registry.resolve_computed_value(property_name, Some(from_css), None, ctx)?;
        let to_val = registry.resolve_computed_value(property_name, Some(to_css), None, ctx)?;

        let mut blended =
            Self::interpolate(&from_val, &to_val, t, Color5Space::Oklab, ctx)?;

        // Per CSS Values & Units Level 4: <integer> interpolates via round-to-nearest integer
        if matches!(
            &def.syntax,
            SyntaxDefinition::Components(list)
                if list.len() == 1
                    && list[0].data_type == SyntaxDataType::Integer
                    && list[0].multiplier == SyntaxMultiplier::None
        ) && let CssStyleValue::Numeric(CssNumericValue::Unit(u)) = blended
        {
            blended = CssStyleValue::Numeric(CssNumericValue::Unit(CssUnitValue::number(
                u.value.round(),
            )));
        }

        Ok(blended)
    }

    /// Samples a multi-stop `@keyframes` animation on a registered `@property` at normalized time `t` in `[0.0, 1.0]`.
    pub fn sample_keyframes(
        registry: &PropertyRegistry,
        property_name: &str,
        keyframes: &[(f64, &str)],
        t: f64,
        ctx: &ResolutionContext,
    ) -> Result<CssStyleValue, TypedOmError> {
        if keyframes.is_empty() {
            return Err(TypedOmError::syntax_error(
                "Keyframes list cannot be empty",
            ));
        }
        let mut sorted: Vec<(f64, &str)> = keyframes.to_vec();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0));

        if t <= sorted[0].0 {
            return registry.resolve_computed_value(property_name, Some(sorted[0].1), None, ctx);
        }
        let last = sorted[sorted.len() - 1];
        if t >= last.0 {
            return registry.resolve_computed_value(property_name, Some(last.1), None, ctx);
        }

        for pair in sorted.windows(2) {
            let (t0, v0) = pair[0];
            let (t1, v1) = pair[1];
            if t >= t0 && t <= t1 {
                let local_t = if (t1 - t0).abs() < 1e-12 {
                    1.0
                } else {
                    (t - t0) / (t1 - t0)
                };
                return Self::interpolate_registered(registry, property_name, v0, v1, local_t, ctx);
            }
        }
        registry.resolve_computed_value(property_name, Some(last.1), None, ctx)
    }
}

// ============================================================================
// Section 5A: CSS Color 5 — Color Spaces, Exact Conversions & Color5Value
// ============================================================================

/// All 14 W3C CSS Color Module Level 4 & 5 color spaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Color5Space {
    Srgb,
    SrgbLinear,
    DisplayP3,
    A98Rgb,
    ProphotoRgb,
    Rec2020,
    XyzD50,
    XyzD65,
    Lab,
    Lch,
    Oklab,
    Oklch,
    Hsl,
    Hwb,
}

impl Color5Space {
    /// Parses a CSS color space keyword (e.g. `"srgb"`, `"display-p3"`, `"oklch"`, `"xyz"`).
    pub fn parse(raw: &str) -> Result<Self, TypedOmError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "srgb" => Ok(Self::Srgb),
            "srgb-linear" => Ok(Self::SrgbLinear),
            "display-p3" => Ok(Self::DisplayP3),
            "a98-rgb" => Ok(Self::A98Rgb),
            "prophoto-rgb" => Ok(Self::ProphotoRgb),
            "rec2020" => Ok(Self::Rec2020),
            "xyz-d50" => Ok(Self::XyzD50),
            "xyz" | "xyz-d65" => Ok(Self::XyzD65),
            "lab" => Ok(Self::Lab),
            "lch" => Ok(Self::Lch),
            "oklab" => Ok(Self::Oklab),
            "oklch" => Ok(Self::Oklch),
            "hsl" => Ok(Self::Hsl),
            "hwb" => Ok(Self::Hwb),
            other => Err(TypedOmError::unknown_color_space(other)),
        }
    }

    /// Returns the canonical CSS identifier for this color space.
    pub const fn as_css_ident(self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::SrgbLinear => "srgb-linear",
            Self::DisplayP3 => "display-p3",
            Self::A98Rgb => "a98-rgb",
            Self::ProphotoRgb => "prophoto-rgb",
            Self::Rec2020 => "rec2020",
            Self::XyzD50 => "xyz-d50",
            Self::XyzD65 => "xyz-d65",
            Self::Lab => "lab",
            Self::Lch => "lch",
            Self::Oklab => "oklab",
            Self::Oklch => "oklch",
            Self::Hsl => "hsl",
            Self::Hwb => "hwb",
        }
    }

    /// Returns `true` if this color space has a polar hue channel (`lch`, `oklch`, `hsl`, `hwb`).
    pub const fn is_polar(self) -> bool {
        matches!(self, Self::Lch | Self::Oklch | Self::Hsl | Self::Hwb)
    }

    /// Returns the index (`0..3`) of the hue channel if this is a polar color space.
    pub const fn hue_channel_index(self) -> Option<usize> {
        match self {
            Self::Lch | Self::Oklch => Some(2),
            Self::Hsl | Self::Hwb => Some(0),
            _ => None,
        }
    }

    /// Returns the 3 CSS channel identifier names for Relative Color Syntax.
    pub const fn channel_names(self) -> [&'static str; 3] {
        match self {
            Self::Srgb
            | Self::SrgbLinear
            | Self::DisplayP3
            | Self::A98Rgb
            | Self::ProphotoRgb
            | Self::Rec2020 => ["r", "g", "b"],
            Self::XyzD50 | Self::XyzD65 => ["x", "y", "z"],
            Self::Lab | Self::Oklab => ["l", "a", "b"],
            Self::Lch | Self::Oklch => ["l", "c", "h"],
            Self::Hsl => ["h", "s", "l"],
            Self::Hwb => ["h", "w", "b"],
        }
    }

    /// Returns `true` if this color space is a bounded `[0, 1]` RGB gamut.
    pub const fn is_bounded_rgb_gamut(self) -> bool {
        matches!(
            self,
            Self::Srgb
                | Self::SrgbLinear
                | Self::DisplayP3
                | Self::A98Rgb
                | Self::ProphotoRgb
                | Self::Rec2020
        )
    }

    /// Returns the CSS Color 4 analogous component category for channel `idx`
    /// (used for carrying forward `none` missing components across color space conversions).
    pub const fn analogous_category(self, idx: usize) -> Option<AnalogousCategory> {
        match (self, idx) {
            (
                Self::Srgb
                | Self::SrgbLinear
                | Self::DisplayP3
                | Self::A98Rgb
                | Self::ProphotoRgb
                | Self::Rec2020,
                0,
            ) => Some(AnalogousCategory::Red),
            (
                Self::Srgb
                | Self::SrgbLinear
                | Self::DisplayP3
                | Self::A98Rgb
                | Self::ProphotoRgb
                | Self::Rec2020,
                1,
            ) => Some(AnalogousCategory::Green),
            (
                Self::Srgb
                | Self::SrgbLinear
                | Self::DisplayP3
                | Self::A98Rgb
                | Self::ProphotoRgb
                | Self::Rec2020,
                2,
            ) => Some(AnalogousCategory::Blue),
            (Self::Lab | Self::Lch | Self::Oklab | Self::Oklch, 0) | (Self::Hsl, 2) => {
                Some(AnalogousCategory::Lightness)
            }
            (Self::Lch | Self::Oklch | Self::Hsl, 1) => Some(AnalogousCategory::Colorfulness),
            (Self::Lch | Self::Oklch, 2) | (Self::Hsl | Self::Hwb, 0) => {
                Some(AnalogousCategory::Hue)
            }
            (Self::Lab | Self::Oklab, 1) => Some(AnalogousCategory::OpponentA),
            (Self::Lab | Self::Oklab, 2) => Some(AnalogousCategory::OpponentB),
            _ => None,
        }
    }
}

impl fmt::Display for Color5Space {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_css_ident())
    }
}

/// CSS Color 4 §12.2 analogous component categories for missing (`none`) component carry-forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalogousCategory {
    Red,
    Green,
    Blue,
    Lightness,
    Colorfulness,
    Hue,
    OpponentA,
    OpponentB,
}

/// CSS Color 4 polar hue interpolation algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HueInterpolationMethod {
    #[default]
    Shorter,
    Longer,
    Increasing,
    Decreasing,
}

impl HueInterpolationMethod {
    /// Parses a CSS hue interpolation keyword (`shorter`, `longer`, `increasing`, `decreasing`).
    pub fn parse(raw: &str) -> Result<Self, TypedOmError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "shorter" => Ok(Self::Shorter),
            "longer" => Ok(Self::Longer),
            "increasing" => Ok(Self::Increasing),
            "decreasing" => Ok(Self::Decreasing),
            other => Err(TypedOmError::syntax_error(format!(
                "Unknown hue interpolation method '{other}'"
            ))),
        }
    }

    /// Interpolates between two angles in degrees at progress `t` per W3C CSS Color 4 §12.4.
    pub fn interpolate(self, theta1: f64, theta2: f64, t: f64) -> f64 {
        let mut h1 = theta1.rem_euclid(360.0);
        let mut h2 = theta2.rem_euclid(360.0);
        let diff = h2 - h1;

        match self {
            Self::Shorter => {
                if diff > 180.0 {
                    h1 += 360.0;
                } else if diff < -180.0 {
                    h2 += 360.0;
                }
            }
            Self::Longer => {
                if diff > 0.0 && diff < 180.0 {
                    h1 += 360.0;
                } else if diff > -180.0 && diff <= 0.0 {
                    h2 += 360.0;
                }
            }
            Self::Increasing => {
                if h2 < h1 {
                    h2 += 360.0;
                }
            }
            Self::Decreasing => {
                if h1 < h2 {
                    h1 += 360.0;
                }
            }
        }

        (h1 + (h2 - h1) * t).rem_euclid(360.0)
    }
}

/// High-precision CSS Color 4/5 color value in any of the 14 color spaces,
/// supporting `none` (missing) channel components and extended-gamut coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color5Value {
    pub space: Color5Space,
    pub channels: [Option<f64>; 3],
    pub alpha: Option<f64>,
}

impl Color5Value {
    /// Creates a `Color5Value` with concrete numeric channels and alpha.
    pub const fn new(space: Color5Space, c0: f64, c1: f64, c2: f64, alpha: f64) -> Self {
        Self {
            space,
            channels: [Some(c0), Some(c1), Some(c2)],
            alpha: Some(alpha),
        }
    }

    /// Creates a `Color5Value` with optional (`none`) channels and alpha.
    pub const fn with_optional(
        space: Color5Space,
        channels: [Option<f64>; 3],
        alpha: Option<f64>,
    ) -> Self {
        Self {
            space,
            channels,
            alpha,
        }
    }

    /// Creates an sRGB color with `[0.0, 1.0]` channels.
    pub const fn srgb(r: f64, g: f64, b: f64, a: f64) -> Self {
        Self::new(Color5Space::Srgb, r, g, b, a)
    }

    /// Creates an sRGB color from 8-bit `u8` channels.
    pub fn srgb_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self::srgb(
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
            f64::from(a) / 255.0,
        )
    }

    /// Creates a Display P3 color.
    pub const fn display_p3(r: f64, g: f64, b: f64, a: f64) -> Self {
        Self::new(Color5Space::DisplayP3, r, g, b, a)
    }

    /// Creates an OKLab color (`l` in `[0, 1]`, `a`, `b`).
    pub const fn oklab(l: f64, a: f64, b: f64, alpha: f64) -> Self {
        Self::new(Color5Space::Oklab, l, a, b, alpha)
    }

    /// Creates an OKLCH color (`l` in `[0, 1]`, `c >= 0`, `h` in degrees).
    pub const fn oklch(l: f64, c: f64, h: f64, alpha: f64) -> Self {
        Self::new(Color5Space::Oklch, l, c, h, alpha)
    }

    /// Creates a CIE Lab color (`l` in `[0, 100]`, `a`, `b`).
    pub const fn lab(l: f64, a: f64, b: f64, alpha: f64) -> Self {
        Self::new(Color5Space::Lab, l, a, b, alpha)
    }

    /// Creates a CIE LCH color (`l` in `[0, 100]`, `c >= 0`, `h` in degrees).
    pub const fn lch(l: f64, c: f64, h: f64, alpha: f64) -> Self {
        Self::new(Color5Space::Lch, l, c, h, alpha)
    }

    /// Creates an HSL color (`h` in degrees, `s` and `l` in `[0, 100]`).
    pub const fn hsl(h: f64, s: f64, l: f64, alpha: f64) -> Self {
        Self::new(Color5Space::Hsl, h, s, l, alpha)
    }

    /// Creates an HWB color (`h` in degrees, `w` and `b` in `[0, 100]`).
    pub const fn hwb(h: f64, w: f64, b: f64, alpha: f64) -> Self {
        Self::new(Color5Space::Hwb, h, w, b, alpha)
    }

    /// Returns concrete numeric channels (treating missing `none` as `0.0`).
    pub fn resolved_channels(self) -> [f64; 3] {
        [
            self.channels[0].unwrap_or(0.0),
            self.channels[1].unwrap_or(0.0),
            self.channels[2].unwrap_or(0.0),
        ]
    }

    /// Returns concrete alpha clamped to `[0.0, 1.0]` (treating missing `none` as `0.0`).
    pub fn resolved_alpha(self) -> f64 {
        self.alpha.unwrap_or(0.0).clamp(0.0, 1.0)
    }

    /// Converts this color to any of the 14 W3C CSS Color 4/5 spaces with full
    /// double-precision chromatic adaptation (Bradford D65 <-> D50) and missing
    /// analogous component carry-forward.
    pub fn convert_to(self, target: Color5Space) -> Self {
        if self.space == target {
            return self;
        }

        // Record which analogous categories were missing (`none`) in the source
        let mut missing_cats: [Option<AnalogousCategory>; 3] = [None, None, None];
        for (i, ch) in self.channels.iter().enumerate() {
            if ch.is_none() {
                missing_cats[i] = self.space.analogous_category(i);
            }
        }

        let c = self.resolved_channels();
        let converted = convert_channels(self.space, c, target);

        let mut out_channels = [
            Some(converted[0]),
            Some(converted[1]),
            Some(converted[2]),
        ];

        // Carry forward missing analogous components per CSS Color 4 §12.2
        for (i, slot) in out_channels.iter_mut().enumerate() {
            if let Some(cat) = target.analogous_category(i)
                && missing_cats.contains(&Some(cat))
            {
                *slot = None;
            }
        }

        Self {
            space: target,
            channels: out_channels,
            alpha: self.alpha,
        }
    }

    /// Converts to clamped 8-bit sRGB `[r, g, b, a]`.
    pub fn to_srgb_u8(self) -> [u8; 4] {
        let srgb = self.convert_to(Color5Space::Srgb);
        let ch = srgb.resolved_channels();
        let a = srgb.resolved_alpha();
        [
            (ch[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (ch[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (ch[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (a * 255.0 + 0.5) as u8,
        ]
    }

    /// Serializes this color to CSS Color 4 functional notation.
    pub fn to_css_string(self) -> String {
        let fmt_ch = |v: Option<f64>| -> String {
            match v {
                Some(n) => format_css_number(n),
                None => "none".to_string(),
            }
        };
        let alpha_suffix = match self.alpha {
            None => " / none".to_string(),
            Some(a) if (a - 1.0).abs() < 1e-6 => String::new(),
            Some(a) => format!(" / {}", format_css_number(a.clamp(0.0, 1.0))),
        };

        let c0 = fmt_ch(self.channels[0]);
        let c1 = fmt_ch(self.channels[1]);
        let c2 = fmt_ch(self.channels[2]);

        match self.space {
            Color5Space::Lab => format!("lab({c0} {c1} {c2}{alpha_suffix})"),
            Color5Space::Lch => format!("lch({c0} {c1} {c2}{alpha_suffix})"),
            Color5Space::Oklab => format!("oklab({c0} {c1} {c2}{alpha_suffix})"),
            Color5Space::Oklch => format!("oklch({c0} {c1} {c2}{alpha_suffix})"),
            Color5Space::Hsl => format!("hsl({c0} {c1}% {c2}%{alpha_suffix})"),
            Color5Space::Hwb => format!("hwb({c0} {c1}% {c2}%{alpha_suffix})"),
            space => format!("color({} {c0} {c1} {c2}{alpha_suffix})", space.as_css_ident()),
        }
    }
}

impl fmt::Display for Color5Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_css_string())
    }
}

// ---- Exact Color Space Transfer Functions & 3x3 Matrix Algebra ----

#[inline]
fn mat3_mul_vec(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

#[inline]
fn srgb_to_linear_channel(v: f64) -> f64 {
    let sign = v.signum();
    let abs = v.abs();
    if abs <= 0.04045 {
        v / 12.92
    } else {
        sign * ((abs + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb_channel(v: f64) -> f64 {
    let sign = v.signum();
    let abs = v.abs();
    if abs <= 0.0031308 {
        12.92 * v
    } else {
        sign * (1.055 * abs.powf(1.0 / 2.4) - 0.055)
    }
}

#[inline]
fn a98_to_linear_channel(v: f64) -> f64 {
    v.signum() * v.abs().powf(563.0 / 256.0)
}

#[inline]
fn linear_to_a98_channel(v: f64) -> f64 {
    v.signum() * v.abs().powf(256.0 / 563.0)
}

#[inline]
fn prophoto_to_linear_channel(v: f64) -> f64 {
    let sign = v.signum();
    let abs = v.abs();
    if abs <= 16.0 / 512.0 {
        v / 16.0
    } else {
        sign * abs.powf(1.8)
    }
}

#[inline]
fn linear_to_prophoto_channel(v: f64) -> f64 {
    let sign = v.signum();
    let abs = v.abs();
    if abs >= 1.0 / 512.0 {
        sign * abs.powf(1.0 / 1.8)
    } else {
        16.0 * v
    }
}

const REC2020_ALPHA: f64 = 1.09929682680944;
const REC2020_BETA: f64 = 0.018053968510807;

#[inline]
fn rec2020_to_linear_channel(v: f64) -> f64 {
    let sign = v.signum();
    let abs = v.abs();
    if abs < REC2020_BETA * 4.5 {
        v / 4.5
    } else {
        sign * ((abs + REC2020_ALPHA - 1.0) / REC2020_ALPHA).powf(1.0 / 0.45)
    }
}

#[inline]
fn linear_to_rec2020_channel(v: f64) -> f64 {
    let sign = v.signum();
    let abs = v.abs();
    if abs >= REC2020_BETA {
        sign * (REC2020_ALPHA * abs.powf(0.45) - (REC2020_ALPHA - 1.0))
    } else {
        4.5 * v
    }
}

// Primary-derived 3x3 linear RGB <-> CIE XYZ-D65 / XYZ-D50 conversion matrices
const LIN_SRGB_TO_XYZ_D65: [[f64; 3]; 3] = [
    [0.4123907992659595, 0.357584339383878, 0.1804807884018343],
    [0.21263900587151036, 0.715168678767756, 0.07219231536073371],
    [0.01933081871559185, 0.11919477979462599, 0.9505321522496607],
];

const XYZ_D65_TO_LIN_SRGB: [[f64; 3]; 3] = [
    [3.2409699419045213, -1.5373831775700935, -0.4986107602930033],
    [-0.9692436362808798, 1.8759675015077206, 0.04155505740717561],
    [0.05563007969699361, -0.20397695888897657, 1.0569715142428786],
];

const LIN_P3_TO_XYZ_D65: [[f64; 3]; 3] = [
    [0.4865709486482162, 0.26566769316909306, 0.1982172852343625],
    [0.2289745640697488, 0.6917385218365064, 0.079286914093745],
    [0.0, 0.04511338185890264, 1.043944368900976],
];

const XYZ_D65_TO_LIN_P3: [[f64; 3]; 3] = [
    [2.493496911941425, -0.9313836179191239, -0.40271078445071684],
    [-0.8294889695615747, 1.7626640603183463, 0.023624685841943577],
    [0.03584583024378447, -0.07617238926804182, 0.9568845240076872],
];

const LIN_A98_TO_XYZ_D65: [[f64; 3]; 3] = [
    [0.5766690429101305, 0.1855582379065463, 0.1882286462349947],
    [0.29734497525053605, 0.6273635662554661, 0.07529145849399788],
    [0.02703136138641234, 0.07068885253582723, 0.9913375368376388],
];

const XYZ_D65_TO_LIN_A98: [[f64; 3]; 3] = [
    [2.0415879038107465, -0.5650069742788596, -0.34473135077832956],
    [-0.9692436362808795, 1.8759675015077202, 0.04155505740717557],
    [0.013444280632031142, -0.11836239223101838, 1.0151749943912054],
];

const LIN_PROPHOTO_TO_XYZ_D50: [[f64; 3]; 3] = [
    [0.7977604896723027, 0.13518583717574031, 0.0313493495815248],
    [0.2880711282292934, 0.7118432178101014, 0.00008565396060525902],
    [0.0, 0.0, 0.8251046025104601],
];

const XYZ_D50_TO_LIN_PROPHOTO: [[f64; 3]; 3] = [
    [1.3457989731028281, -0.25558010007997534, -0.05110628506753401],
    [-0.5446224939028347, 1.5082327413132781, 0.02053603239147973],
    [0.0, 0.0, 1.2119675456389454],
];

const LIN_REC2020_TO_XYZ_D65: [[f64; 3]; 3] = [
    [0.6369580483012914, 0.14461690358620832, 0.1688809751641721],
    [0.2627002120112671, 0.6779980715188708, 0.05930171646986196],
    [0.0, 0.028072693049087428, 1.060985057710791],
];

const XYZ_D65_TO_LIN_REC2020: [[f64; 3]; 3] = [
    [1.7166511879712674, -0.35567078377639233, -0.25336628137365974],
    [-0.6666843518324892, 1.6164812366349395, 0.01576854581391113],
    [0.017639857445310783, -0.042770613257808524, 0.9421031212354738],
];

// Bradford chromatic adaptation matrices (D65 <-> D50)
const D65_TO_D50: [[f64; 3]; 3] = [
    [1.0479298208405488, 0.022946793341019088, -0.05019222954313557],
    [0.029627815688159344, 0.990434484573249, -0.01707382502938514],
    [-0.009243058152591178, 0.015055144896577895, 0.7518742899580008],
];

const D50_TO_D65: [[f64; 3]; 3] = [
    [0.9554734527042182, -0.023098536874261423, 0.0632593086610217],
    [-0.028369706963208136, 1.0099954580058226, 0.021041398966943008],
    [0.012314001688319899, -0.020507696433477912, 1.3303659366080753],
];

// OKLab <-> XYZ-D65 matrices
const XYZ_D65_TO_LMS: [[f64; 3]; 3] = [
    [0.819_022_437_996_703, 0.361_906_260_052_890_4, -0.128_873_781_520_987_9],
    [0.032_983_653_932_388_5, 0.929_286_861_586_343_4, 0.036_144_666_350_642_4],
    [0.048_177_189_359_624_2, 0.264_239_531_752_730_8, 0.633_547_828_469_430_9],
];

const LMS_TO_OKLAB: [[f64; 3]; 3] = [
    [0.210_454_268_309_314, 0.793_617_774_702_305_4, -0.004_072_043_011_619_3],
    [1.977_998_532_431_168_4, -2.428_592_242_048_58, 0.450_593_709_617_411],
    [0.025_904_042_465_547_8, 0.782_771_712_457_529_6, -0.808_675_754_923_077_4],
];

const OKLAB_TO_LMS_CBRT: [[f64; 3]; 3] = [
    [1.0, 0.396_337_777_376_174_9, 0.215_803_757_309_913_6],
    [1.0, -0.105_561_345_815_658_6, -0.063_854_172_825_813_3],
    [1.0, -0.089_484_177_529_811_9, -1.291_485_548_019_409_2],
];

const LMS_TO_XYZ_D65: [[f64; 3]; 3] = [
    [1.226_879_875_845_924_3, -0.557_814_994_460_217_1, 0.281_391_045_665_964_7],
    [-0.040_575_745_214_800_8, 1.112_286_803_280_317, -0.071_711_058_065_516_4],
    [-0.076_372_936_674_660_1, -0.421_493_332_402_243_2, 1.586_924_019_836_781_6],
];

// CIE D50 reference white
const D50_WHITE: [f64; 3] = [0.3457 / 0.3585, 1.0, (1.0 - 0.3457 - 0.3585) / 0.3585];
const LAB_EPSILON: f64 = 216.0 / 24389.0;
const LAB_KAPPA: f64 = 24389.0 / 27.0;

fn xyz_d50_to_lab(xyz: [f64; 3]) -> [f64; 3] {
    let f = |v: f64| -> f64 {
        if v > LAB_EPSILON {
            v.cbrt()
        } else {
            (LAB_KAPPA * v + 16.0) / 116.0
        }
    };
    let fx = f(xyz[0] / D50_WHITE[0]);
    let fy = f(xyz[1] / D50_WHITE[1]);
    let fz = f(xyz[2] / D50_WHITE[2]);
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

fn lab_to_xyz_d50(lab: [f64; 3]) -> [f64; 3] {
    let f1 = (lab[0] + 16.0) / 116.0;
    let f0 = lab[1] / 500.0 + f1;
    let f2 = f1 - lab[2] / 200.0;

    let xr = if f0 * f0 * f0 > LAB_EPSILON {
        f0 * f0 * f0
    } else {
        (116.0 * f0 - 16.0) / LAB_KAPPA
    };
    let yr = if lab[0] > LAB_KAPPA * LAB_EPSILON {
        let t = (lab[0] + 16.0) / 116.0;
        t * t * t
    } else {
        lab[0] / LAB_KAPPA
    };
    let zr = if f2 * f2 * f2 > LAB_EPSILON {
        f2 * f2 * f2
    } else {
        (116.0 * f2 - 16.0) / LAB_KAPPA
    };
    [xr * D50_WHITE[0], yr * D50_WHITE[1], zr * D50_WHITE[2]]
}

fn xyz_d65_to_oklab(xyz: [f64; 3]) -> [f64; 3] {
    let lms = mat3_mul_vec(&XYZ_D65_TO_LMS, xyz);
    let cbrt = [lms[0].cbrt(), lms[1].cbrt(), lms[2].cbrt()];
    mat3_mul_vec(&LMS_TO_OKLAB, cbrt)
}

fn oklab_to_xyz_d65(oklab: [f64; 3]) -> [f64; 3] {
    let lms_cbrt = mat3_mul_vec(&OKLAB_TO_LMS_CBRT, oklab);
    let lms = [
        lms_cbrt[0] * lms_cbrt[0] * lms_cbrt[0],
        lms_cbrt[1] * lms_cbrt[1] * lms_cbrt[1],
        lms_cbrt[2] * lms_cbrt[2] * lms_cbrt[2],
    ];
    mat3_mul_vec(&LMS_TO_XYZ_D65, lms)
}

fn rect_to_polar(l: f64, a: f64, b: f64) -> [f64; 3] {
    let c = (a * a + b * b).sqrt();
    let h = if c < 1e-12 {
        0.0
    } else {
        b.atan2(a).to_degrees().rem_euclid(360.0)
    };
    [l, c, h]
}

fn polar_to_rect(l: f64, c: f64, h_deg: f64) -> [f64; 3] {
    let rad = h_deg.to_radians();
    [l, c * rad.cos(), c * rad.sin()]
}

fn srgb_to_hsl(rgb: [f64; 3]) -> [f64; 3] {
    let (r, g, b) = (rgb[0], rgb[1], rgb[2]);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let l = (min + max) * 0.5;
    let (h, s) = if d.abs() < 1e-12 {
        (0.0, 0.0)
    } else {
        let s = if l == 0.0 || l == 1.0 {
            0.0
        } else {
            (max - l) / l.min(1.0 - l)
        };
        let mut h = if (max - r).abs() < 1e-12 {
            (g - b) / d + if g < b { 6.0 } else { 0.0 }
        } else if (max - g).abs() < 1e-12 {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        h *= 60.0;
        if s < 0.0 {
            ((h + 180.0).rem_euclid(360.0), -s)
        } else {
            (h.rem_euclid(360.0), s)
        }
    };
    [h, s * 100.0, l * 100.0]
}

fn hsl_to_srgb(hsl: [f64; 3]) -> [f64; 3] {
    let h = hsl[0].rem_euclid(360.0);
    let s = hsl[1] / 100.0;
    let l = hsl[2] / 100.0;
    let f = |n: f64| -> f64 {
        let k = (n + h / 30.0) % 12.0;
        let a = s * l.min(1.0 - l);
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    [f(0.0), f(8.0), f(4.0)]
}

fn srgb_to_hwb(rgb: [f64; 3]) -> [f64; 3] {
    let hsl = srgb_to_hsl(rgb);
    let white = rgb[0].min(rgb[1]).min(rgb[2]);
    let black = 1.0 - rgb[0].max(rgb[1]).max(rgb[2]);
    [hsl[0], white * 100.0, black * 100.0]
}

fn hwb_to_srgb(hwb: [f64; 3]) -> [f64; 3] {
    let h = hwb[0];
    let w = hwb[1] / 100.0;
    let b = hwb[2] / 100.0;
    if w + b >= 1.0 {
        let gray = w / (w + b);
        return [gray, gray, gray];
    }
    let rgb = hsl_to_srgb([h, 100.0, 50.0]);
    let factor = 1.0 - w - b;
    [
        rgb[0] * factor + w,
        rgb[1] * factor + w,
        rgb[2] * factor + w,
    ]
}

/// Converts any color space into CIE XYZ-D65 as the universal connection space.
fn to_xyz_d65(space: Color5Space, c: [f64; 3]) -> [f64; 3] {
    match space {
        Color5Space::XyzD65 => c,
        Color5Space::XyzD50 => mat3_mul_vec(&D50_TO_D65, c),
        Color5Space::Srgb => {
            let lin = [
                srgb_to_linear_channel(c[0]),
                srgb_to_linear_channel(c[1]),
                srgb_to_linear_channel(c[2]),
            ];
            mat3_mul_vec(&LIN_SRGB_TO_XYZ_D65, lin)
        }
        Color5Space::SrgbLinear => mat3_mul_vec(&LIN_SRGB_TO_XYZ_D65, c),
        Color5Space::DisplayP3 => {
            let lin = [
                srgb_to_linear_channel(c[0]),
                srgb_to_linear_channel(c[1]),
                srgb_to_linear_channel(c[2]),
            ];
            mat3_mul_vec(&LIN_P3_TO_XYZ_D65, lin)
        }
        Color5Space::A98Rgb => {
            let lin = [
                a98_to_linear_channel(c[0]),
                a98_to_linear_channel(c[1]),
                a98_to_linear_channel(c[2]),
            ];
            mat3_mul_vec(&LIN_A98_TO_XYZ_D65, lin)
        }
        Color5Space::ProphotoRgb => {
            let lin = [
                prophoto_to_linear_channel(c[0]),
                prophoto_to_linear_channel(c[1]),
                prophoto_to_linear_channel(c[2]),
            ];
            let d50 = mat3_mul_vec(&LIN_PROPHOTO_TO_XYZ_D50, lin);
            mat3_mul_vec(&D50_TO_D65, d50)
        }
        Color5Space::Rec2020 => {
            let lin = [
                rec2020_to_linear_channel(c[0]),
                rec2020_to_linear_channel(c[1]),
                rec2020_to_linear_channel(c[2]),
            ];
            mat3_mul_vec(&LIN_REC2020_TO_XYZ_D65, lin)
        }
        Color5Space::Lab => mat3_mul_vec(&D50_TO_D65, lab_to_xyz_d50(c)),
        Color5Space::Lch => {
            let lab = polar_to_rect(c[0], c[1], c[2]);
            mat3_mul_vec(&D50_TO_D65, lab_to_xyz_d50(lab))
        }
        Color5Space::Oklab => oklab_to_xyz_d65(c),
        Color5Space::Oklch => oklab_to_xyz_d65(polar_to_rect(c[0], c[1], c[2])),
        Color5Space::Hsl => to_xyz_d65(Color5Space::Srgb, hsl_to_srgb(c)),
        Color5Space::Hwb => to_xyz_d65(Color5Space::Srgb, hwb_to_srgb(c)),
    }
}

/// Converts from CIE XYZ-D65 to any target color space.
fn from_xyz_d65(xyz: [f64; 3], target: Color5Space) -> [f64; 3] {
    match target {
        Color5Space::XyzD65 => xyz,
        Color5Space::XyzD50 => mat3_mul_vec(&D65_TO_D50, xyz),
        Color5Space::SrgbLinear => mat3_mul_vec(&XYZ_D65_TO_LIN_SRGB, xyz),
        Color5Space::Srgb => {
            let lin = mat3_mul_vec(&XYZ_D65_TO_LIN_SRGB, xyz);
            [
                linear_to_srgb_channel(lin[0]),
                linear_to_srgb_channel(lin[1]),
                linear_to_srgb_channel(lin[2]),
            ]
        }
        Color5Space::DisplayP3 => {
            let lin = mat3_mul_vec(&XYZ_D65_TO_LIN_P3, xyz);
            [
                linear_to_srgb_channel(lin[0]),
                linear_to_srgb_channel(lin[1]),
                linear_to_srgb_channel(lin[2]),
            ]
        }
        Color5Space::A98Rgb => {
            let lin = mat3_mul_vec(&XYZ_D65_TO_LIN_A98, xyz);
            [
                linear_to_a98_channel(lin[0]),
                linear_to_a98_channel(lin[1]),
                linear_to_a98_channel(lin[2]),
            ]
        }
        Color5Space::ProphotoRgb => {
            let d50 = mat3_mul_vec(&D65_TO_D50, xyz);
            let lin = mat3_mul_vec(&XYZ_D50_TO_LIN_PROPHOTO, d50);
            [
                linear_to_prophoto_channel(lin[0]),
                linear_to_prophoto_channel(lin[1]),
                linear_to_prophoto_channel(lin[2]),
            ]
        }
        Color5Space::Rec2020 => {
            let lin = mat3_mul_vec(&XYZ_D65_TO_LIN_REC2020, xyz);
            [
                linear_to_rec2020_channel(lin[0]),
                linear_to_rec2020_channel(lin[1]),
                linear_to_rec2020_channel(lin[2]),
            ]
        }
        Color5Space::Lab => xyz_d50_to_lab(mat3_mul_vec(&D65_TO_D50, xyz)),
        Color5Space::Lch => {
            let lab = xyz_d50_to_lab(mat3_mul_vec(&D65_TO_D50, xyz));
            rect_to_polar(lab[0], lab[1], lab[2])
        }
        Color5Space::Oklab => xyz_d65_to_oklab(xyz),
        Color5Space::Oklch => {
            let ok = xyz_d65_to_oklab(xyz);
            rect_to_polar(ok[0], ok[1], ok[2])
        }
        Color5Space::Hsl => srgb_to_hsl(from_xyz_d65(xyz, Color5Space::Srgb)),
        Color5Space::Hwb => srgb_to_hwb(from_xyz_d65(xyz, Color5Space::Srgb)),
    }
}

/// Fast-path direct conversions between closely related spaces, falling back to XYZ-D65 hub.
fn convert_channels(src: Color5Space, c: [f64; 3], dst: Color5Space) -> [f64; 3] {
    match (src, dst) {
        (Color5Space::Srgb, Color5Space::Hsl) => srgb_to_hsl(c),
        (Color5Space::Hsl, Color5Space::Srgb) => hsl_to_srgb(c),
        (Color5Space::Srgb, Color5Space::Hwb) => srgb_to_hwb(c),
        (Color5Space::Hwb, Color5Space::Srgb) => hwb_to_srgb(c),
        (Color5Space::Lab, Color5Space::Lch) | (Color5Space::Oklab, Color5Space::Oklch) => {
            rect_to_polar(c[0], c[1], c[2])
        }
        (Color5Space::Lch, Color5Space::Lab) | (Color5Space::Oklch, Color5Space::Oklab) => {
            polar_to_rect(c[0], c[1], c[2])
        }
        (Color5Space::Srgb, Color5Space::SrgbLinear) => [
            srgb_to_linear_channel(c[0]),
            srgb_to_linear_channel(c[1]),
            srgb_to_linear_channel(c[2]),
        ],
        (Color5Space::SrgbLinear, Color5Space::Srgb) => [
            linear_to_srgb_channel(c[0]),
            linear_to_srgb_channel(c[1]),
            linear_to_srgb_channel(c[2]),
        ],
        (Color5Space::Lab, Color5Space::XyzD50) => lab_to_xyz_d50(c),
        (Color5Space::XyzD50, Color5Space::Lab) => xyz_d50_to_lab(c),
        _ => from_xyz_d65(to_xyz_d65(src, c), dst),
    }
}

// ============================================================================
// Section 5B: CSS Color 5 — color-mix(), Relative Color Syntax, contrast-color()
// ============================================================================

/// CSS Color 5 `color-mix(in <space> [<hue-method> hue]?, <c1> <p1>?, <c2> <p2>?)`.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorMixExpr {
    pub space: Color5Space,
    pub hue_method: HueInterpolationMethod,
    pub first: Box<Color5Expr>,
    pub first_pct: Option<f64>,
    pub second: Box<Color5Expr>,
    pub second_pct: Option<f64>,
}

/// Expression for a single channel or alpha in CSS Color 5 Relative Color Syntax
/// (e.g. `l`, `calc(l + 0.1)`, `calc(alpha * 0.5)`, `none`, `50%`, `120deg`).
#[derive(Debug, Clone, PartialEq)]
pub enum RelativeChannelExpr {
    /// CSS `none` keyword (missing component).
    NoneKeyword,
    /// Constant numeric value.
    Literal(f64),
    /// Percentage literal (scaled according to the target space's channel reference range).
    Percentage(f64),
    /// Angle literal converted to degrees.
    AngleDeg(f64),
    /// Reference to an origin channel identifier (`r`, `g`, `b`, `l`, `c`, `h`, `alpha`, etc.).
    ChannelVar(String),
    /// Binary arithmetic operation (`+`, `-`, `*`, `/`).
    Binary {
        op: RelMathOp,
        lhs: Box<RelativeChannelExpr>,
        rhs: Box<RelativeChannelExpr>,
    },
    /// Unary negation.
    Negate(Box<RelativeChannelExpr>),
    /// Math function (`min`, `max`, `clamp`, `abs`, `sign`, `round`, `sin`, `cos`, `sqrt`).
    Func {
        name: String,
        args: Vec<RelativeChannelExpr>,
    },
}

/// Binary arithmetic operators inside Relative Color Syntax `calc()` expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelMathOp {
    Add,
    Sub,
    Mul,
    Div,
}

impl RelativeChannelExpr {
    /// Evaluates this channel expression against the origin color's named channel bindings.
    pub fn evaluate(
        &self,
        bindings: &HashMap<String, f64>,
        pct_reference: f64,
    ) -> Result<Option<f64>, TypedOmError> {
        match self {
            Self::NoneKeyword => Ok(None),
            Self::Literal(v) => Ok(Some(*v)),
            Self::Percentage(p) => Ok(Some(*p * pct_reference / 100.0)),
            Self::AngleDeg(deg) => Ok(Some(*deg)),
            Self::ChannelVar(name) => {
                let val = bindings.get(name).copied().ok_or_else(|| {
                    TypedOmError::syntax_error(format!(
                        "Unknown relative color channel identifier '{name}'"
                    ))
                })?;
                Ok(Some(val))
            }
            Self::Negate(inner) => Ok(inner.evaluate(bindings, pct_reference)?.map(|v| -v)),
            Self::Binary { op, lhs, rhs } => {
                let a = lhs.evaluate(bindings, pct_reference)?.unwrap_or(0.0);
                let b = rhs.evaluate(bindings, pct_reference)?.unwrap_or(0.0);
                let res = match op {
                    RelMathOp::Add => a + b,
                    RelMathOp::Sub => a - b,
                    RelMathOp::Mul => a * b,
                    RelMathOp::Div => {
                        if b.abs() < 1e-15 {
                            return Err(TypedOmError::range_error(
                                "Division by zero in relative color calc()",
                            ));
                        }
                        a / b
                    }
                };
                Ok(Some(res))
            }
            Self::Func { name, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for arg in args {
                    vals.push(arg.evaluate(bindings, pct_reference)?.unwrap_or(0.0));
                }
                let res = match name.as_str() {
                    "min" if !vals.is_empty() => {
                        vals.into_iter().fold(f64::INFINITY, f64::min)
                    }
                    "max" if !vals.is_empty() => {
                        vals.into_iter().fold(f64::NEG_INFINITY, f64::max)
                    }
                    "clamp" if vals.len() == 3 => vals[1].min(vals[2]).max(vals[0]),
                    "abs" if vals.len() == 1 => vals[0].abs(),
                    "sign" if vals.len() == 1 => {
                        if vals[0] > 0.0 {
                            1.0
                        } else if vals[0] < 0.0 {
                            -1.0
                        } else {
                            0.0
                        }
                    }
                    "round" if vals.len() == 1 => vals[0].round(),
                    "sqrt" if vals.len() == 1 => vals[0].max(0.0).sqrt(),
                    "sin" if vals.len() == 1 => vals[0].to_radians().sin(),
                    "cos" if vals.len() == 1 => vals[0].to_radians().cos(),
                    _ => {
                        return Err(TypedOmError::syntax_error(format!(
                            "Unsupported function '{name}' or invalid arity in relative color calc()"
                        )));
                    }
                };
                Ok(Some(res))
            }
        }
    }
}

/// CSS Color 5 Relative Color Syntax expression
/// (e.g. `oklch(from <origin> calc(l + 0.1) c h / calc(alpha * 0.5))`).
#[derive(Debug, Clone, PartialEq)]
pub struct RelativeColorExpr {
    pub target_space: Color5Space,
    /// When `true`, `rgb(from ...)` exposes `r, g, b` in `[0, 255]` and scales output back to `[0, 1]`.
    pub rgb_255_scale: bool,
    pub origin: Box<Color5Expr>,
    pub channels: [RelativeChannelExpr; 3],
    pub alpha: Option<RelativeChannelExpr>,
}

/// CSS Color 5 `contrast-color(<color>)` expression (with optional custom candidates).
#[derive(Debug, Clone, PartialEq)]
pub struct ContrastColorExpr {
    pub background: Box<Color5Expr>,
    pub candidates: Vec<Color5Expr>,
}

/// Recursive AST of CSS Color 4 & 5 expressions.
#[derive(Debug, Clone, PartialEq)]
pub enum Color5Expr {
    Literal(Color5Value),
    Mix(ColorMixExpr),
    Relative(RelativeColorExpr),
    Contrast(ContrastColorExpr),
    LightDark {
        light: Box<Color5Expr>,
        dark: Box<Color5Expr>,
    },
}

/// Evaluator and parser for CSS Color 4 & 5 (`color-mix()`, Relative Color Syntax,
/// `contrast-color()`, `light-dark()`, WCAG 2.1 luminance & APCA contrast).
pub struct Color5Evaluator;

impl Color5Evaluator {
    /// Parses a CSS Color 4/5 expression string into a `Color5Expr` AST.
    pub fn parse_expr(input: &str) -> Result<Color5Expr, TypedOmError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(TypedOmError::syntax_error("Empty CSS color string"));
        }

        // Hex colors (#rgb, #rgba, #rrggbb, #rrggbbaa)
        if let Some(hex) = trimmed.strip_prefix('#') {
            return Ok(Color5Expr::Literal(parse_hex_color(hex)?));
        }

        let lower = trimmed.to_ascii_lowercase();

        // Named colors
        if !lower.contains('(') {
            return Ok(Color5Expr::Literal(parse_named_color(&lower)?));
        }

        // Functional notations
        let open = trimmed.find('(').ok_or_else(|| {
            TypedOmError::syntax_error(format!("Malformed color function '{trimmed}'"))
        })?;
        if !trimmed.ends_with(')') {
            return Err(TypedOmError::syntax_error(format!(
                "Missing closing ')' in color expression '{trimmed}'"
            )));
        }
        let fn_name = trimmed[..open].trim().to_ascii_lowercase();
        let inner = trimmed[open + 1..trimmed.len() - 1].trim();

        match fn_name.as_str() {
            "color-mix" => Ok(Color5Expr::Mix(parse_color_mix(inner)?)),
            "contrast-color" => Ok(Color5Expr::Contrast(parse_contrast_color(inner)?)),
            "light-dark" => {
                let args = split_top_level_commas(inner);
                if args.len() != 2 {
                    return Err(TypedOmError::syntax_error(
                        "light-dark() requires exactly 2 color arguments",
                    ));
                }
                Ok(Color5Expr::LightDark {
                    light: Box::new(Self::parse_expr(&args[0])?),
                    dark: Box::new(Self::parse_expr(&args[1])?),
                })
            }
            "rgb" | "rgba" => parse_rgb_or_relative(inner),
            "hsl" | "hsla" => parse_hsl_or_relative(inner),
            "hwb" => parse_hwb_or_relative(inner),
            "lab" => parse_lab_or_relative(inner, false),
            "oklab" => parse_lab_or_relative(inner, true),
            "lch" => parse_lch_or_relative(inner, false),
            "oklch" => parse_lch_or_relative(inner, true),
            "color" => parse_color_fn_or_relative(inner),
            other => Err(TypedOmError::syntax_error(format!(
                "Unknown CSS color function '{other}()'"
            ))),
        }
    }

    /// Evaluates a `Color5Expr` using light color scheme by default.
    pub fn evaluate(expr: &Color5Expr) -> Result<Color5Value, TypedOmError> {
        Self::evaluate_with_scheme(expr, false)
    }

    /// Evaluates a `Color5Expr`, resolving `light-dark()` according to `prefers_dark`.
    pub fn evaluate_with_scheme(
        expr: &Color5Expr,
        prefers_dark: bool,
    ) -> Result<Color5Value, TypedOmError> {
        match expr {
            Color5Expr::Literal(c) => Ok(*c),
            Color5Expr::LightDark { light, dark } => {
                if prefers_dark {
                    Self::evaluate_with_scheme(dark, prefers_dark)
                } else {
                    Self::evaluate_with_scheme(light, prefers_dark)
                }
            }
            Color5Expr::Mix(mix) => {
                let c1 = Self::evaluate_with_scheme(&mix.first, prefers_dark)?;
                let c2 = Self::evaluate_with_scheme(&mix.second, prefers_dark)?;
                Self::mix_colors(
                    mix.space,
                    mix.hue_method,
                    &c1,
                    mix.first_pct,
                    &c2,
                    mix.second_pct,
                )
            }
            Color5Expr::Relative(rel) => {
                let origin = Self::evaluate_with_scheme(&rel.origin, prefers_dark)?;
                Self::evaluate_relative(rel, &origin)
            }
            Color5Expr::Contrast(contrast) => {
                let bg = Self::evaluate_with_scheme(&contrast.background, prefers_dark)?;
                if contrast.candidates.is_empty() {
                    Ok(Self::contrast_color(&bg))
                } else {
                    let mut eval_candidates = Vec::with_capacity(contrast.candidates.len());
                    for cand in &contrast.candidates {
                        eval_candidates.push(Self::evaluate_with_scheme(cand, prefers_dark)?);
                    }
                    Ok(Self::best_contrast_candidate(&bg, &eval_candidates))
                }
            }
        }
    }

    /// Convenience helper: parses and evaluates a CSS Color 4/5 expression string.
    pub fn evaluate_str(input: &str) -> Result<Color5Value, TypedOmError> {
        let expr = Self::parse_expr(input)?;
        Self::evaluate(&expr)
    }

    /// Evaluates CSS Color 5 `color-mix()` percentage normalization and premultiplied alpha mixing.
    pub fn mix_colors(
        space: Color5Space,
        hue_method: HueInterpolationMethod,
        c1: &Color5Value,
        p1: Option<f64>,
        c2: &Color5Value,
        p2: Option<f64>,
    ) -> Result<Color5Value, TypedOmError> {
        let (norm_p1, norm_p2, alpha_multiplier) = normalize_mix_percentages(p1, p2)?;
        let mut mixed =
            Self::interpolate_pair(space, hue_method, c1, c2, norm_p1, norm_p2)?;
        if (alpha_multiplier - 1.0).abs() > 1e-12 {
            mixed.alpha = mixed.alpha.map(|a| (a * alpha_multiplier).clamp(0.0, 1.0));
        }
        Ok(mixed)
    }

    /// Premultiplied-alpha interpolation between two colors in `space` with weights `w1_pct` and `w2_pct`
    /// summing to `100.0`.
    pub fn interpolate_pair(
        space: Color5Space,
        hue_method: HueInterpolationMethod,
        c1: &Color5Value,
        c2: &Color5Value,
        w1_pct: f64,
        w2_pct: f64,
    ) -> Result<Color5Value, TypedOmError> {
        let a_col = c1.convert_to(space);
        let b_col = c2.convert_to(space);

        let t = w2_pct / (w1_pct + w2_pct);
        let t1 = 1.0 - t;
        let t2 = t;

        // Interpolate alpha with missing (`none`) carry-forward per CSS Color 4 §12.2
        let (alpha_out, a1, a2) = match (a_col.alpha, b_col.alpha) {
            (None, None) => (None, 1.0, 1.0),
            (Some(v1), None) => (Some(v1), v1, v1),
            (None, Some(v2)) => (Some(v2), v2, v2),
            (Some(v1), Some(v2)) => {
                let interp = (v1 * t1 + v2 * t2).clamp(0.0, 1.0);
                (Some(interp), v1, v2)
            }
        };

        let hue_idx = space.hue_channel_index();
        let mut out_ch = [None, None, None];

        for (i, slot) in out_ch.iter_mut().enumerate() {
            *slot = match (a_col.channels[i], b_col.channels[i]) {
                (None, None) => None,
                (Some(v1), None) => Some(v1),
                (None, Some(v2)) => Some(v2),
                (Some(v1), Some(v2)) => {
                    if hue_idx == Some(i) {
                        // Hue is NOT premultiplied by alpha per CSS Color 4 §12.3
                        Some(hue_method.interpolate(v1, v2, t2))
                    } else {
                        let premul = v1 * a1 * t1 + v2 * a2 * t2;
                        let denom = a1 * t1 + a2 * t2;
                        if denom.abs() > 1e-12 {
                            Some(premul / denom)
                        } else {
                            Some(v1 * t1 + v2 * t2)
                        }
                    }
                }
            };
        }

        Ok(Color5Value {
            space,
            channels: out_ch,
            alpha: alpha_out,
        })
    }

    fn evaluate_relative(
        rel: &RelativeColorExpr,
        origin: &Color5Value,
    ) -> Result<Color5Value, TypedOmError> {
        let converted = origin.convert_to(rel.target_space);
        let ch_vals = converted.resolved_channels();
        let alpha_val = converted.resolved_alpha();
        let names = rel.target_space.channel_names();

        let mut bindings = HashMap::new();
        for i in 0..3 {
            let bound = if rel.rgb_255_scale {
                ch_vals[i] * 255.0
            } else {
                ch_vals[i]
            };
            bindings.insert(names[i].to_string(), bound);
        }
        bindings.insert("alpha".to_string(), alpha_val);

        let refs = percentage_references(rel.target_space, rel.rgb_255_scale);
        let mut out_ch = [None, None, None];
        for i in 0..3 {
            let evaluated = rel.channels[i].evaluate(&bindings, refs[i])?;
            out_ch[i] = evaluated.map(|v| if rel.rgb_255_scale { v / 255.0 } else { v });
        }

        let out_alpha = match &rel.alpha {
            Some(expr) => expr
                .evaluate(&bindings, 1.0)?
                .map(|a| a.clamp(0.0, 1.0)),
            None => converted.alpha,
        };

        Ok(Color5Value {
            space: rel.target_space,
            channels: out_ch,
            alpha: out_alpha,
        })
    }

    /// Computes exact WCAG 2.1 relative luminance `L` in `[0.0, 1.0]`.
    pub fn wcag_relative_luminance(color: &Color5Value) -> f64 {
        let lin = color.convert_to(Color5Space::SrgbLinear);
        let [r, g, b] = lin.resolved_channels();
        let rc = r.clamp(0.0, 1.0);
        let gc = g.clamp(0.0, 1.0);
        let bc = b.clamp(0.0, 1.0);
        0.2126 * rc + 0.7152 * gc + 0.0722 * bc
    }

    /// Computes WCAG 2.1 contrast ratio in `[1.0, 21.0]`.
    pub fn wcag_contrast_ratio(c1: &Color5Value, c2: &Color5Value) -> f64 {
        let l1 = Self::wcag_relative_luminance(c1);
        let l2 = Self::wcag_relative_luminance(c2);
        let (lighter, darker) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (lighter + 0.05) / (darker + 0.05)
    }

    /// Computes APCA (Accessible Perceptual Contrast Algorithm) lightness contrast `Lc`
    /// (positive for dark text on light background, negative for light text on dark background).
    pub fn apca_contrast_lc(text: &Color5Value, background: &Color5Value) -> f64 {
        let y_txt = apca_luminance(text);
        let y_bg = apca_luminance(background);
        let soft_clamp = |y: f64| -> f64 {
            if y >= 0.022 {
                y
            } else {
                y + (0.022 - y).powf(1.414)
            }
        };
        let yt = soft_clamp(y_txt);
        let yb = soft_clamp(y_bg);
        if (yb - yt).abs() < 0.0005 {
            return 0.0;
        }
        if yb > yt {
            let sapc = (yb.powf(0.56) - yt.powf(0.57)) * 1.14;
            if sapc < 0.1 {
                0.0
            } else {
                (sapc - 0.027) * 100.0
            }
        } else {
            let sapc = (yb.powf(0.65) - yt.powf(0.62)) * 1.14;
            if sapc > -0.1 {
                0.0
            } else {
                (sapc + 0.027) * 100.0
            }
        }
    }

    /// W3C CSS Color 5 `contrast-color(<color>)`: returns either white or black,
    /// whichever achieves higher WCAG 2.1 contrast against `bg`.
    pub fn contrast_color(bg: &Color5Value) -> Color5Value {
        let white = Color5Value::srgb(1.0, 1.0, 1.0, 1.0);
        let black = Color5Value::srgb(0.0, 0.0, 0.0, 1.0);
        if Self::wcag_contrast_ratio(&white, bg) >= Self::wcag_contrast_ratio(&black, bg) {
            white
        } else {
            black
        }
    }

    /// Selects the candidate color with the highest WCAG 2.1 contrast ratio against `bg`.
    pub fn best_contrast_candidate(bg: &Color5Value, candidates: &[Color5Value]) -> Color5Value {
        candidates
            .iter()
            .copied()
            .max_by(|a, b| {
                Self::wcag_contrast_ratio(a, bg).total_cmp(&Self::wcag_contrast_ratio(b, bg))
            })
            .unwrap_or_else(|| Self::contrast_color(bg))
    }
}

fn apca_luminance(color: &Color5Value) -> f64 {
    let srgb = color.convert_to(Color5Space::Srgb);
    let [r, g, b] = srgb.resolved_channels();
    0.2126729 * r.clamp(0.0, 1.0).powf(2.4)
        + 0.7151522 * g.clamp(0.0, 1.0).powf(2.4)
        + 0.0721750 * b.clamp(0.0, 1.0).powf(2.4)
}

fn percentage_references(space: Color5Space, rgb_255: bool) -> [f64; 3] {
    match space {
        Color5Space::Srgb if rgb_255 => [255.0, 255.0, 255.0],
        Color5Space::Srgb
        | Color5Space::SrgbLinear
        | Color5Space::DisplayP3
        | Color5Space::A98Rgb
        | Color5Space::ProphotoRgb
        | Color5Space::Rec2020
        | Color5Space::XyzD50
        | Color5Space::XyzD65 => [1.0, 1.0, 1.0],
        Color5Space::Lab => [100.0, 125.0, 125.0],
        Color5Space::Lch => [100.0, 150.0, 360.0],
        Color5Space::Oklab => [1.0, 0.4, 0.4],
        Color5Space::Oklch => [1.0, 0.4, 360.0],
        Color5Space::Hsl | Color5Space::Hwb => [360.0, 100.0, 100.0],
    }
}

fn normalize_mix_percentages(
    p1: Option<f64>,
    p2: Option<f64>,
) -> Result<(f64, f64, f64), TypedOmError> {
    if let Some(v) = p1
        && !(0.0..=100.0).contains(&v)
    {
        return Err(TypedOmError::range_error(format!(
            "color-mix() percentage {v}% out of [0%, 100%] range"
        )));
    }
    if let Some(v) = p2
        && !(0.0..=100.0).contains(&v)
    {
        return Err(TypedOmError::range_error(format!(
            "color-mix() percentage {v}% out of [0%, 100%] range"
        )));
    }

    let (mut w1, mut w2) = match (p1, p2) {
        (None, None) => (50.0, 50.0),
        (Some(a), None) => (a, 100.0 - a),
        (None, Some(b)) => (100.0 - b, b),
        (Some(a), Some(b)) => (a, b),
    };

    let sum = w1 + w2;
    if sum <= 1e-12 {
        return Err(TypedOmError::syntax_error(
            "color-mix() percentages sum to 0%",
        ));
    }

    let alpha_multiplier = if sum < 100.0 {
        w1 = (w1 / sum) * 100.0;
        w2 = (w2 / sum) * 100.0;
        sum / 100.0
    } else if sum > 100.0 {
        w1 = (w1 / sum) * 100.0;
        w2 = (w2 / sum) * 100.0;
        1.0
    } else {
        1.0
    };

    Ok((w1, w2, alpha_multiplier))
}

// ---- CSS Color 4/5 Parsing Helpers ----

fn parse_hex_color(hex: &str) -> Result<Color5Value, TypedOmError> {
    let bytes = hex.as_bytes();
    let hex_nibble = |b: u8| -> Result<u8, TypedOmError> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(TypedOmError::syntax_error(format!("Invalid hex digit in '#{hex}'"))),
        }
    };
    let pair = |hi: u8, lo: u8| -> Result<u8, TypedOmError> {
        Ok((hex_nibble(hi)? << 4) | hex_nibble(lo)?)
    };

    match bytes.len() {
        3 => {
            let r = pair(bytes[0], bytes[0])?;
            let g = pair(bytes[1], bytes[1])?;
            let b = pair(bytes[2], bytes[2])?;
            Ok(Color5Value::srgb_u8(r, g, b, 255))
        }
        4 => {
            let r = pair(bytes[0], bytes[0])?;
            let g = pair(bytes[1], bytes[1])?;
            let b = pair(bytes[2], bytes[2])?;
            let a = pair(bytes[3], bytes[3])?;
            Ok(Color5Value::srgb_u8(r, g, b, a))
        }
        6 => {
            let r = pair(bytes[0], bytes[1])?;
            let g = pair(bytes[2], bytes[3])?;
            let b = pair(bytes[4], bytes[5])?;
            Ok(Color5Value::srgb_u8(r, g, b, 255))
        }
        8 => {
            let r = pair(bytes[0], bytes[1])?;
            let g = pair(bytes[2], bytes[3])?;
            let b = pair(bytes[4], bytes[5])?;
            let a = pair(bytes[6], bytes[7])?;
            Ok(Color5Value::srgb_u8(r, g, b, a))
        }
        _ => Err(TypedOmError::syntax_error(format!(
            "Hex color '#{hex}' must have 3, 4, 6, or 8 digits"
        ))),
    }
}

fn parse_named_color(name: &str) -> Result<Color5Value, TypedOmError> {
    let rgb = match name {
        "transparent" => return Ok(Color5Value::srgb(0.0, 0.0, 0.0, 0.0)),
        "black" => (0, 0, 0),
        "white" => (255, 255, 255),
        "red" => (255, 0, 0),
        "lime" => (0, 255, 0),
        "blue" => (0, 0, 255),
        "yellow" => (255, 255, 0),
        "cyan" | "aqua" => (0, 255, 255),
        "magenta" | "fuchsia" => (255, 0, 255),
        "silver" => (192, 192, 192),
        "gray" | "grey" => (128, 128, 128),
        "maroon" => (128, 0, 0),
        "olive" => (128, 128, 0),
        "green" => (0, 128, 0),
        "purple" => (128, 0, 128),
        "teal" => (0, 128, 128),
        "navy" => (0, 0, 128),
        "orange" => (255, 165, 0),
        "rebeccapurple" => (102, 51, 153),
        "coral" => (255, 127, 80),
        "crimson" => (220, 20, 60),
        "gold" => (255, 215, 0),
        "indigo" => (75, 0, 130),
        "violet" => (238, 130, 238),
        "pink" => (255, 192, 203),
        "hotpink" => (255, 105, 180),
        "deeppink" => (255, 20, 147),
        "tomato" => (255, 99, 71),
        "salmon" => (250, 128, 114),
        "turquoise" => (64, 224, 208),
        "skyblue" => (135, 206, 235),
        "steelblue" => (70, 130, 180),
        "royalblue" => (65, 105, 225),
        "dodgerblue" => (30, 144, 255),
        "cornflowerblue" => (100, 149, 237),
        "midnightblue" => (25, 25, 112),
        "forestgreen" => (34, 139, 34),
        "seagreen" => (46, 139, 87),
        "springgreen" => (0, 255, 127),
        "chartreuse" => (127, 255, 0),
        "khaki" => (240, 230, 140),
        "brown" => (165, 42, 42),
        "chocolate" => (210, 105, 30),
        "sienna" => (160, 82, 45),
        "tan" => (210, 180, 140),
        "beige" => (245, 245, 220),
        "ivory" => (255, 255, 240),
        "linen" => (250, 240, 230),
        "lavender" => (230, 230, 250),
        "plum" => (221, 160, 221),
        "orchid" => (218, 112, 214),
        "slategray" | "slategrey" => (112, 128, 144),
        "darkgray" | "darkgrey" => (169, 169, 169),
        "lightgray" | "lightgrey" => (211, 211, 211),
        "dimgray" | "dimgrey" => (105, 105, 105),
        "whitesmoke" => (245, 245, 245),
        "snow" => (255, 250, 250),
        _ => {
            return Err(TypedOmError::syntax_error(format!(
                "Unknown CSS named color '{name}'"
            )));
        }
    };
    Ok(Color5Value::srgb_u8(rgb.0, rgb.1, rgb.2, 255))
}

fn parse_color_mix(inner: &str) -> Result<ColorMixExpr, TypedOmError> {
    let args = split_top_level_commas(inner);
    if args.len() != 3 {
        return Err(TypedOmError::syntax_error(format!(
            "color-mix() expects 3 comma-separated arguments, got {}",
            args.len()
        )));
    }
    let method_tokens = split_top_level_whitespace(&args[0]);
    if method_tokens.len() < 2 || !method_tokens[0].eq_ignore_ascii_case("in") {
        return Err(TypedOmError::syntax_error(format!(
            "color-mix() first argument must start with 'in <color-space>', got '{}'",
            args[0]
        )));
    }
    let space = Color5Space::parse(&method_tokens[1])?;
    let hue_method = if method_tokens.len() == 2 {
        HueInterpolationMethod::Shorter
    } else if method_tokens.len() == 4 && method_tokens[3].eq_ignore_ascii_case("hue") {
        if !space.is_polar() {
            return Err(TypedOmError::syntax_error(format!(
                "Hue interpolation method is only valid for polar spaces, not '{space}'"
            )));
        }
        HueInterpolationMethod::parse(&method_tokens[2])?
    } else {
        return Err(TypedOmError::syntax_error(format!(
            "Invalid color-mix() interpolation method '{}'",
            args[0]
        )));
    };

    let (first, first_pct) = parse_mix_stop(&args[1])?;
    let (second, second_pct) = parse_mix_stop(&args[2])?;

    Ok(ColorMixExpr {
        space,
        hue_method,
        first: Box::new(first),
        first_pct,
        second: Box::new(second),
        second_pct,
    })
}

fn parse_mix_stop(raw: &str) -> Result<(Color5Expr, Option<f64>), TypedOmError> {
    let tokens = split_top_level_whitespace(raw);
    if tokens.is_empty() || tokens.len() > 2 {
        return Err(TypedOmError::syntax_error(format!(
            "Invalid color-mix() stop '{raw}'"
        )));
    }
    if tokens.len() == 1 {
        return Ok((Color5Evaluator::parse_expr(&tokens[0])?, None));
    }
    // CSS Color 5 allows either `<color> <percentage>` or `<percentage> <color>`
    if let Some(pct) = try_parse_percent(&tokens[1]) {
        Ok((Color5Evaluator::parse_expr(&tokens[0])?, Some(pct)))
    } else if let Some(pct) = try_parse_percent(&tokens[0]) {
        Ok((Color5Evaluator::parse_expr(&tokens[1])?, Some(pct)))
    } else {
        Err(TypedOmError::syntax_error(format!(
            "Expected percentage in color-mix() stop '{raw}'"
        )))
    }
}

fn try_parse_percent(token: &str) -> Option<f64> {
    token.strip_suffix('%').and_then(|n| n.trim().parse::<f64>().ok())
}

fn parse_contrast_color(inner: &str) -> Result<ContrastColorExpr, TypedOmError> {
    let args = split_top_level_commas(inner);
    if args.is_empty() {
        return Err(TypedOmError::syntax_error(
            "contrast-color() requires a background color argument",
        ));
    }
    let background = Box::new(Color5Evaluator::parse_expr(&args[0])?);
    let mut candidates = Vec::new();
    for arg in &args[1..] {
        candidates.push(Color5Evaluator::parse_expr(arg)?);
    }
    Ok(ContrastColorExpr {
        background,
        candidates,
    })
}

/// Splits `<channels> [/ <alpha>]` at top-level parenthesis depth.
fn split_top_level_slash(input: &str) -> Result<(&str, Option<&str>), TypedOmError> {
    let mut depth = 0usize;
    let mut slash_pos = None;
    for (i, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '/' if depth == 0 => {
                if slash_pos.is_some() {
                    return Err(TypedOmError::syntax_error(
                        "Multiple '/' separators in color function",
                    ));
                }
                slash_pos = Some(i);
            }
            _ => {}
        }
    }
    match slash_pos {
        Some(idx) => Ok((input[..idx].trim(), Some(input[idx + 1..].trim()))),
        None => Ok((input.trim(), None)),
    }
}

fn parse_optional_alpha(raw: Option<&str>) -> Result<Option<f64>, TypedOmError> {
    let Some(s) = raw else {
        return Ok(Some(1.0));
    };
    let t = s.trim();
    if t.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    if let Some(pct) = try_parse_percent(t) {
        return Ok(Some((pct / 100.0).clamp(0.0, 1.0)));
    }
    let v: f64 = t.parse().map_err(|_| {
        TypedOmError::syntax_error(format!("Invalid alpha component '{t}'"))
    })?;
    Ok(Some(v.clamp(0.0, 1.0)))
}

fn parse_channel_or_none(raw: &str, pct_scale: f64, is_angle: bool) -> Result<Option<f64>, TypedOmError> {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    if is_angle {
        let uv = CssUnitValue::parse(t)?;
        let deg = match uv.unit {
            CssUnit::Number => uv.value,
            CssUnit::Deg | CssUnit::Rad | CssUnit::Grad | CssUnit::Turn => uv.to_degrees()?,
            _ => {
                return Err(TypedOmError::syntax_error(format!(
                    "Expected angle or number for hue, got '{t}'"
                )));
            }
        };
        return Ok(Some(deg.rem_euclid(360.0)));
    }
    if let Some(pct) = try_parse_percent(t) {
        return Ok(Some(pct * pct_scale / 100.0));
    }
    let v: f64 = t.parse().map_err(|_| {
        TypedOmError::syntax_error(format!("Invalid numeric channel '{t}'"))
    })?;
    Ok(Some(v))
}

fn parse_relative_syntax(
    target_space: Color5Space,
    rgb_255_scale: bool,
    after_from: &str,
) -> Result<Color5Expr, TypedOmError> {
    let (lhs, alpha_raw) = split_top_level_slash(after_from)?;
    let tokens = split_top_level_whitespace(lhs);
    if tokens.len() != 4 {
        return Err(TypedOmError::syntax_error(format!(
            "Relative color syntax expects '<origin> <c1> <c2> <c3>', got {} tokens in '{after_from}'",
            tokens.len()
        )));
    }
    let origin = Box::new(Color5Evaluator::parse_expr(&tokens[0])?);
    let c0 = parse_relative_channel_expr(&tokens[1])?;
    let c1 = parse_relative_channel_expr(&tokens[2])?;
    let c2 = parse_relative_channel_expr(&tokens[3])?;
    let alpha = match alpha_raw {
        Some(a) => Some(parse_relative_channel_expr(a)?),
        None => None,
    };

    Ok(Color5Expr::Relative(RelativeColorExpr {
        target_space,
        rgb_255_scale,
        origin,
        channels: [c0, c1, c2],
        alpha,
    }))
}

fn parse_rgb_or_relative(inner: &str) -> Result<Color5Expr, TypedOmError> {
    let tokens_check = split_top_level_whitespace(inner);
    if tokens_check
        .first()
        .is_some_and(|t| t.eq_ignore_ascii_case("from"))
    {
        let after_from = inner.trim()[4..].trim();
        return parse_relative_syntax(Color5Space::Srgb, true, after_from);
    }

    // Legacy comma syntax: rgb(255, 0, 128) or rgba(255, 0, 128, 0.5)
    if inner.contains(',') {
        let parts = split_top_level_commas(inner);
        if parts.len() != 3 && parts.len() != 4 {
            return Err(TypedOmError::syntax_error(
                "Legacy rgb()/rgba() expects 3 or 4 comma-separated arguments",
            ));
        }
        let r = parse_channel_or_none(&parts[0], 255.0, false)?.map(|v| v / 255.0);
        let g = parse_channel_or_none(&parts[1], 255.0, false)?.map(|v| v / 255.0);
        let b = parse_channel_or_none(&parts[2], 255.0, false)?.map(|v| v / 255.0);
        let a = parse_optional_alpha(parts.get(3).map(String::as_str))?;
        return Ok(Color5Expr::Literal(Color5Value::with_optional(
            Color5Space::Srgb,
            [r, g, b],
            a,
        )));
    }

    let (lhs, alpha_raw) = split_top_level_slash(inner)?;
    let parts = split_top_level_whitespace(lhs);
    if parts.len() != 3 {
        return Err(TypedOmError::syntax_error(
            "Modern rgb() expects 3 space-separated channel arguments",
        ));
    }
    let r = parse_channel_or_none(&parts[0], 255.0, false)?.map(|v| v / 255.0);
    let g = parse_channel_or_none(&parts[1], 255.0, false)?.map(|v| v / 255.0);
    let b = parse_channel_or_none(&parts[2], 255.0, false)?.map(|v| v / 255.0);
    let a = parse_optional_alpha(alpha_raw)?;
    Ok(Color5Expr::Literal(Color5Value::with_optional(
        Color5Space::Srgb,
        [r, g, b],
        a,
    )))
}

fn parse_hsl_or_relative(inner: &str) -> Result<Color5Expr, TypedOmError> {
    let tokens_check = split_top_level_whitespace(inner);
    if tokens_check
        .first()
        .is_some_and(|t| t.eq_ignore_ascii_case("from"))
    {
        let after_from = inner.trim()[4..].trim();
        return parse_relative_syntax(Color5Space::Hsl, false, after_from);
    }

    let (parts, alpha) = if inner.contains(',') {
        let p = split_top_level_commas(inner);
        if p.len() != 3 && p.len() != 4 {
            return Err(TypedOmError::syntax_error("hsl() expects 3 or 4 arguments"));
        }
        let a = parse_optional_alpha(p.get(3).map(String::as_str))?;
        (p[..3].to_vec(), a)
    } else {
        let (lhs, a_raw) = split_top_level_slash(inner)?;
        let p = split_top_level_whitespace(lhs);
        if p.len() != 3 {
            return Err(TypedOmError::syntax_error("hsl() expects 3 channel arguments"));
        }
        (p, parse_optional_alpha(a_raw)?)
    };

    let h = parse_channel_or_none(&parts[0], 360.0, true)?;
    let s = parse_channel_or_none(&parts[1], 100.0, false)?;
    let l = parse_channel_or_none(&parts[2], 100.0, false)?;
    Ok(Color5Expr::Literal(Color5Value::with_optional(
        Color5Space::Hsl,
        [h, s, l],
        alpha,
    )))
}

fn parse_hwb_or_relative(inner: &str) -> Result<Color5Expr, TypedOmError> {
    let tokens_check = split_top_level_whitespace(inner);
    if tokens_check
        .first()
        .is_some_and(|t| t.eq_ignore_ascii_case("from"))
    {
        let after_from = inner.trim()[4..].trim();
        return parse_relative_syntax(Color5Space::Hwb, false, after_from);
    }
    let (lhs, a_raw) = split_top_level_slash(inner)?;
    let parts = split_top_level_whitespace(lhs);
    if parts.len() != 3 {
        return Err(TypedOmError::syntax_error("hwb() expects 3 channel arguments"));
    }
    let h = parse_channel_or_none(&parts[0], 360.0, true)?;
    let w = parse_channel_or_none(&parts[1], 100.0, false)?;
    let b = parse_channel_or_none(&parts[2], 100.0, false)?;
    let alpha = parse_optional_alpha(a_raw)?;
    Ok(Color5Expr::Literal(Color5Value::with_optional(
        Color5Space::Hwb,
        [h, w, b],
        alpha,
    )))
}

fn parse_lab_or_relative(inner: &str, is_oklab: bool) -> Result<Color5Expr, TypedOmError> {
    let space = if is_oklab {
        Color5Space::Oklab
    } else {
        Color5Space::Lab
    };
    let tokens_check = split_top_level_whitespace(inner);
    if tokens_check
        .first()
        .is_some_and(|t| t.eq_ignore_ascii_case("from"))
    {
        let after_from = inner.trim()[4..].trim();
        return parse_relative_syntax(space, false, after_from);
    }
    let (lhs, a_raw) = split_top_level_slash(inner)?;
    let parts = split_top_level_whitespace(lhs);
    if parts.len() != 3 {
        return Err(TypedOmError::syntax_error(format!(
            "{space}() expects 3 channel arguments"
        )));
    }
    let (l_scale, ab_scale) = if is_oklab { (1.0, 0.4) } else { (100.0, 125.0) };
    let l = parse_channel_or_none(&parts[0], l_scale, false)?;
    let a = parse_channel_or_none(&parts[1], ab_scale, false)?;
    let b = parse_channel_or_none(&parts[2], ab_scale, false)?;
    let alpha = parse_optional_alpha(a_raw)?;
    Ok(Color5Expr::Literal(Color5Value::with_optional(
        space,
        [l, a, b],
        alpha,
    )))
}

fn parse_lch_or_relative(inner: &str, is_oklch: bool) -> Result<Color5Expr, TypedOmError> {
    let space = if is_oklch {
        Color5Space::Oklch
    } else {
        Color5Space::Lch
    };
    let tokens_check = split_top_level_whitespace(inner);
    if tokens_check
        .first()
        .is_some_and(|t| t.eq_ignore_ascii_case("from"))
    {
        let after_from = inner.trim()[4..].trim();
        return parse_relative_syntax(space, false, after_from);
    }
    let (lhs, a_raw) = split_top_level_slash(inner)?;
    let parts = split_top_level_whitespace(lhs);
    if parts.len() != 3 {
        return Err(TypedOmError::syntax_error(format!(
            "{space}() expects 3 channel arguments"
        )));
    }
    let (l_scale, c_scale) = if is_oklch { (1.0, 0.4) } else { (100.0, 150.0) };
    let l = parse_channel_or_none(&parts[0], l_scale, false)?;
    let c = parse_channel_or_none(&parts[1], c_scale, false)?.map(|v| v.max(0.0));
    let h = parse_channel_or_none(&parts[2], 360.0, true)?;
    let alpha = parse_optional_alpha(a_raw)?;
    Ok(Color5Expr::Literal(Color5Value::with_optional(
        space,
        [l, c, h],
        alpha,
    )))
}

fn parse_color_fn_or_relative(inner: &str) -> Result<Color5Expr, TypedOmError> {
    let (lhs, a_raw) = split_top_level_slash(inner)?;
    let parts = split_top_level_whitespace(lhs);
    if parts.first().is_some_and(|t| t.eq_ignore_ascii_case("from")) {
        // color(from <origin> <space> <c1> <c2> <c3> [/ <alpha>])
        if parts.len() != 6 {
            return Err(TypedOmError::syntax_error(
                "Relative color() expects 'from <origin> <space> <c1> <c2> <c3>'",
            ));
        }
        let origin = Box::new(Color5Evaluator::parse_expr(&parts[1])?);
        let space = Color5Space::parse(&parts[2])?;
        let c0 = parse_relative_channel_expr(&parts[3])?;
        let c1 = parse_relative_channel_expr(&parts[4])?;
        let c2 = parse_relative_channel_expr(&parts[5])?;
        let alpha = match a_raw {
            Some(a) => Some(parse_relative_channel_expr(a)?),
            None => None,
        };
        return Ok(Color5Expr::Relative(RelativeColorExpr {
            target_space: space,
            rgb_255_scale: false,
            origin,
            channels: [c0, c1, c2],
            alpha,
        }));
    }

    if parts.len() != 4 {
        return Err(TypedOmError::syntax_error(
            "color() expects '<space> <c1> <c2> <c3>'",
        ));
    }
    let space = Color5Space::parse(&parts[0])?;
    let c0 = parse_channel_or_none(&parts[1], 1.0, false)?;
    let c1 = parse_channel_or_none(&parts[2], 1.0, false)?;
    let c2 = parse_channel_or_none(&parts[3], 1.0, false)?;
    let alpha = parse_optional_alpha(a_raw)?;
    Ok(Color5Expr::Literal(Color5Value::with_optional(
        space,
        [c0, c1, c2],
        alpha,
    )))
}

/// Parses a single Relative Color Syntax channel expression (`l`, `none`, `calc(l + 0.1)`, etc.).
pub fn parse_relative_channel_expr(input: &str) -> Result<RelativeChannelExpr, TypedOmError> {
    let mut parser = RelExprParser::new(input);
    let expr = parser.parse_sum()?;
    parser.skip_ws();
    if !parser.is_eof() {
        return Err(TypedOmError::syntax_error(format!(
            "Unexpected trailing tokens in relative color expression: '{}'",
            parser.remaining()
        )));
    }
    Ok(expr)
}

struct RelExprParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> RelExprParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn remaining(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_sum(&mut self) -> Result<RelativeChannelExpr, TypedOmError> {
        let mut lhs = self.parse_product()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    let rhs = self.parse_product()?;
                    lhs = RelativeChannelExpr::Binary {
                        op: RelMathOp::Add,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    };
                }
                Some(b'-') => {
                    self.pos += 1;
                    let rhs = self.parse_product()?;
                    lhs = RelativeChannelExpr::Binary {
                        op: RelMathOp::Sub,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    };
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_product(&mut self) -> Result<RelativeChannelExpr, TypedOmError> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = RelativeChannelExpr::Binary {
                        op: RelMathOp::Mul,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    };
                }
                Some(b'/') => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = RelativeChannelExpr::Binary {
                        op: RelMathOp::Div,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    };
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<RelativeChannelExpr, TypedOmError> {
        self.skip_ws();
        if self.peek() == Some(b'(') {
            self.pos += 1;
            let inner = self.parse_sum()?;
            self.expect_char(b')')?;
            return Ok(inner);
        }
        if self.peek() == Some(b'-') {
            let next = self.src.as_bytes().get(self.pos + 1).copied();
            if !matches!(next, Some(b'0'..=b'9') | Some(b'.')) {
                self.pos += 1;
                return Ok(RelativeChannelExpr::Negate(Box::new(self.parse_unary()?)));
            }
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<RelativeChannelExpr, TypedOmError> {
        self.skip_ws();
        let bytes = self.src.as_bytes();
        let start = self.pos;

        // Identifier or function call
        if let Some(b) = self.peek()
            && b.is_ascii_alphabetic()
        {
            while self.pos < bytes.len()
                && (bytes[self.pos].is_ascii_alphanumeric() || bytes[self.pos] == b'-')
            {
                self.pos += 1;
            }
            let ident = self.src[start..self.pos].to_ascii_lowercase();
            if self.peek() == Some(b'(') {
                self.pos += 1;
                if ident == "calc" {
                    let inner = self.parse_sum()?;
                    self.expect_char(b')')?;
                    return Ok(inner);
                }
                let mut args = Vec::new();
                loop {
                    self.skip_ws();
                    args.push(self.parse_sum()?);
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                self.expect_char(b')')?;
                return Ok(RelativeChannelExpr::Func { name: ident, args });
            }
            return match ident.as_str() {
                "none" => Ok(RelativeChannelExpr::NoneKeyword),
                "pi" => Ok(RelativeChannelExpr::Literal(PI)),
                "e" => Ok(RelativeChannelExpr::Literal(std::f64::consts::E)),
                _ => Ok(RelativeChannelExpr::ChannelVar(ident)),
            };
        }

        // Numeric literal with optional `%` or angle unit
        if self.pos < bytes.len() && (bytes[self.pos] == b'+' || bytes[self.pos] == b'-') {
            self.pos += 1;
        }
        let mut has_digit = false;
        while self.pos < bytes.len() && bytes[self.pos].is_ascii_digit() {
            has_digit = true;
            self.pos += 1;
        }
        if self.pos < bytes.len() && bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < bytes.len() && bytes[self.pos].is_ascii_digit() {
                has_digit = true;
                self.pos += 1;
            }
        }
        if !has_digit {
            return Err(TypedOmError::syntax_error(format!(
                "Expected relative color channel term near '{}'",
                &self.src[start..]
            )));
        }
        let num_end = self.pos;
        let num_val: f64 = self.src[start..num_end].parse().map_err(|_| {
            TypedOmError::syntax_error(format!("Invalid number '{}'", &self.src[start..num_end]))
        })?;

        if self.peek() == Some(b'%') {
            self.pos += 1;
            return Ok(RelativeChannelExpr::Percentage(num_val));
        }
        let unit_start = self.pos;
        while self.pos < bytes.len() && bytes[self.pos].is_ascii_alphabetic() {
            self.pos += 1;
        }
        if self.pos > unit_start {
            let unit_str = &self.src[unit_start..self.pos];
            let unit = CssUnit::parse(unit_str)?;
            let deg = CssUnitValue::new(num_val, unit)?.to_degrees()?;
            return Ok(RelativeChannelExpr::AngleDeg(deg));
        }

        Ok(RelativeChannelExpr::Literal(num_val))
    }

    fn expect_char(&mut self, expected: u8) -> Result<(), TypedOmError> {
        self.skip_ws();
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(TypedOmError::syntax_error(format!(
                "Expected '{}' in relative color expression near '{}'",
                expected as char,
                self.remaining()
            )))
        }
    }
}

// ============================================================================
// Section 5C: CSS Color 4 Binary-Search OKLCH Chroma-Reduction Gamut Mapping
// ============================================================================

/// Perceptual gamut mapper implementing W3C CSS Color Module Level 4 §13.2
/// binary-search OKLCH chroma reduction, plus `deltaEOK` and `CIEDE2000`.
pub struct GamutMapper;

impl GamutMapper {
    /// CSS Color 4 OKLab Just-Noticeable Difference threshold (`JND = 0.02`).
    pub const OKLAB_JND: f64 = 0.02;

    /// Binary search convergence epsilon for chroma reduction.
    pub const CHROMA_EPSILON: f64 = 0.0001;

    /// Returns `true` if `color` lies within `[0.0, 1.0]` in `target` RGB space.
    pub fn is_in_gamut(color: &Color5Value, target: Color5Space) -> bool {
        if !target.is_bounded_rgb_gamut() {
            return true;
        }
        let c = color.convert_to(target).resolved_channels();
        const TOL: f64 = 1e-6;
        c[0] >= -TOL && c[0] <= 1.0 + TOL
            && c[1] >= -TOL && c[1] <= 1.0 + TOL
            && c[2] >= -TOL && c[2] <= 1.0 + TOL
    }

    /// Naive channel-wise `[0.0, 1.0]` clipping in `target` RGB space.
    pub fn clip_to_gamut(color: &Color5Value, target: Color5Space) -> Color5Value {
        let converted = color.convert_to(target);
        if !target.is_bounded_rgb_gamut() {
            return converted;
        }
        let [r, g, b] = converted.resolved_channels();
        Color5Value {
            space: target,
            channels: [
                Some(r.clamp(0.0, 1.0)),
                Some(g.clamp(0.0, 1.0)),
                Some(b.clamp(0.0, 1.0)),
            ],
            alpha: converted.alpha,
        }
    }

    /// Euclidean perceptual distance in OKLab (`deltaEOK`).
    pub fn delta_e_ok(c1: &Color5Value, c2: &Color5Value) -> f64 {
        let a = c1.convert_to(Color5Space::Oklab).resolved_channels();
        let b = c2.convert_to(Color5Space::Oklab).resolved_channels();
        let dl = a[0] - b[0];
        let da = a[1] - b[1];
        let db = a[2] - b[2];
        (dl * dl + da * da + db * db).sqrt()
    }

    /// Computes CIEDE2000 perceptual color difference (`ΔE₀₀`) in CIE Lab.
    pub fn delta_e_2000(c1: &Color5Value, c2: &Color5Value) -> f64 {
        let [l1, a1, b1] = c1.convert_to(Color5Space::Lab).resolved_channels();
        let [l2, a2, b2] = c2.convert_to(Color5Space::Lab).resolved_channels();

        let c1_ab = (a1 * a1 + b1 * b1).sqrt();
        let c2_ab = (a2 * a2 + b2 * b2).sqrt();
        let c_bar = (c1_ab + c2_ab) * 0.5;
        let c_bar7 = c_bar.powi(7);
        let g = 0.5 * (1.0 - (c_bar7 / (c_bar7 + 25.0_f64.powi(7))).sqrt());

        let a1p = (1.0 + g) * a1;
        let a2p = (1.0 + g) * a2;
        let c1p = (a1p * a1p + b1 * b1).sqrt();
        let c2p = (a2p * a2p + b2 * b2).sqrt();

        let h_prime = |b: f64, ap: f64| -> f64 {
            if b.abs() < 1e-12 && ap.abs() < 1e-12 {
                0.0
            } else {
                b.atan2(ap).to_degrees().rem_euclid(360.0)
            }
        };
        let h1p = h_prime(b1, a1p);
        let h2p = h_prime(b2, a2p);

        let dlp = l2 - l1;
        let dcp = c2p - c1p;

        let dhp = if c1p * c2p == 0.0 {
            0.0
        } else if (h2p - h1p).abs() <= 180.0 {
            h2p - h1p
        } else if h2p - h1p > 180.0 {
            h2p - h1p - 360.0
        } else {
            h2p - h1p + 360.0
        };
        let d_big_hp = 2.0 * (c1p * c2p).sqrt() * (dhp * 0.5).to_radians().sin();

        let lp_bar = (l1 + l2) * 0.5;
        let cp_bar = (c1p + c2p) * 0.5;

        let hp_bar = if c1p * c2p == 0.0 {
            h1p + h2p
        } else if (h1p - h2p).abs() <= 180.0 {
            (h1p + h2p) * 0.5
        } else if h1p + h2p < 360.0 {
            (h1p + h2p + 360.0) * 0.5
        } else {
            (h1p + h2p - 360.0) * 0.5
        };

        let t = 1.0
            - 0.17 * (hp_bar - 30.0).to_radians().cos()
            + 0.24 * (2.0 * hp_bar).to_radians().cos()
            + 0.32 * (3.0 * hp_bar + 6.0).to_radians().cos()
            - 0.20 * (4.0 * hp_bar - 63.0).to_radians().cos();

        let d_theta = 30.0 * (-((hp_bar - 275.0) / 25.0).powi(2)).exp();
        let cp_bar7 = cp_bar.powi(7);
        let rc = 2.0 * (cp_bar7 / (cp_bar7 + 25.0_f64.powi(7))).sqrt();
        let lp_minus_50_sq = (lp_bar - 50.0).powi(2);
        let sl = 1.0 + (0.015 * lp_minus_50_sq) / (20.0 + lp_minus_50_sq).sqrt();
        let sc = 1.0 + 0.045 * cp_bar;
        let sh = 1.0 + 0.015 * cp_bar * t;
        let rt = -(2.0 * d_theta).to_radians().sin() * rc;

        let term_l = dlp / sl;
        let term_c = dcp / sc;
        let term_h = d_big_hp / sh;

        (term_l * term_l + term_c * term_c + term_h * term_h + rt * term_c * term_h)
            .max(0.0)
            .sqrt()
    }

    /// Maps `color` into `target` RGB gamut using the W3C CSS Color 4 §13.2
    /// binary-search OKLCH chroma-reduction algorithm, preserving perceptual lightness
    /// and hue while eliminating hue-shift clipping artifacts.
    pub fn map_to_gamut(color: &Color5Value, target: Color5Space) -> Color5Value {
        if !target.is_bounded_rgb_gamut() {
            return color.convert_to(target);
        }
        if Self::is_in_gamut(color, target) {
            return Self::clip_to_gamut(color, target);
        }

        let origin_oklch = color.convert_to(Color5Space::Oklch);
        let [l, c_orig, h] = origin_oklch.resolved_channels();

        if l >= 1.0 {
            return Color5Value {
                space: target,
                channels: [Some(1.0), Some(1.0), Some(1.0)],
                alpha: color.alpha,
            };
        }
        if l <= 0.0 {
            return Color5Value {
                space: target,
                channels: [Some(0.0), Some(0.0), Some(0.0)],
                alpha: color.alpha,
            };
        }

        let mut min_c = 0.0_f64;
        let mut max_c = c_orig.max(0.0);
        let mut min_in_gamut = true;

        let mut current = Color5Value {
            space: Color5Space::Oklch,
            channels: [Some(l), Some(max_c), Some(h)],
            alpha: color.alpha,
        };
        let mut clipped = Self::clip_to_gamut(&current, target);

        while (max_c - min_c) > Self::CHROMA_EPSILON {
            let mid_c = (min_c + max_c) * 0.5;
            current = Color5Value {
                space: Color5Space::Oklch,
                channels: [Some(l), Some(mid_c), Some(h)],
                alpha: color.alpha,
            };

            if min_in_gamut && Self::is_in_gamut(&current, target) {
                min_c = mid_c;
                continue;
            }

            clipped = Self::clip_to_gamut(&current, target);
            let de = Self::delta_e_ok(&clipped, &current);
            if de < Self::OKLAB_JND {
                if (Self::OKLAB_JND - de) < Self::CHROMA_EPSILON {
                    break;
                }
                min_in_gamut = false;
                min_c = mid_c;
            } else {
                max_c = mid_c;
            }
        }

        clipped
    }

    /// Convenience helper: gamut-maps any color into sRGB.
    pub fn map_to_srgb(color: &Color5Value) -> Color5Value {
        Self::map_to_gamut(color, Color5Space::Srgb)
    }

    /// Convenience helper: gamut-maps any color into Display P3.
    pub fn map_to_display_p3(color: &Color5Value) -> Color5Value {
        Self::map_to_gamut(color, Color5Space::DisplayP3)
    }

    /// Convenience helper: gamut-maps any color into Rec. 2020.
    pub fn map_to_rec2020(color: &Color5Value) -> Color5Value {
        Self::map_to_gamut(color, Color5Space::Rec2020)
    }
}
