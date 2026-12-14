//! Phase 8/10 Part A: CSS Font Loading Level 3 (`document.fonts` / `FontFaceSet`),
//! `unicode-range` Subset Matcher, OpenType `COLRv1` + `CPAL` Vector Color Emoji,
//! and OpenType `CBDT` / `CBLC` Bitmap Color Emoji.
//!
//! All parsing, matching, evaluation, and software rasterization in this module is
//! pure safe Rust (`#![forbid(unsafe_code)]` at crate root) with strict bounds
//! checking and cycle-safe DAG traversal for untrusted webfont payloads.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

// ============================================================================
// SECTION 1: CSS FONT LOADING LEVEL 3 (`FontFace`, `FontFaceSet`, `FontDisplay`)
// ============================================================================

/// Error returned by CSS Font Loading, `unicode-range`, `COLRv1`/`CPAL`, or `CBDT`/`CBLC` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontFaceError {
    /// The CSS `font` shorthand string could not be parsed.
    InvalidFontShorthand(String),
    /// A descriptor value (weight, stretch, style, display, unicode-range) is malformed.
    InvalidDescriptor {
        /// Name of the invalid descriptor.
        name: &'static str,
        /// Rejected input string.
        value: String,
    },
    /// A font binary payload failed to load from the configured loader.
    NetworkError(String),
    /// A font binary payload could not be decoded or validated.
    InvalidFontData(String),
    /// Operation attempted on an unknown `FontFaceId`.
    FaceNotFound(FontFaceId),
    /// A `unicode-range` specification failed validation.
    UnicodeRange(UnicodeRangeError),
}

impl fmt::Display for FontFaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFontShorthand(msg) => write!(f, "invalid CSS font shorthand: {msg}"),
            Self::InvalidDescriptor { name, value } => {
                write!(f, "invalid @font-face descriptor '{name}': {value}")
            }
            Self::NetworkError(msg) => write!(f, "font network error: {msg}"),
            Self::InvalidFontData(msg) => write!(f, "invalid font data: {msg}"),
            Self::FaceNotFound(id) => write!(f, "font face {:?} not found", id),
            Self::UnicodeRange(err) => write!(f, "unicode-range error: {err}"),
        }
    }
}

impl std::error::Error for FontFaceError {}

impl From<UnicodeRangeError> for FontFaceError {
    fn from(value: UnicodeRangeError) -> Self {
        Self::UnicodeRange(value)
    }
}

/// Unique identifier for a `FontFace` registered in a `FontFaceSet`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FontFaceId(pub u64);

/// CSS Font Loading Level 3 `FontFaceLoadStatus` enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontFaceLoadStatus {
    /// The font face has not been requested to load yet.
    Unloaded,
    /// The font face is currently being fetched or decoded.
    Loading,
    /// The font face has finished loading and is available for rendering.
    Loaded,
    /// Loading or decoding the font face failed.
    Error,
}

impl FontFaceLoadStatus {
    /// Returns the WebIDL string representation (`"unloaded"`, `"loading"`, `"loaded"`, `"error"`).
    pub fn as_css_str(self) -> &'static str {
        match self {
            Self::Unloaded => "unloaded",
            Self::Loading => "loading",
            Self::Loaded => "loaded",
            Self::Error => "error",
        }
    }

    /// Parses a WebIDL `FontFaceLoadStatus` string.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "unloaded" => Some(Self::Unloaded),
            "loading" => Some(Self::Loading),
            "loaded" => Some(Self::Loaded),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    /// Returns true if transitioning from `self` to `next` is a valid CSS Font Loading transition.
    pub fn can_transition_to(self, next: Self) -> bool {
        match (self, next) {
            (Self::Unloaded, Self::Loading | Self::Loaded | Self::Error) => true,
            (Self::Loading, Self::Loaded | Self::Error) => true,
            (Self::Error, Self::Loading) => true,
            (a, b) => a == b,
        }
    }
}

/// CSS Fonts Level 4 `font-display` descriptor values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FontDisplay {
    /// User-agent default (typically equivalent to `Block` with a 3s block period).
    #[default]
    Auto,
    /// Short block period (~3s) followed by an infinite swap period.
    Block,
    /// Extremely small block period (~0-100ms) followed by an infinite swap period.
    Swap,
    /// Extremely small block period (~100ms) followed by a short swap period (~3s).
    Fallback,
    /// Extremely small block period (~100ms) and no swap period.
    Optional,
}

impl FontDisplay {
    /// Parses a CSS `font-display` value (case-insensitive).
    pub fn parse(input: &str) -> Result<Self, FontFaceError> {
        match input.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "block" => Ok(Self::Block),
            "swap" => Ok(Self::Swap),
            "fallback" => Ok(Self::Fallback),
            "optional" => Ok(Self::Optional),
            other => Err(FontFaceError::InvalidDescriptor {
                name: "display",
                value: other.to_string(),
            }),
        }
    }

    /// Returns the CSS keyword representation.
    pub fn as_css_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Block => "block",
            Self::Swap => "swap",
            Self::Fallback => "fallback",
            Self::Optional => "optional",
        }
    }

    /// Duration of the block period in milliseconds per CSS Fonts 4 recommendations.
    pub fn block_period_ms(self) -> u64 {
        match self {
            Self::Auto | Self::Block => 3_000,
            Self::Swap => 0,
            Self::Fallback | Self::Optional => 100,
        }
    }

    /// Duration of the swap period in milliseconds (`None` means infinite).
    pub fn swap_period_ms(self) -> Option<u64> {
        match self {
            Self::Auto | Self::Block | Self::Swap => None,
            Self::Fallback => Some(3_000),
            Self::Optional => Some(0),
        }
    }
}

/// Active phase of the `font-display` timeline for a loading or loaded font face.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontDisplayPhase {
    /// Face has not started loading yet; fallback font is used.
    Idle,
    /// Invisible fallback text (FOIT) while waiting for the font during the block period.
    Block,
    /// Visible fallback text (FOUT) that will swap once the font finishes loading.
    Swap,
    /// Swap window expired (or load failed); permanently renders with fallback for this layout.
    Failure,
    /// Webfont is loaded and actively used for rendering.
    Loaded,
}

/// Paint decision derived from `FontDisplayPhase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontRenderAction {
    /// Render with the downloaded webfont face.
    UseWebFont,
    /// Render invisible glyphs using fallback metrics (block period).
    UseInvisibleFallback,
    /// Render visible fallback glyphs (swap or failure period).
    UseVisibleFallback,
}

/// State machine tracking CSS `font-display` block/swap/failure periods for a `FontFace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FontDisplayTimeline {
    /// Policy configured via `@font-face { font-display: ... }`.
    pub display: FontDisplay,
    /// Timestamp (ms) when loading began, if started.
    pub start_ms: Option<u64>,
    /// Timestamp (ms) when loading completed, if loaded.
    pub loaded_ms: Option<u64>,
    /// Whether loading terminated with an error.
    pub failed: bool,
    /// Whether the face was permanently locked to fallback due to entering failure before load.
    pub locked_to_fallback: bool,
}

impl FontDisplayTimeline {
    /// Creates a fresh idle timeline for a `FontDisplay` policy.
    pub fn new(display: FontDisplay) -> Self {
        Self {
            display,
            start_ms: None,
            loaded_ms: None,
            failed: false,
            locked_to_fallback: false,
        }
    }

    /// Records the start of a font load at `now_ms`.
    pub fn on_load_start(&mut self, now_ms: u64) {
        if self.start_ms.is_none() {
            self.start_ms = Some(now_ms);
        }
        self.failed = false;
    }

    /// Records successful load completion at `now_ms`.
    ///
    /// For `Fallback` and `Optional`, if the swap period has already expired before
    /// completion, the face enters `Failure` and does not cause a late swap.
    pub fn on_load_complete(&mut self, now_ms: u64) {
        if let Some(start) = self.start_ms {
            let elapsed = now_ms.saturating_sub(start);
            let block = self.display.block_period_ms();
            if let Some(swap) = self.display.swap_period_ms() {
                if elapsed > block.saturating_add(swap) {
                    self.locked_to_fallback = true;
                }
            }
        }
        self.loaded_ms = Some(now_ms);
        self.failed = false;
    }

    /// Records a load failure.
    pub fn on_load_error(&mut self) {
        self.failed = true;
        self.locked_to_fallback = true;
    }

    /// Evaluates the current `FontDisplayPhase` at timestamp `now_ms`.
    pub fn phase_at(&self, now_ms: u64) -> FontDisplayPhase {
        if self.failed {
            return FontDisplayPhase::Failure;
        }
        if self.loaded_ms.is_some() {
            if self.locked_to_fallback {
                return FontDisplayPhase::Failure;
            }
            return FontDisplayPhase::Loaded;
        }
        let Some(start) = self.start_ms else {
            return FontDisplayPhase::Idle;
        };
        let elapsed = now_ms.saturating_sub(start);
        let block = self.display.block_period_ms();
        if elapsed < block {
            return FontDisplayPhase::Block;
        }
        match self.display.swap_period_ms() {
            None => FontDisplayPhase::Swap,
            Some(swap) => {
                if elapsed < block.saturating_add(swap) {
                    FontDisplayPhase::Swap
                } else {
                    FontDisplayPhase::Failure
                }
            }
        }
    }

    /// Computes the paint decision at `now_ms`.
    pub fn render_action_at(&self, now_ms: u64) -> FontRenderAction {
        match self.phase_at(now_ms) {
            FontDisplayPhase::Loaded => FontRenderAction::UseWebFont,
            FontDisplayPhase::Block => FontRenderAction::UseInvisibleFallback,
            FontDisplayPhase::Idle | FontDisplayPhase::Swap | FontDisplayPhase::Failure => {
                FontRenderAction::UseVisibleFallback
            }
        }
    }

    /// Returns milliseconds remaining until the next automatic phase transition, if any.
    pub fn next_transition_ms(&self, now_ms: u64) -> Option<u64> {
        if self.failed || self.loaded_ms.is_some() {
            return None;
        }
        let start = self.start_ms?;
        let elapsed = now_ms.saturating_sub(start);
        let block = self.display.block_period_ms();
        if elapsed < block {
            return Some(block - elapsed);
        }
        if let Some(swap) = self.display.swap_period_ms() {
            let total = block.saturating_add(swap);
            if elapsed < total {
                return Some(total - elapsed);
            }
        }
        None
    }
}

/// CSS `font-style` descriptor or query value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FontStyleValue {
    /// Upright normal style.
    Normal,
    /// True italic style.
    Italic,
    /// Oblique with a single slant angle in degrees (-90..=90, default 14).
    Oblique(f32),
    /// Variable oblique range in degrees (`@font-face { font-style: oblique -10deg 20deg; }`).
    ObliqueRange(f32, f32),
}

impl Default for FontStyleValue {
    fn default() -> Self {
        Self::Normal
    }
}

impl FontStyleValue {
    /// Parses a CSS `font-style` descriptor value.
    pub fn parse(input: &str) -> Result<Self, FontFaceError> {
        let trimmed = input.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "normal" || lower == "auto" {
            return Ok(Self::Normal);
        }
        if lower == "italic" {
            return Ok(Self::Italic);
        }
        if lower == "oblique" {
            return Ok(Self::Oblique(14.0));
        }
        if let Some(rest) = lower.strip_prefix("oblique") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.is_empty() {
                return Ok(Self::Oblique(14.0));
            }
            if parts.len() == 1 {
                let deg = parse_css_angle_deg(parts[0]).ok_or_else(|| {
                    FontFaceError::InvalidDescriptor {
                        name: "style",
                        value: trimmed.to_string(),
                    }
                })?;
                if !(-90.0..=90.0).contains(&deg) {
                    return Err(FontFaceError::InvalidDescriptor {
                        name: "style",
                        value: trimmed.to_string(),
                    });
                }
                return Ok(Self::Oblique(deg));
            }
            if parts.len() == 2 {
                let a = parse_css_angle_deg(parts[0]).ok_or_else(|| {
                    FontFaceError::InvalidDescriptor {
                        name: "style",
                        value: trimmed.to_string(),
                    }
                })?;
                let b = parse_css_angle_deg(parts[1]).ok_or_else(|| {
                    FontFaceError::InvalidDescriptor {
                        name: "style",
                        value: trimmed.to_string(),
                    }
                })?;
                if !(-90.0..=90.0).contains(&a) || !(-90.0..=90.0).contains(&b) {
                    return Err(FontFaceError::InvalidDescriptor {
                        name: "style",
                        value: trimmed.to_string(),
                    });
                }
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                return Ok(Self::ObliqueRange(lo, hi));
            }
        }
        Err(FontFaceError::InvalidDescriptor {
            name: "style",
            value: trimmed.to_string(),
        })
    }

    /// Formats the style value back to CSS syntax.
    pub fn to_css_string(self) -> String {
        match self {
            Self::Normal => "normal".to_string(),
            Self::Italic => "italic".to_string(),
            Self::Oblique(deg) => {
                if (deg - 14.0).abs() < 1e-4 {
                    "oblique".to_string()
                } else {
                    format!("oblique {deg}deg")
                }
            }
            Self::ObliqueRange(lo, hi) => format!("oblique {lo}deg {hi}deg"),
        }
    }

    /// Computes CSS Fonts 4 style matching distance (lower is better; 0.0 is exact match).
    pub fn match_distance(self, desired: Self) -> f32 {
        let desired_angle = match desired {
            Self::Normal => 0.0,
            Self::Italic => 14.0,
            Self::Oblique(a) => a,
            Self::ObliqueRange(a, b) => (a + b) * 0.5,
        };
        match (desired, self) {
            (Self::Normal, Self::Normal) => 0.0,
            (Self::Italic, Self::Italic) => 0.0,
            (Self::Normal, Self::Oblique(a)) => 10.0 + a.abs(),
            (Self::Normal, Self::ObliqueRange(lo, hi)) => {
                if lo <= 0.0 && 0.0 <= hi {
                    0.0
                } else {
                    10.0 + lo.abs().min(hi.abs())
                }
            }
            (Self::Normal, Self::Italic) => 100.0,
            (Self::Italic, Self::Oblique(a)) => {
                if a >= 11.0 {
                    1.0 + (a - 14.0).abs()
                } else {
                    20.0 + (14.0 - a).abs()
                }
            }
            (Self::Italic, Self::ObliqueRange(lo, hi)) => {
                if lo <= 14.0 && 14.0 <= hi {
                    1.0
                } else {
                    20.0 + (lo - 14.0).abs().min((hi - 14.0).abs())
                }
            }
            (Self::Italic, Self::Normal) => 100.0,
            (Self::Oblique(_) | Self::ObliqueRange(_, _), Self::Oblique(a)) => {
                (a - desired_angle).abs()
            }
            (Self::Oblique(_) | Self::ObliqueRange(_, _), Self::ObliqueRange(lo, hi)) => {
                if lo <= desired_angle && desired_angle <= hi {
                    0.0
                } else if desired_angle < lo {
                    lo - desired_angle
                } else {
                    desired_angle - hi
                }
            }
            (Self::Oblique(_) | Self::ObliqueRange(_, _), Self::Italic) => 5.0,
            (Self::Oblique(_) | Self::ObliqueRange(_, _), Self::Normal) => 90.0,
        }
    }
}

/// Parses a CSS angle token (`deg`, `rad`, `grad`, `turn`) into degrees.
fn parse_css_angle_deg(token: &str) -> Option<f32> {
    let lower = token.trim().to_ascii_lowercase();
    if let Some(v) = lower.strip_suffix("deg") {
        v.parse::<f32>().ok()
    } else if let Some(v) = lower.strip_suffix("rad") {
        v.parse::<f32>().ok().map(|r| r.to_degrees())
    } else if let Some(v) = lower.strip_suffix("grad") {
        v.parse::<f32>().ok().map(|g| g * 0.9)
    } else if let Some(v) = lower.strip_suffix("turn") {
        v.parse::<f32>().ok().map(|t| t * 360.0)
    } else {
        None
    }
}

/// CSS Fonts 4 `font-weight` range (1.0..=1000.0).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontWeightRange {
    /// Minimum weight supported by the face.
    pub min: f32,
    /// Maximum weight supported by the face.
    pub max: f32,
}

impl Default for FontWeightRange {
    fn default() -> Self {
        Self::single(400.0)
    }
}

impl FontWeightRange {
    /// Creates a fixed single-weight range.
    pub fn single(weight: f32) -> Self {
        let clamped = weight.clamp(1.0, 1000.0);
        Self {
            min: clamped,
            max: clamped,
        }
    }

    /// Creates an inclusive variable weight range.
    pub fn range(a: f32, b: f32) -> Self {
        let lo = a.min(b).clamp(1.0, 1000.0);
        let hi = a.max(b).clamp(1.0, 1000.0);
        Self { min: lo, max: hi }
    }

    /// Parses a CSS `font-weight` descriptor (`normal`, `bold`, `400`, `100 900`, `auto`).
    pub fn parse(input: &str) -> Result<Self, FontFaceError> {
        let trimmed = input.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "auto" {
            return Ok(Self::single(400.0));
        }
        let parts: Vec<&str> = lower.split_whitespace().collect();
        match parts.as_slice() {
            [one] => {
                let w = parse_single_weight(one).ok_or_else(|| {
                    FontFaceError::InvalidDescriptor {
                        name: "weight",
                        value: trimmed.to_string(),
                    }
                })?;
                Ok(Self::single(w))
            }
            [first, second] => {
                let w1 = parse_single_weight(first).ok_or_else(|| {
                    FontFaceError::InvalidDescriptor {
                        name: "weight",
                        value: trimmed.to_string(),
                    }
                })?;
                let w2 = parse_single_weight(second).ok_or_else(|| {
                    FontFaceError::InvalidDescriptor {
                        name: "weight",
                        value: trimmed.to_string(),
                    }
                })?;
                Ok(Self::range(w1, w2))
            }
            _ => Err(FontFaceError::InvalidDescriptor {
                name: "weight",
                value: trimmed.to_string(),
            }),
        }
    }

    /// Returns true if `desired` falls within `[self.min, self.max]`.
    pub fn contains(self, desired: f32) -> bool {
        desired >= self.min && desired <= self.max
    }

    /// CSS Fonts Level 4 §5.2 weight matching score (lower is better; 0.0 is exact match).
    pub fn match_distance(self, desired: f32) -> f32 {
        if self.contains(desired) {
            return 0.0;
        }
        // Per CSS Fonts 4 §5.2:
        // - If desired in [400, 500]: prefer [desired, 500] ascending, then < desired descending, then > 500 ascending.
        // - If desired < 400: prefer <= desired descending, then > desired ascending.
        // - If desired > 500: prefer >= desired ascending, then < desired descending.
        if (400.0..=500.0).contains(&desired) {
            if self.min > desired && self.min <= 500.0 {
                self.min - desired
            } else if self.max < desired {
                100.0 + (desired - self.max)
            } else {
                200.0 + (self.min - desired)
            }
        } else if desired < 400.0 {
            if self.max < desired {
                desired - self.max
            } else {
                1000.0 + (self.min - desired)
            }
        } else if self.min > desired {
            self.min - desired
        } else {
            1000.0 + (desired - self.max)
        }
    }

    /// Formats the weight range back to CSS syntax.
    pub fn to_css_string(self) -> String {
        if (self.min - self.max).abs() < 1e-4 {
            format!("{}", self.min)
        } else {
            format!("{} {}", self.min, self.max)
        }
    }
}

fn parse_single_weight(token: &str) -> Option<f32> {
    match token {
        "normal" => Some(400.0),
        "bold" => Some(700.0),
        _ => {
            let v = token.parse::<f32>().ok()?;
            if (1.0..=1000.0).contains(&v) {
                Some(v)
            } else {
                None
            }
        }
    }
}

/// CSS Fonts 4 `font-stretch` / `font-width` percentage range (50.0..=200.0).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontStretchRange {
    /// Minimum stretch percentage (100.0 = normal).
    pub min: f32,
    /// Maximum stretch percentage.
    pub max: f32,
}

impl Default for FontStretchRange {
    fn default() -> Self {
        Self::single(100.0)
    }
}

impl FontStretchRange {
    /// Creates a fixed stretch value.
    pub fn single(percent: f32) -> Self {
        let c = percent.clamp(50.0, 200.0);
        Self { min: c, max: c }
    }

    /// Creates a variable stretch range.
    pub fn range(a: f32, b: f32) -> Self {
        let lo = a.min(b).clamp(50.0, 200.0);
        let hi = a.max(b).clamp(50.0, 200.0);
        Self { min: lo, max: hi }
    }

    /// Parses a CSS `font-stretch` descriptor value.
    pub fn parse(input: &str) -> Result<Self, FontFaceError> {
        let trimmed = input.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "auto" {
            return Ok(Self::single(100.0));
        }
        let parts: Vec<&str> = lower.split_whitespace().collect();
        match parts.as_slice() {
            [one] => {
                let p = parse_single_stretch(one).ok_or_else(|| {
                    FontFaceError::InvalidDescriptor {
                        name: "stretch",
                        value: trimmed.to_string(),
                    }
                })?;
                Ok(Self::single(p))
            }
            [first, second] => {
                let p1 = parse_single_stretch(first).ok_or_else(|| {
                    FontFaceError::InvalidDescriptor {
                        name: "stretch",
                        value: trimmed.to_string(),
                    }
                })?;
                let p2 = parse_single_stretch(second).ok_or_else(|| {
                    FontFaceError::InvalidDescriptor {
                        name: "stretch",
                        value: trimmed.to_string(),
                    }
                })?;
                Ok(Self::range(p1, p2))
            }
            _ => Err(FontFaceError::InvalidDescriptor {
                name: "stretch",
                value: trimmed.to_string(),
            }),
        }
    }

    /// Returns true if `desired` falls within `[self.min, self.max]`.
    pub fn contains(self, desired: f32) -> bool {
        desired >= self.min && desired <= self.max
    }

    /// CSS Fonts 4 §5.2 stretch matching distance (lower is better; 0.0 is exact match).
    pub fn match_distance(self, desired: f32) -> f32 {
        if self.contains(desired) {
            return 0.0;
        }
        if desired <= 100.0 {
            if self.max < desired {
                desired - self.max
            } else {
                200.0 + (self.min - desired)
            }
        } else if self.min > desired {
            self.min - desired
        } else {
            200.0 + (desired - self.max)
        }
    }

    /// Formats the stretch range as CSS percentage syntax.
    pub fn to_css_string(self) -> String {
        if (self.min - self.max).abs() < 1e-4 {
            format!("{}%", self.min)
        } else {
            format!("{}% {}%", self.min, self.max)
        }
    }
}

fn parse_single_stretch(token: &str) -> Option<f32> {
    match token {
        "ultra-condensed" => Some(50.0),
        "extra-condensed" => Some(62.5),
        "condensed" => Some(75.0),
        "semi-condensed" => Some(87.5),
        "normal" => Some(100.0),
        "semi-expanded" => Some(112.5),
        "expanded" => Some(125.0),
        "extra-expanded" => Some(150.0),
        "ultra-expanded" => Some(200.0),
        _ => {
            let num = token.strip_suffix('%')?;
            let val = num.parse::<f32>().ok()?;
            if (50.0..=200.0).contains(&val) {
                Some(val)
            } else {
                None
            }
        }
    }
}

/// Optional font metric override descriptors (`ascent-override`, `descent-override`,
/// `line-gap-override`, `size-adjust`) from CSS Fonts Level 5.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FontMetricsOverrides {
    /// Override for font ascender as a percentage of em (e.g. `0.9` for `90%`).
    pub ascent_override: Option<f32>,
    /// Override for font descender as a percentage of em.
    pub descent_override: Option<f32>,
    /// Override for line gap as a percentage of em.
    pub line_gap_override: Option<f32>,
    /// Multiplier applied to font metrics and glyph scaling (`1.0` = `100%`).
    pub size_adjust: f32,
}

impl FontMetricsOverrides {
    /// Creates default metrics overrides with `size_adjust = 1.0`.
    pub fn normal() -> Self {
        Self {
            ascent_override: None,
            descent_override: None,
            line_gap_override: None,
            size_adjust: 1.0,
        }
    }
}

/// CSS Font Loading Level 3 `FontFaceDescriptors` dictionary.
#[derive(Debug, Clone, PartialEq)]
pub struct FontFaceDescriptors {
    /// `font-style` descriptor (default `normal`).
    pub style: FontStyleValue,
    /// `font-weight` descriptor (default `400`).
    pub weight: FontWeightRange,
    /// `font-stretch` descriptor (default `100%`).
    pub stretch: FontStretchRange,
    /// Raw CSS `unicode-range` descriptor string (default `"U+0-10FFFF"`).
    pub unicode_range: String,
    /// `font-variant` descriptor (default `"normal"`).
    pub variant: String,
    /// `font-feature-settings` descriptor (default `"normal"`).
    pub feature_settings: String,
    /// `font-variation-settings` descriptor (default `"normal"`).
    pub variation_settings: String,
    /// `font-display` descriptor (default `FontDisplay::Auto`).
    pub display: FontDisplay,
    /// Optional metrics overrides.
    pub metrics_overrides: FontMetricsOverrides,
}

impl Default for FontFaceDescriptors {
    fn default() -> Self {
        Self {
            style: FontStyleValue::Normal,
            weight: FontWeightRange::default(),
            stretch: FontStretchRange::default(),
            unicode_range: "U+0-10FFFF".to_string(),
            variant: "normal".to_string(),
            feature_settings: "normal".to_string(),
            variation_settings: "normal".to_string(),
            display: FontDisplay::Auto,
            metrics_overrides: FontMetricsOverrides::normal(),
        }
    }
}

impl FontFaceDescriptors {
    /// Builder helper setting `style`.
    pub fn with_style(mut self, style: FontStyleValue) -> Self {
        self.style = style;
        self
    }

    /// Builder helper setting `weight`.
    pub fn with_weight(mut self, weight: FontWeightRange) -> Self {
        self.weight = weight;
        self
    }

    /// Builder helper setting `stretch`.
    pub fn with_stretch(mut self, stretch: FontStretchRange) -> Self {
        self.stretch = stretch;
        self
    }

    /// Builder helper setting `unicode_range`.
    pub fn with_unicode_range(mut self, range: impl Into<String>) -> Self {
        self.unicode_range = range.into();
        self
    }

    /// Builder helper setting `display`.
    pub fn with_display(mut self, display: FontDisplay) -> Self {
        self.display = display;
        self
    }

    /// Builder helper setting `feature_settings`.
    pub fn with_feature_settings(mut self, settings: impl Into<String>) -> Self {
        self.feature_settings = settings.into();
        self
    }

    /// Builder helper setting `variation_settings`.
    pub fn with_variation_settings(mut self, settings: impl Into<String>) -> Self {
        self.variation_settings = settings.into();
        self
    }
}

/// Recognized webfont container format hints from `@font-face src: url(...) format(...)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FontFormat {
    /// WOFF2 compressed webfont.
    Woff2,
    /// WOFF 1.0 compressed webfont.
    Woff,
    /// TrueType outline font (`.ttf`).
    TrueType,
    /// OpenType font (`.otf` / `.ttf`).
    OpenType,
    /// TrueType/OpenType font collection (`.ttc` / `.otc`).
    Collection,
    /// Unrecognized format token.
    Unknown(String),
}

impl FontFormat {
    /// Parses a CSS `format(...)` token.
    pub fn parse(token: &str) -> Self {
        let cleaned = token.trim().trim_matches(|c| c == '"' || c == '\'');
        match cleaned.to_ascii_lowercase().as_str() {
            "woff2" => Self::Woff2,
            "woff" => Self::Woff,
            "truetype" | "ttf" => Self::TrueType,
            "opentype" | "otf" => Self::OpenType,
            "collection" | "ttc" => Self::Collection,
            other => Self::Unknown(other.to_string()),
        }
    }
}

/// Source of a `FontFace` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontSource {
    /// Remote or virtual URL with optional format and technology hints.
    Url {
        /// Resource URL.
        url: String,
        /// Optional `format(...)` hint.
        format_hint: Option<FontFormat>,
        /// Optional `tech(...)` hints (e.g. `color-COLRv1`, `color-CBDT`, `variations`).
        tech_hints: Vec<String>,
    },
    /// Local system font lookup (`local("...")`).
    Local(String),
    /// In-memory binary font bytes (e.g. `new FontFace("Foo", arrayBuffer)`).
    Binary(Arc<Vec<u8>>),
}

impl FontSource {
    /// Convenience constructor for a URL source.
    pub fn url(url: impl Into<String>) -> Self {
        Self::Url {
            url: url.into(),
            format_hint: None,
            tech_hints: Vec::new(),
        }
    }

    /// Convenience constructor for a URL source with format hint.
    pub fn url_with_format(url: impl Into<String>, format: FontFormat) -> Self {
        Self::Url {
            url: url.into(),
            format_hint: Some(format),
            tech_hints: Vec::new(),
        }
    }

    /// Convenience constructor for an in-memory binary source.
    pub fn binary(bytes: Vec<u8>) -> Self {
        Self::Binary(Arc::new(bytes))
    }
}

/// Normalizes a CSS font family name (strips surrounding quotes, collapses whitespace, lowercases).
pub fn normalize_font_family(family: &str) -> String {
    let trimmed = family.trim();
    let unquoted = if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    let mut out = String::with_capacity(unquoted.len());
    let mut prev_ws = false;
    for ch in unquoted.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_ws = false;
        }
    }
    out
}

/// CSS Font Loading Level 3 `FontFace` object.
#[derive(Debug, Clone)]
pub struct FontFace {
    /// Unique face identifier assigned when created or inserted.
    pub id: FontFaceId,
    /// Original family name as supplied by CSS or JS.
    pub family: String,
    /// Canonical lowercase family name for matching.
    pub normalized_family: String,
    /// Font payload source (URL, local, or binary buffer).
    pub source: FontSource,
    /// CSS `@font-face` descriptors.
    pub descriptors: FontFaceDescriptors,
    /// Parsed and canonicalized `unicode-range` set for `O(log N)` matching.
    pub unicode_ranges: UnicodeRangeSet,
    /// Current CSS Font Loading status.
    pub status: FontFaceLoadStatus,
    /// `font-display` timeline state machine.
    pub timeline: FontDisplayTimeline,
    /// Decoded font bytes once loaded.
    pub loaded_bytes: Option<Arc<Vec<u8>>>,
    /// Last load error message, if `status == FontFaceLoadStatus::Error`.
    pub last_error: Option<String>,
    /// True if this face originated from a CSS `@font-face` rule rather than JS `new FontFace()`.
    pub css_connected: bool,
}

impl FontFace {
    /// Constructs a new `FontFace` after validating its `unicode-range` descriptor.
    pub fn new(
        id: FontFaceId,
        family: impl Into<String>,
        source: FontSource,
        descriptors: FontFaceDescriptors,
    ) -> Result<Self, FontFaceError> {
        let family_str = family.into();
        let normalized_family = normalize_font_family(&family_str);
        let unicode_ranges = UnicodeRangeSet::parse(&descriptors.unicode_range)?;
        let display = descriptors.display;
        let (status, loaded_bytes, mut timeline) = match &source {
            FontSource::Binary(bytes) => {
                let mut tl = FontDisplayTimeline::new(display);
                tl.on_load_start(0);
                tl.on_load_complete(0);
                (FontFaceLoadStatus::Loaded, Some(Arc::clone(bytes)), tl)
            }
            FontSource::Url { .. } | FontSource::Local(_) => {
                (FontFaceLoadStatus::Unloaded, None, FontDisplayTimeline::new(display))
            }
        };
        if status == FontFaceLoadStatus::Loaded {
            timeline.loaded_ms = Some(0);
        }
        Ok(Self {
            id,
            family: family_str,
            normalized_family,
            source,
            descriptors,
            unicode_ranges,
            status,
            timeline,
            loaded_bytes,
            last_error: None,
            css_connected: false,
        })
    }

    /// Marks this face as CSS-connected (originating from a stylesheet `@font-face` rule).
    pub fn with_css_connected(mut self, connected: bool) -> Self {
        self.css_connected = connected;
        self
    }

    /// Transitions the face into `Loading` at `now_ms`.
    pub fn begin_load(&mut self, now_ms: u64) -> bool {
        if !self.status.can_transition_to(FontFaceLoadStatus::Loading) {
            return false;
        }
        if self.status == FontFaceLoadStatus::Loaded {
            return false;
        }
        self.status = FontFaceLoadStatus::Loading;
        self.last_error = None;
        self.timeline.on_load_start(now_ms);
        true
    }

    /// Transitions the face into `Loaded` with the fetched font bytes at `now_ms`.
    pub fn complete_load(&mut self, bytes: Arc<Vec<u8>>, now_ms: u64) {
        self.loaded_bytes = Some(bytes);
        self.status = FontFaceLoadStatus::Loaded;
        self.last_error = None;
        self.timeline.on_load_complete(now_ms);
    }

    /// Transitions the face into `Error` with an error reason.
    pub fn fail_load(&mut self, reason: impl Into<String>) {
        self.status = FontFaceLoadStatus::Error;
        self.last_error = Some(reason.into());
        self.timeline.on_load_error();
    }

    /// Evaluates the current `FontDisplayPhase` at `now_ms`.
    pub fn display_phase(&self, now_ms: u64) -> FontDisplayPhase {
        self.timeline.phase_at(now_ms)
    }

    /// Evaluates the current `FontRenderAction` at `now_ms`.
    pub fn render_action(&self, now_ms: u64) -> FontRenderAction {
        self.timeline.render_action_at(now_ms)
    }

    /// Returns true if any character in `text` falls within this face's `unicode-range`.
    pub fn intersects_text(&self, text: &str) -> bool {
        self.unicode_ranges.intersects_text(text)
    }

    /// Returns true if a specific Unicode scalar value falls within this face's `unicode-range`.
    pub fn covers_codepoint(&self, cp: u32) -> bool {
        self.unicode_ranges.contains_codepoint(cp)
    }

    /// Serializes this face's descriptors into a CSS `@font-face` block string.
    pub fn to_css_rule(&self) -> String {
        let src_str = match &self.source {
            FontSource::Url {
                url, format_hint, ..
            } => match format_hint {
                Some(fmt) => format!("url(\"{url}\") format(\"{fmt:?}\")"),
                None => format!("url(\"{url}\")"),
            },
            FontSource::Local(name) => format!("local(\"{name}\")"),
            FontSource::Binary(_) => "url(\"about:memory\")".to_string(),
        };
        format!(
            "@font-face {{ font-family: \"{}\"; src: {}; font-style: {}; font-weight: {}; font-stretch: {}; font-display: {}; unicode-range: {}; }}",
            self.family,
            src_str,
            self.descriptors.style.to_css_string(),
            self.descriptors.weight.to_css_string(),
            self.descriptors.stretch.to_css_string(),
            self.descriptors.display.as_css_str(),
            self.unicode_ranges.format_css(),
        )
    }
}

/// Parsed CSS `font` shorthand used by `document.fonts.load(font, text)` and `check(font, text)`.
#[derive(Debug, Clone, PartialEq)]
pub struct CssFontShorthand {
    /// Requested font style.
    pub style: FontStyleValue,
    /// Requested font weight (1.0..=1000.0).
    pub weight: f32,
    /// Requested font stretch percentage (50.0..=200.0).
    pub stretch: f32,
    /// Requested font size in CSS pixels.
    pub size_px: f32,
    /// Ordered list of normalized font families.
    pub families: Vec<String>,
}

impl CssFontShorthand {
    /// Parses a CSS `font` shorthand string (e.g. `"italic bold 16px/1.5 'Noto Sans', sans-serif"`).
    pub fn parse(input: &str) -> Result<Self, FontFaceError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(FontFaceError::InvalidFontShorthand(
                "empty font shorthand".to_string(),
            ));
        }

        // Tokenize preserving quoted strings.
        let tokens = tokenize_css_font(trimmed)?;
        if tokens.is_empty() {
            return Err(FontFaceError::InvalidFontShorthand(trimmed.to_string()));
        }

        let mut style = FontStyleValue::Normal;
        let mut weight = 400.0_f32;
        let mut stretch = 100.0_f32;
        let mut size_idx: Option<usize> = None;
        let mut size_px = 16.0_f32;

        for (idx, tok) in tokens.iter().enumerate() {
            let candidate = tok.split('/').next().unwrap_or(tok);
            if let Some(px) = parse_css_font_size_px(candidate) {
                size_idx = Some(idx);
                size_px = px;
                break;
            }
            let lower = tok.to_ascii_lowercase();
            match lower.as_str() {
                "normal" => {}
                "italic" => style = FontStyleValue::Italic,
                "oblique" => style = FontStyleValue::Oblique(14.0),
                "bold" => weight = 700.0,
                "bolder" => weight = 700.0,
                "lighter" => weight = 300.0,
                "small-caps" => {}
                _ => {
                    if let Some(w) = parse_single_weight(&lower) {
                        weight = w;
                    } else if let Some(s) = parse_single_stretch(&lower) {
                        stretch = s;
                    } else {
                        return Err(FontFaceError::InvalidFontShorthand(format!(
                            "unexpected token '{tok}' before font-size in '{trimmed}'"
                        )));
                    }
                }
            }
        }

        let Some(s_idx) = size_idx else {
            return Err(FontFaceError::InvalidFontShorthand(format!(
                "missing font-size in '{trimmed}'"
            )));
        };

        let family_tokens = &tokens[s_idx + 1..];
        if family_tokens.is_empty() {
            return Err(FontFaceError::InvalidFontShorthand(format!(
                "missing font-family in '{trimmed}'"
            )));
        }

        let families = parse_family_list(family_tokens);
        if families.is_empty() {
            return Err(FontFaceError::InvalidFontShorthand(format!(
                "empty font-family list in '{trimmed}'"
            )));
        }

        Ok(Self {
            style,
            weight,
            stretch,
            size_px,
            families,
        })
    }
}

fn tokenize_css_font(input: &str) -> Result<Vec<String>, FontFaceError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == '\\' {
                    if let Some(esc) = chars.next() {
                        current.push(esc);
                    }
                } else if ch == q {
                    current.push(ch);
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    current.push(ch);
                } else if ch == ',' {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                    tokens.push(",".to_string());
                } else if ch.is_whitespace() {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                } else {
                    current.push(ch);
                }
            }
        }
    }

    if quote.is_some() {
        return Err(FontFaceError::InvalidFontShorthand(
            "unterminated quoted font family".to_string(),
        ));
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Ok(tokens)
}

fn parse_family_list(tokens: &[String]) -> Vec<String> {
    let mut families = Vec::new();
    let mut current = Vec::<&str>::new();
    for tok in tokens {
        if tok == "," {
            if !current.is_empty() {
                let joined = current.join(" ");
                let norm = normalize_font_family(&joined);
                if !norm.is_empty() {
                    families.push(norm);
                }
                current.clear();
            }
        } else {
            current.push(tok.as_str());
        }
    }
    if !current.is_empty() {
        let joined = current.join(" ");
        let norm = normalize_font_family(&joined);
        if !norm.is_empty() {
            families.push(norm);
        }
    }
    families
}

fn parse_css_font_size_px(token: &str) -> Option<f32> {
    let lower = token.trim().to_ascii_lowercase();
    match lower.as_str() {
        "xx-small" => return Some(9.0),
        "x-small" => return Some(10.0),
        "small" => return Some(13.0),
        "medium" => return Some(16.0),
        "large" => return Some(18.0),
        "x-large" => return Some(24.0),
        "xx-large" => return Some(32.0),
        "xxx-large" => return Some(48.0),
        _ => {}
    }
    if let Some(v) = lower.strip_suffix("px") {
        let n = v.parse::<f32>().ok()?;
        return (n >= 0.0).then_some(n);
    }
    if let Some(v) = lower.strip_suffix("pt") {
        let n = v.parse::<f32>().ok()?;
        return (n >= 0.0).then_some(n * (96.0 / 72.0));
    }
    if let Some(v) = lower.strip_suffix("rem") {
        let n = v.parse::<f32>().ok()?;
        return (n >= 0.0).then_some(n * 16.0);
    }
    if let Some(v) = lower.strip_suffix("em") {
        let n = v.parse::<f32>().ok()?;
        return (n >= 0.0).then_some(n * 16.0);
    }
    if let Some(v) = lower.strip_suffix('%') {
        let n = v.parse::<f32>().ok()?;
        return (n >= 0.0).then_some(16.0 * (n / 100.0));
    }
    None
}

/// Overall loading status of a `FontFaceSet` (`document.fonts.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontFaceSetLoadStatus {
    /// One or more faces in the set are currently loading.
    Loading,
    /// No faces in the set are currently loading.
    Loaded,
}

impl FontFaceSetLoadStatus {
    /// WebIDL string representation (`"loading"` or `"loaded"`).
    pub fn as_css_str(self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Loaded => "loaded",
        }
    }
}

/// Events emitted by `FontFaceSet` (`loading`, `loadingdone`, `loadingerror`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontFaceSetEvent {
    /// Fired when the set transitions to `Loading` with the faces that started loading.
    Loading(Vec<FontFaceId>),
    /// Fired when a loading batch finishes with the faces that succeeded.
    LoadingDone(Vec<FontFaceId>),
    /// Fired when a loading batch finishes with the faces that failed.
    LoadingError(Vec<FontFaceId>),
}

/// Telemetry counters maintained by `FontFaceSet`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FontLoadMetrics {
    /// Number of face loads initiated.
    pub loads_started: u64,
    /// Number of face loads that succeeded.
    pub loads_succeeded: u64,
    /// Number of face loads that failed.
    pub loads_failed: u64,
    /// Number of faces skipped because their `unicode-range` did not intersect requested text.
    pub subset_skips: u64,
    /// Number of already-loaded face hits during `load()`.
    pub cache_hits: u64,
    /// Total font payload bytes loaded into memory.
    pub total_bytes_loaded: u64,
}

/// Abstraction for fetching font binary payloads (network, cache, or in-memory test harness).
pub trait FontDataLoader {
    /// Fetches raw font bytes for the given `FontSource`.
    fn fetch_font(&mut self, source: &FontSource) -> Result<Arc<Vec<u8>>, String>;
}

/// Deterministic in-memory `FontDataLoader` keyed by URL or local font name.
#[derive(Debug, Default, Clone)]
pub struct InMemoryFontLoader {
    by_url: HashMap<String, Arc<Vec<u8>>>,
    by_local: HashMap<String, Arc<Vec<u8>>>,
    failing_urls: HashMap<String, String>,
    /// Log of requested URLs in call order (useful for verifying subset-only loading).
    pub request_log: Vec<String>,
}

impl InMemoryFontLoader {
    /// Creates an empty in-memory loader.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers font bytes for a URL.
    pub fn register_url(&mut self, url: impl Into<String>, bytes: Vec<u8>) {
        self.by_url.insert(url.into(), Arc::new(bytes));
    }

    /// Registers font bytes for a `local(...)` name.
    pub fn register_local(&mut self, name: impl Into<String>, bytes: Vec<u8>) {
        self.by_local.insert(name.into(), Arc::new(bytes));
    }

    /// Configures a URL to fail with a custom error message.
    pub fn register_failure(&mut self, url: impl Into<String>, reason: impl Into<String>) {
        self.failing_urls.insert(url.into(), reason.into());
    }
}

impl FontDataLoader for InMemoryFontLoader {
    fn fetch_font(&mut self, source: &FontSource) -> Result<Arc<Vec<u8>>, String> {
        match source {
            FontSource::Binary(bytes) => Ok(Arc::clone(bytes)),
            FontSource::Url { url, .. } => {
                self.request_log.push(url.clone());
                if let Some(reason) = self.failing_urls.get(url) {
                    return Err(reason.clone());
                }
                self.by_url
                    .get(url)
                    .cloned()
                    .ok_or_else(|| format!("404 font not found: {url}"))
            }
            FontSource::Local(name) => {
                self.request_log.push(format!("local:{name}"));
                self.by_local
                    .get(name)
                    .cloned()
                    .ok_or_else(|| format!("local font not installed: {name}"))
            }
        }
    }
}

/// CSS Font Loading Level 3 `FontFaceSet` (`document.fonts`).
#[derive(Debug, Clone)]
pub struct FontFaceSet {
    next_id: u64,
    faces: Vec<FontFace>,
    events: Vec<FontFaceSetEvent>,
    ready_generation: u64,
    metrics: FontLoadMetrics,
}

impl Default for FontFaceSet {
    fn default() -> Self {
        Self::new()
    }
}

impl FontFaceSet {
    /// Creates an empty `FontFaceSet`.
    pub fn new() -> Self {
        Self {
            next_id: 1,
            faces: Vec::new(),
            events: Vec::new(),
            ready_generation: 0,
            metrics: FontLoadMetrics::default(),
        }
    }

    /// Allocates a fresh unique `FontFaceId`.
    pub fn allocate_id(&mut self) -> FontFaceId {
        let id = FontFaceId(self.next_id);
        self.next_id += 1;
        id
    }

    /// Adds a `FontFace` to the set (idempotent by `FontFaceId`).
    pub fn add(&mut self, face: FontFace) -> FontFaceId {
        let id = face.id;
        if let Some(existing) = self.faces.iter().position(|f| f.id == id) {
            self.faces[existing] = face;
        } else {
            if id.0 >= self.next_id {
                self.next_id = id.0 + 1;
            }
            self.faces.push(face);
        }
        id
    }

    /// Convenience helper to create and add a `FontFace` in one call.
    pub fn add_new(
        &mut self,
        family: impl Into<String>,
        source: FontSource,
        descriptors: FontFaceDescriptors,
    ) -> Result<FontFaceId, FontFaceError> {
        let id = self.allocate_id();
        let face = FontFace::new(id, family, source, descriptors)?;
        Ok(self.add(face))
    }

    /// Removes a `FontFace` by ID. Returns `true` if removed.
    /// Per CSS Font Loading §3.1, CSS-connected faces are not removed by script `delete()`.
    pub fn delete(&mut self, id: FontFaceId) -> bool {
        if let Some(pos) = self.faces.iter().position(|f| f.id == id) {
            if self.faces[pos].css_connected {
                return false;
            }
            self.faces.remove(pos);
            true
        } else {
            false
        }
    }

    /// Clears all non-CSS-connected faces from the set.
    pub fn clear(&mut self) {
        self.faces.retain(|f| f.css_connected);
    }

    /// Removes all faces including CSS-connected ones (e.g. on stylesheet tear-down).
    pub fn clear_all(&mut self) {
        self.faces.clear();
    }

    /// Returns true if a face with `id` is in the set.
    pub fn has(&self, id: FontFaceId) -> bool {
        self.faces.iter().any(|f| f.id == id)
    }

    /// Returns the number of faces in the set.
    pub fn size(&self) -> usize {
        self.faces.len()
    }

    /// Returns an iterator over all faces in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = &FontFace> {
        self.faces.iter()
    }

    /// Looks up a face by ID.
    pub fn get(&self, id: FontFaceId) -> Option<&FontFace> {
        self.faces.iter().find(|f| f.id == id)
    }

    /// Looks up a mutable face by ID.
    pub fn get_mut(&mut self, id: FontFaceId) -> Option<&mut FontFace> {
        self.faces.iter_mut().find(|f| f.id == id)
    }

    /// Returns the current `FontFaceSetLoadStatus` (`document.fonts.status`).
    pub fn status(&self) -> FontFaceSetLoadStatus {
        if self
            .faces
            .iter()
            .any(|f| f.status == FontFaceLoadStatus::Loading)
        {
            FontFaceSetLoadStatus::Loading
        } else {
            FontFaceSetLoadStatus::Loaded
        }
    }

    /// Returns true when the `document.fonts.ready` promise is fulfilled (no faces loading).
    pub fn is_ready(&self) -> bool {
        self.status() == FontFaceSetLoadStatus::Loaded
    }

    /// Monotonic generation incremented each time a loading batch settles to `Loaded`.
    pub fn ready_generation(&self) -> u64 {
        self.ready_generation
    }

    /// Returns telemetry metrics for this `FontFaceSet`.
    pub fn metrics(&self) -> FontLoadMetrics {
        self.metrics
    }

    /// Drains all queued `FontFaceSetEvent`s.
    pub fn drain_events(&mut self) -> Vec<FontFaceSetEvent> {
        std::mem::take(&mut self.events)
    }

    /// Matches faces for a parsed `CssFontShorthand` and sample `text` per CSS Fonts 4 §5.2
    /// and CSS Font Loading §3.4.
    ///
    /// Returns matching `FontFaceId`s in priority order. Only faces whose `unicode-range`
    /// intersects `text` (or all matching style/weight/stretch faces when `text` is empty)
    /// are selected.
    pub fn match_faces(&self, query: &CssFontShorthand, text: &str) -> Vec<FontFaceId> {
        let mut matched_ids = Vec::new();
        let mut seen = HashSet::new();

        for fam in &query.families {
            // Collect all faces belonging to this family.
            let family_faces: Vec<&FontFace> = self
                .faces
                .iter()
                .filter(|f| f.normalized_family == *fam)
                .collect();
            if family_faces.is_empty() {
                continue;
            }

            // Group by best (stretch, style, weight) distance so multiple unicode-range subsets
            // sharing identical style/weight/stretch descriptors all match together!
            let mut scored: Vec<(f32, f32, f32, &FontFace)> = family_faces
                .iter()
                .map(|&f| {
                    let stretch_d = f.descriptors.stretch.match_distance(query.stretch);
                    let style_d = f.descriptors.style.match_distance(query.style);
                    let weight_d = f.descriptors.weight.match_distance(query.weight);
                    (stretch_d, style_d, weight_d, f)
                })
                .collect();

            scored.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.total_cmp(&b.1))
                    .then_with(|| a.2.total_cmp(&b.2))
            });

            if let Some(&(best_stretch, best_style, best_weight, _)) = scored.first() {
                for (sd, std, wd, face) in scored {
                    let is_best_group = (sd - best_stretch).abs() < 1e-3
                        && (std - best_style).abs() < 1e-3
                        && (wd - best_weight).abs() < 1e-3;
                    if !is_best_group {
                        continue;
                    }
                    let text_matches = if text.is_empty() {
                        true
                    } else {
                        face.intersects_text(text)
                    };
                    if text_matches && seen.insert(face.id) {
                        matched_ids.push(face.id);
                    }
                }
            }
        }

        matched_ids
    }

    /// Implements `document.fonts.check(font, text = " ")` per CSS Font Loading §3.4.
    ///
    /// Returns `Ok(true)` if all matching faces are `Loaded` (or if no registered faces match
    /// — i.e., system/non-webfont fallback), and `Ok(false)` if any matching face is
    /// `Unloaded`, `Loading`, or `Error`.
    pub fn check(&self, font: &str, text: Option<&str>) -> Result<bool, FontFaceError> {
        let query = CssFontShorthand::parse(font)?;
        let sample = text.unwrap_or(" ");
        let matched = self.match_faces(&query, sample);
        if matched.is_empty() {
            return Ok(true);
        }
        for id in matched {
            if let Some(face) = self.get(id) {
                if face.status != FontFaceLoadStatus::Loaded {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Implements `document.fonts.load(font, text = " ")` synchronously against a `FontDataLoader`.
    ///
    /// Only loads matching faces whose `unicode-range` intersects `text`, skipping unrelated
    /// subsets. Emits `Loading`, `LoadingDone`, and `LoadingError` events as appropriate.
    pub fn load(
        &mut self,
        font: &str,
        text: Option<&str>,
        now_ms: u64,
        loader: &mut dyn FontDataLoader,
    ) -> Result<Vec<FontFaceId>, FontFaceError> {
        let query = CssFontShorthand::parse(font)?;
        let sample = text.unwrap_or(" ");

        // Count how many family-matched faces were skipped due to unicode-range non-intersection.
        for fam in &query.families {
            for face in &self.faces {
                if face.normalized_family == *fam
                    && !sample.is_empty()
                    && !face.intersects_text(sample)
                {
                    self.metrics.subset_skips += 1;
                }
            }
        }

        let matched = self.match_faces(&query, sample);
        if matched.is_empty() {
            return Ok(Vec::new());
        }

        let mut started = Vec::new();
        for &id in &matched {
            if let Some(face) = self.get_mut(id) {
                if face.status == FontFaceLoadStatus::Loaded {
                    self.metrics.cache_hits += 1;
                } else if face.begin_load(now_ms) {
                    self.metrics.loads_started += 1;
                    started.push(id);
                }
            }
        }

        if !started.is_empty() {
            self.events.push(FontFaceSetEvent::Loading(started.clone()));
        }

        let mut succeeded = Vec::new();
        let mut failed = Vec::new();

        for &id in &started {
            let source = match self.get(id) {
                Some(face) => face.source.clone(),
                None => continue,
            };
            match loader.fetch_font(&source) {
                Ok(bytes) => {
                    let byte_len = bytes.len() as u64;
                    if let Some(face) = self.get_mut(id) {
                        face.complete_load(bytes, now_ms);
                    }
                    self.metrics.loads_succeeded += 1;
                    self.metrics.total_bytes_loaded += byte_len;
                    succeeded.push(id);
                }
                Err(reason) => {
                    if let Some(face) = self.get_mut(id) {
                        face.fail_load(reason);
                    }
                    self.metrics.loads_failed += 1;
                    failed.push(id);
                }
            }
        }

        if !succeeded.is_empty() {
            self.events.push(FontFaceSetEvent::LoadingDone(succeeded));
        }
        if !failed.is_empty() {
            self.events.push(FontFaceSetEvent::LoadingError(failed));
        }
        if self.is_ready() && !started.is_empty() {
            self.ready_generation += 1;
        }

        Ok(matched)
    }

    /// Starts asynchronous loads for matching faces without blocking on I/O.
    /// Call `complete_async_load` or `fail_async_load` when network responses arrive.
    pub fn start_async_load(
        &mut self,
        font: &str,
        text: Option<&str>,
        now_ms: u64,
    ) -> Result<Vec<FontFaceId>, FontFaceError> {
        let query = CssFontShorthand::parse(font)?;
        let sample = text.unwrap_or(" ");
        let matched = self.match_faces(&query, sample);
        let mut started = Vec::new();
        for &id in &matched {
            if let Some(face) = self.get_mut(id) {
                if face.status == FontFaceLoadStatus::Loaded {
                    self.metrics.cache_hits += 1;
                } else if face.begin_load(now_ms) {
                    self.metrics.loads_started += 1;
                    started.push(id);
                }
            }
        }
        if !started.is_empty() {
            self.events.push(FontFaceSetEvent::Loading(started.clone()));
        }
        Ok(started)
    }

    /// Completes an in-flight asynchronous face load at `now_ms`.
    pub fn complete_async_load(
        &mut self,
        id: FontFaceId,
        bytes: Vec<u8>,
        now_ms: u64,
    ) -> Result<FontDisplayPhase, FontFaceError> {
        let byte_len = bytes.len() as u64;
        let phase = {
            let face = self
                .get_mut(id)
                .ok_or(FontFaceError::FaceNotFound(id))?;
            face.complete_load(Arc::new(bytes), now_ms);
            face.display_phase(now_ms)
        };
        self.metrics.loads_succeeded += 1;
        self.metrics.total_bytes_loaded += byte_len;
        self.events.push(FontFaceSetEvent::LoadingDone(vec![id]));
        if self.is_ready() {
            self.ready_generation += 1;
        }
        Ok(phase)
    }

    /// Fails an in-flight asynchronous face load.
    pub fn fail_async_load(
        &mut self,
        id: FontFaceId,
        reason: impl Into<String>,
    ) -> Result<(), FontFaceError> {
        let face = self
            .get_mut(id)
            .ok_or(FontFaceError::FaceNotFound(id))?;
        face.fail_load(reason);
        self.metrics.loads_failed += 1;
        self.events.push(FontFaceSetEvent::LoadingError(vec![id]));
        if self.is_ready() {
            self.ready_generation += 1;
        }
        Ok(())
    }

    /// Evaluates `font-display` phases for all faces at `now_ms`.
    pub fn display_phases_at(&self, now_ms: u64) -> Vec<(FontFaceId, FontDisplayPhase)> {
        self.faces
            .iter()
            .map(|f| (f.id, f.display_phase(now_ms)))
            .collect()
    }

    /// Returns the soonest `font-display` transition deadline across all loading faces, if any.
    pub fn next_display_transition_ms(&self, now_ms: u64) -> Option<u64> {
        self.faces
            .iter()
            .filter_map(|f| f.timeline.next_transition_ms(now_ms))
            .min()
    }
}

// ============================================================================
// SECTION 2: `unicode-range` SUBSET MATCHER (`UnicodeRange`, `UnicodeRangeSet`,
//            `SubsetLoadPlanner`)
// ============================================================================

/// Maximum valid Unicode scalar value (`U+10FFFF`).
pub const MAX_UNICODE_CODEPOINT: u32 = 0x10_FFFF;

/// Error returned while parsing or validating a CSS `unicode-range` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnicodeRangeError {
    /// The input string contained no ranges.
    Empty,
    /// A token did not start with `U+` or `u+`.
    MissingPrefix(String),
    /// Hex digits or wildcard placement violated CSS Fonts 4 syntax.
    InvalidSyntax(String),
    /// Range start exceeded range end (e.g. `U+0100-0050`).
    InvertedRange {
        /// Start code point.
        start: u32,
        /// End code point.
        end: u32,
    },
    /// Code point exceeded `U+10FFFF`.
    OutOfRange(u32),
}

impl fmt::Display for UnicodeRangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty unicode-range list"),
            Self::MissingPrefix(tok) => write!(f, "unicode-range token missing 'U+' prefix: {tok}"),
            Self::InvalidSyntax(tok) => write!(f, "invalid unicode-range syntax: {tok}"),
            Self::InvertedRange { start, end } => {
                write!(f, "inverted unicode-range U+{start:X}-{end:X}")
            }
            Self::OutOfRange(cp) => write!(f, "code point U+{cp:X} exceeds U+10FFFF"),
        }
    }
}

impl std::error::Error for UnicodeRangeError {}

/// Inclusive Unicode code point range `[start, end]` where `start <= end <= 0x10FFFF`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnicodeRange {
    /// Inclusive starting Unicode code point.
    pub start: u32,
    /// Inclusive ending Unicode code point.
    pub end: u32,
}

impl UnicodeRange {
    /// Creates a validated inclusive range `[start, end]`.
    pub fn new(start: u32, end: u32) -> Result<Self, UnicodeRangeError> {
        if start > MAX_UNICODE_CODEPOINT {
            return Err(UnicodeRangeError::OutOfRange(start));
        }
        if end > MAX_UNICODE_CODEPOINT {
            return Err(UnicodeRangeError::OutOfRange(end));
        }
        if start > end {
            return Err(UnicodeRangeError::InvertedRange { start, end });
        }
        Ok(Self { start, end })
    }

    /// Creates a single code point range `[cp, cp]`.
    pub fn single(cp: u32) -> Result<Self, UnicodeRangeError> {
        Self::new(cp, cp)
    }

    /// Parses a single CSS `unicode-range` token:
    /// - Single code point: `U+0131`, `u+26`
    /// - Explicit range: `U+0000-00FF`, `U+1F600-1F64F`
    /// - Wildcard range: `U+20??`, `U+1F???`, `U+??????`
    pub fn parse(token: &str) -> Result<Self, UnicodeRangeError> {
        let trimmed = token.trim();
        let body = trimmed
            .strip_prefix("U+")
            .or_else(|| trimmed.strip_prefix("u+"))
            .ok_or_else(|| UnicodeRangeError::MissingPrefix(trimmed.to_string()))?;

        if body.is_empty() {
            return Err(UnicodeRangeError::InvalidSyntax(trimmed.to_string()));
        }

        if let Some((left, right)) = body.split_once('-') {
            // Explicit start-end range: wildcards are forbidden here per CSS Fonts 4.
            if left.is_empty()
                || right.is_empty()
                || left.len() > 6
                || right.len() > 6
                || left.contains('?')
                || right.contains('?')
                || right.contains('-')
            {
                return Err(UnicodeRangeError::InvalidSyntax(trimmed.to_string()));
            }
            let start = u32::from_str_radix(left, 16)
                .map_err(|_| UnicodeRangeError::InvalidSyntax(trimmed.to_string()))?;
            let end = u32::from_str_radix(right, 16)
                .map_err(|_| UnicodeRangeError::InvalidSyntax(trimmed.to_string()))?;
            return Self::new(start, end);
        }

        if body.len() > 6 {
            return Err(UnicodeRangeError::InvalidSyntax(trimmed.to_string()));
        }

        if body.contains('?') {
            // Wildcards must only appear as a trailing contiguous suffix.
            let mut seen_q = false;
            let mut start_val: u32 = 0;
            let mut end_val: u32 = 0;
            for ch in body.chars() {
                if ch == '?' {
                    seen_q = true;
                    start_val = (start_val << 4) | 0x0;
                    end_val = (end_val << 4) | 0xF;
                } else if seen_q {
                    return Err(UnicodeRangeError::InvalidSyntax(trimmed.to_string()));
                } else {
                    let digit = ch
                        .to_digit(16)
                        .ok_or_else(|| UnicodeRangeError::InvalidSyntax(trimmed.to_string()))?;
                    start_val = (start_val << 4) | digit;
                    end_val = (end_val << 4) | digit;
                }
            }
            if start_val > MAX_UNICODE_CODEPOINT {
                return Err(UnicodeRangeError::OutOfRange(start_val));
            }
            let clamped_end = end_val.min(MAX_UNICODE_CODEPOINT);
            return Self::new(start_val, clamped_end);
        }

        // Single code point.
        let cp = u32::from_str_radix(body, 16)
            .map_err(|_| UnicodeRangeError::InvalidSyntax(trimmed.to_string()))?;
        Self::single(cp)
    }

    /// Returns true if `cp` lies within `[self.start, self.end]`.
    #[inline]
    pub fn contains(self, cp: u32) -> bool {
        cp >= self.start && cp <= self.end
    }

    /// Returns the number of code points in this inclusive range.
    #[inline]
    pub fn len(self) -> u32 {
        (self.end - self.start) + 1
    }

    /// Returns true if this range is empty (always false for valid `UnicodeRange`).
    #[inline]
    pub fn is_empty(self) -> bool {
        self.start > self.end
    }

    /// Returns true if two ranges overlap.
    #[inline]
    pub fn overlaps(self, other: Self) -> bool {
        self.start <= other.end && other.start <= self.end
    }

    /// Returns true if two ranges overlap or are immediately adjacent (`self.end + 1 == other.start`).
    #[inline]
    pub fn overlaps_or_adjacent(self, other: Self) -> bool {
        self.start <= other.end.saturating_add(1) && other.start <= self.end.saturating_add(1)
    }

    /// Returns the intersection of two ranges, if non-empty.
    pub fn intersection(self, other: Self) -> Option<Self> {
        let s = self.start.max(other.start);
        let e = self.end.min(other.end);
        if s <= e {
            Some(Self { start: s, end: e })
        } else {
            None
        }
    }

    /// Formats this range in canonical CSS `unicode-range` notation.
    pub fn format_css(self) -> String {
        if self.start == self.end {
            format!("U+{:04X}", self.start)
        } else {
            format!("U+{:04X}-{:04X}", self.start, self.end)
        }
    }
}

/// Canonical, sorted, non-overlapping set of `UnicodeRange`s with `O(log N)` binary search
/// and an O(1) 128-bit ASCII bitmask fast path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnicodeRangeSet {
    /// Sorted, merged, non-overlapping ranges.
    ranges: Vec<UnicodeRange>,
    /// Fast-path bitmask for ASCII code points `0..128`.
    ascii_mask: u128,
}

impl Default for UnicodeRangeSet {
    fn default() -> Self {
        Self::all()
    }
}

impl UnicodeRangeSet {
    /// Creates an empty range set matching no code points.
    pub fn empty() -> Self {
        Self {
            ranges: Vec::new(),
            ascii_mask: 0,
        }
    }

    /// Creates a full Unicode range set (`U+0000-10FFFF`).
    pub fn all() -> Self {
        Self::from_ranges(vec![UnicodeRange {
            start: 0,
            end: MAX_UNICODE_CODEPOINT,
        }])
    }

    /// Builds a canonical sorted, merged `UnicodeRangeSet` from an arbitrary list of ranges.
    pub fn from_ranges(mut ranges: Vec<UnicodeRange>) -> Self {
        if ranges.is_empty() {
            return Self::empty();
        }
        ranges.sort_unstable_by_key(|r| (r.start, r.end));
        let mut merged: Vec<UnicodeRange> = Vec::with_capacity(ranges.len());
        for r in ranges {
            if let Some(last) = merged.last_mut() {
                if last.overlaps_or_adjacent(r) {
                    last.end = last.end.max(r.end);
                    continue;
                }
            }
            merged.push(r);
        }
        let ascii_mask = compute_ascii_mask(&merged);
        Self {
            ranges: merged,
            ascii_mask,
        }
    }

    /// Parses a comma-separated CSS `unicode-range` descriptor value.
    ///
    /// Example: `"U+0000-00FF, U+0131, U+0152-0153, U+20??, U+2122"`.
    pub fn parse(input: &str) -> Result<Self, UnicodeRangeError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(UnicodeRangeError::Empty);
        }
        let mut ranges = Vec::new();
        for part in trimmed.split(',') {
            let tok = part.trim();
            if tok.is_empty() {
                return Err(UnicodeRangeError::InvalidSyntax(trimmed.to_string()));
            }
            ranges.push(UnicodeRange::parse(tok)?);
        }
        Ok(Self::from_ranges(ranges))
    }

    /// Returns the canonical sorted, merged slice of ranges.
    pub fn ranges(&self) -> &[UnicodeRange] {
        &self.ranges
    }

    /// Returns the number of merged ranges.
    pub fn range_count(&self) -> usize {
        self.ranges.len()
    }

    /// Returns true if the set contains no code points.
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Returns the total number of distinct code points covered by this set.
    pub fn total_codepoints(&self) -> u32 {
        self.ranges.iter().map(|r| r.len()).sum()
    }

    /// `O(log N)` binary search membership check (with O(1) fast path for ASCII `< 128`).
    #[inline]
    pub fn contains_codepoint(&self, cp: u32) -> bool {
        if cp < 128 {
            return (self.ascii_mask & (1u128 << cp)) != 0;
        }
        let idx = self.ranges.partition_point(|r| r.start <= cp);
        if idx == 0 {
            return false;
        }
        self.ranges[idx - 1].contains(cp)
    }

    /// `O(log N)` membership check for a Rust `char`.
    #[inline]
    pub fn contains_char(&self, ch: char) -> bool {
        self.contains_codepoint(ch as u32)
    }

    /// Returns true if ANY character in `text` belongs to this `UnicodeRangeSet`.
    pub fn intersects_text(&self, text: &str) -> bool {
        if self.ranges.is_empty() {
            return false;
        }
        for ch in text.chars() {
            if self.contains_char(ch) {
                return true;
            }
        }
        false
    }

    /// Counts how many characters in `text` are covered by this `UnicodeRangeSet`.
    pub fn covered_char_count(&self, text: &str) -> usize {
        text.chars().filter(|&ch| self.contains_char(ch)).count()
    }

    /// Counts distinct code points in `text` covered by this `UnicodeRangeSet`.
    pub fn covered_distinct_codepoints(&self, text: &str) -> usize {
        let mut seen = HashSet::new();
        for ch in text.chars() {
            let cp = ch as u32;
            if self.contains_codepoint(cp) {
                seen.insert(cp);
            }
        }
        seen.len()
    }

    /// Returns all unique characters in `text` NOT covered by this set, in first-seen order.
    pub fn uncovered_chars(&self, text: &str) -> Vec<char> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for ch in text.chars() {
            if !self.contains_char(ch) && seen.insert(ch) {
                out.push(ch);
            }
        }
        out
    }

    /// Returns the fraction `[0.0, 1.0]` of characters in `text` covered by this set.
    pub fn coverage_ratio(&self, text: &str) -> f32 {
        let total = text.chars().count();
        if total == 0 {
            return 1.0;
        }
        self.covered_char_count(text) as f32 / total as f32
    }

    /// Returns the union of two `UnicodeRangeSet`s.
    pub fn union(&self, other: &Self) -> Self {
        let mut combined = Vec::with_capacity(self.ranges.len() + other.ranges.len());
        combined.extend_from_slice(&self.ranges);
        combined.extend_from_slice(&other.ranges);
        Self::from_ranges(combined)
    }

    /// Returns the intersection of two `UnicodeRangeSet`s in `O(N + M)` time.
    pub fn intersection(&self, other: &Self) -> Self {
        let mut out = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < self.ranges.len() && j < other.ranges.len() {
            let a = self.ranges[i];
            let b = other.ranges[j];
            if let Some(inter) = a.intersection(b) {
                out.push(inter);
            }
            if a.end < b.end {
                i += 1;
            } else {
                j += 1;
            }
        }
        Self::from_ranges(out)
    }

    /// Returns the set difference `self \ other` in `O(N + M)` time.
    pub fn difference(&self, other: &Self) -> Self {
        if other.is_empty() {
            return self.clone();
        }
        let mut out = Vec::new();
        let mut j = 0;
        for &a in &self.ranges {
            let mut cur_start = a.start;
            let cur_end = a.end;
            while j < other.ranges.len() && other.ranges[j].end < cur_start {
                j += 1;
            }
            let mut k = j;
            while k < other.ranges.len() && other.ranges[k].start <= cur_end {
                let b = other.ranges[k];
                if b.start > cur_start {
                    out.push(UnicodeRange {
                        start: cur_start,
                        end: b.start - 1,
                    });
                }
                if b.end >= cur_end {
                    cur_start = cur_end.saturating_add(1);
                    break;
                }
                cur_start = b.end + 1;
                k += 1;
            }
            if cur_start <= cur_end {
                out.push(UnicodeRange {
                    start: cur_start,
                    end: cur_end,
                });
            }
        }
        Self::from_ranges(out)
    }

    /// Formats the canonical merged set as a CSS `unicode-range` list.
    pub fn format_css(&self) -> String {
        self.ranges
            .iter()
            .map(|r| r.format_css())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Standard Google Fonts `latin` subset range.
    pub fn preset_latin() -> Self {
        Self::parse(
            "U+0000-00FF, U+0131, U+0152-0153, U+02BB-02BC, U+02C6, U+02DA, U+02DC, U+2000-206F, U+2074, U+20AC, U+2122, U+2191, U+2193, U+2212, U+2215, U+FEFF, U+FFFD",
        )
        .unwrap_or_else(|_| Self::empty())
    }

    /// Standard Google Fonts `latin-ext` subset range.
    pub fn preset_latin_ext() -> Self {
        Self::parse("U+0100-02AF, U+0304, U+0308, U+0329, U+1E00-1E9F, U+1EF2-1EFF, U+2020, U+20A0-20AB, U+20AD-20CF, U+2113, U+2C60-2C7F, U+A720-A7FF")
            .unwrap_or_else(|_| Self::empty())
    }

    /// Standard Cyrillic subset range.
    pub fn preset_cyrillic() -> Self {
        Self::parse("U+0301, U+0400-045F, U+0490-0491, U+04B0-04B1, U+2116")
            .unwrap_or_else(|_| Self::empty())
    }

    /// Standard Greek subset range.
    pub fn preset_greek() -> Self {
        Self::parse("U+0370-03FF, U+1F00-1FFF").unwrap_or_else(|_| Self::empty())
    }

    /// Standard Devanagari subset range.
    pub fn preset_devanagari() -> Self {
        Self::parse("U+0900-097F, U+1CD0-1CF9, U+200C-200D, U+20A8, U+20B9, U+25CC, U+A830-A839, U+A8E0-A8FF")
            .unwrap_or_else(|_| Self::empty())
    }

    /// Standard Emoji subset range (Emoticons, Misc Symbols & Pictographs, Transport, Supplemental, ZWJ/VS16).
    pub fn preset_emoji() -> Self {
        Self::parse(
            "U+200D, U+231A-231B, U+23E9-23FA, U+2600-27BF, U+FE0F, U+1F004-1F0CF, U+1F1E6-1F1FF, U+1F300-1F64F, U+1F680-1F6FF, U+1F900-1FAFF",
        )
        .unwrap_or_else(|_| Self::empty())
    }
}

fn compute_ascii_mask(ranges: &[UnicodeRange]) -> u128 {
    let mut mask: u128 = 0;
    for r in ranges {
        if r.start >= 128 {
            break;
        }
        let lo = r.start;
        let hi = r.end.min(127);
        for cp in lo..=hi {
            mask |= 1u128 << cp;
        }
    }
    mask
}

/// Metadata for a single downloadable font subset managed by `SubsetLoadPlanner`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsetDescriptor {
    /// Human-readable subset name (e.g. `"latin"`, `"cyrillic"`, `"devanagari"`, `"emoji"`).
    pub name: String,
    /// Download URL or asset key for this subset.
    pub url: String,
    /// Estimated compressed transfer size in bytes (for bandwidth savings estimation).
    pub estimated_bytes: u64,
    /// Tie-breaking priority (higher loads first).
    pub priority: i32,
    /// Canonical `unicode-range` set covered by this subset.
    pub ranges: UnicodeRangeSet,
}

impl SubsetDescriptor {
    /// Creates a new subset descriptor from a CSS `unicode-range` string.
    pub fn new(
        name: impl Into<String>,
        url: impl Into<String>,
        unicode_range: &str,
        estimated_bytes: u64,
    ) -> Result<Self, UnicodeRangeError> {
        Ok(Self {
            name: name.into(),
            url: url.into(),
            estimated_bytes,
            priority: 0,
            ranges: UnicodeRangeSet::parse(unicode_range)?,
        })
    }

    /// Sets the tie-breaking priority.
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }
}

/// One selected subset entry in a `SubsetLoadPlan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSubset {
    /// Index of the subset inside `SubsetLoadPlanner`.
    pub subset_index: usize,
    /// Subset name.
    pub name: String,
    /// Subset URL.
    pub url: String,
    /// Number of distinct code points in the document text matched by this subset.
    pub matched_distinct_codepoints: usize,
    /// Estimated transfer size in bytes.
    pub estimated_bytes: u64,
}

/// Result of `SubsetLoadPlanner::plan_for_text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsetLoadPlan {
    /// Subsets selected to load (ONLY those intersecting the document text).
    pub selected: Vec<PlannedSubset>,
    /// Subset names skipped because their `unicode-range` did not intersect the text.
    pub skipped_names: Vec<String>,
    /// Distinct code points in the text not covered by any registered subset.
    pub uncovered_codepoints: Vec<u32>,
    /// Total estimated bytes for selected subsets.
    pub total_selected_bytes: u64,
    /// Estimated bytes saved compared to downloading all registered subsets.
    pub estimated_bytes_saved: u64,
}

/// Plans minimal font subset downloads for a given document text using `unicode-range` matching.
#[derive(Debug, Clone, Default)]
pub struct SubsetLoadPlanner {
    subsets: Vec<SubsetDescriptor>,
}

impl SubsetLoadPlanner {
    /// Creates an empty `SubsetLoadPlanner`.
    pub fn new() -> Self {
        Self {
            subsets: Vec::new(),
        }
    }

    /// Registers a subset and returns its index.
    pub fn add_subset(&mut self, subset: SubsetDescriptor) -> usize {
        let idx = self.subsets.len();
        self.subsets.push(subset);
        idx
    }

    /// Returns all registered subsets.
    pub fn subsets(&self) -> &[SubsetDescriptor] {
        &self.subsets
    }

    /// Plans which subsets must be loaded for `text`.
    ///
    /// Selects ONLY the subsets whose `unicode-range` intersects at least one code point in `text`.
    pub fn plan_for_text(&self, text: &str) -> SubsetLoadPlan {
        self.plan_incremental(text, &[])
    }

    /// Plans newly required subsets for `text`, excluding subsets already present in `already_loaded`.
    pub fn plan_incremental(&self, text: &str, already_loaded: &[usize]) -> SubsetLoadPlan {
        let loaded_set: HashSet<usize> = already_loaded.iter().copied().collect();
        let distinct_cps: BTreeSet<u32> = text.chars().map(|c| c as u32).collect();

        let total_all_bytes: u64 = self.subsets.iter().map(|s| s.estimated_bytes).sum();
        let mut selected = Vec::new();
        let mut skipped_names = Vec::new();
        let mut covered_cps = HashSet::new();

        for (idx, subset) in self.subsets.iter().enumerate() {
            let mut matched_count = 0usize;
            for &cp in &distinct_cps {
                if subset.ranges.contains_codepoint(cp) {
                    matched_count += 1;
                    covered_cps.insert(cp);
                }
            }
            if matched_count > 0 && !loaded_set.contains(&idx) {
                selected.push(PlannedSubset {
                    subset_index: idx,
                    name: subset.name.clone(),
                    url: subset.url.clone(),
                    matched_distinct_codepoints: matched_count,
                    estimated_bytes: subset.estimated_bytes,
                });
            } else {
                skipped_names.push(subset.name.clone());
            }
        }

        // Order selected subsets by priority desc, then matched distinct code points desc, then index asc.
        selected.sort_by(|a, b| {
            let pa = self.subsets[a.subset_index].priority;
            let pb = self.subsets[b.subset_index].priority;
            pb.cmp(&pa)
                .then_with(|| b.matched_distinct_codepoints.cmp(&a.matched_distinct_codepoints))
                .then_with(|| a.subset_index.cmp(&b.subset_index))
        });

        let uncovered_codepoints: Vec<u32> = distinct_cps
            .into_iter()
            .filter(|cp| !covered_cps.contains(cp))
            .collect();

        let total_selected_bytes: u64 = selected.iter().map(|s| s.estimated_bytes).sum();
        let estimated_bytes_saved = total_all_bytes.saturating_sub(total_selected_bytes);

        SubsetLoadPlan {
            selected,
            skipped_names,
            uncovered_codepoints,
            total_selected_bytes,
            estimated_bytes_saved,
        }
    }

    /// Greedy minimum-set-cover planner for overlapping subsets (e.g. when a superset and
    /// narrower subsets coexist). Picks subsets maximizing newly covered code points per byte.
    pub fn plan_minimal_cover(&self, text: &str) -> SubsetLoadPlan {
        let mut remaining: BTreeSet<u32> = text.chars().map(|c| c as u32).collect();
        let total_all_bytes: u64 = self.subsets.iter().map(|s| s.estimated_bytes).sum();
        let mut chosen_indices = HashSet::new();
        let mut selected = Vec::new();

        loop {
            if remaining.is_empty() {
                break;
            }
            let mut best: Option<(usize, usize, f64)> = None;
            for (idx, subset) in self.subsets.iter().enumerate() {
                if chosen_indices.contains(&idx) {
                    continue;
                }
                let newly_covered = remaining
                    .iter()
                    .filter(|&&cp| subset.ranges.contains_codepoint(cp))
                    .count();
                if newly_covered == 0 {
                    continue;
                }
                let weight = subset.estimated_bytes.max(1) as f64;
                let score = newly_covered as f64 / weight;
                let better = match best {
                    None => true,
                    Some((b_idx, b_cov, b_score)) => {
                        score > b_score + 1e-12
                            || ((score - b_score).abs() <= 1e-12 && newly_covered > b_cov)
                            || ((score - b_score).abs() <= 1e-12
                                && newly_covered == b_cov
                                && self.subsets[idx].priority > self.subsets[b_idx].priority)
                    }
                };
                if better {
                    best = Some((idx, newly_covered, score));
                }
            }

            let Some((best_idx, newly_covered, _)) = best else {
                break;
            };
            chosen_indices.insert(best_idx);
            let subset = &self.subsets[best_idx];
            remaining.retain(|&cp| !subset.ranges.contains_codepoint(cp));
            selected.push(PlannedSubset {
                subset_index: best_idx,
                name: subset.name.clone(),
                url: subset.url.clone(),
                matched_distinct_codepoints: newly_covered,
                estimated_bytes: subset.estimated_bytes,
            });
        }

        let skipped_names = self
            .subsets
            .iter()
            .enumerate()
            .filter(|(idx, _)| !chosen_indices.contains(idx))
            .map(|(_, s)| s.name.clone())
            .collect();

        let total_selected_bytes: u64 = selected.iter().map(|s| s.estimated_bytes).sum();
        let estimated_bytes_saved = total_all_bytes.saturating_sub(total_selected_bytes);

        SubsetLoadPlan {
            selected,
            skipped_names,
            uncovered_codepoints: remaining.into_iter().collect(),
            total_selected_bytes,
            estimated_bytes_saved,
        }
    }
}

// ============================================================================
// SECTION 3: OPENTYPE `COLRv1` + `CPAL` VECTOR COLOR EMOJI
// ============================================================================

/// Error returned while parsing or evaluating OpenType SFNT, `CPAL`, or `COLR` v0/v1 tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColrError {
    /// Unexpected end of binary table data.
    UnexpectedEof {
        /// Byte offset where the out-of-bounds read was attempted.
        offset: usize,
        /// Number of bytes requested.
        needed: usize,
        /// Total buffer length.
        available: usize,
    },
    /// Unsupported table version.
    UnsupportedVersion {
        /// 4-byte OpenType table tag (e.g. `"CPAL"`, `"COLR"`).
        table: &'static str,
        /// Encountered version number.
        version: u16,
    },
    /// Malformed or unsupported paint format byte in `COLR` v1.
    UnsupportedPaintFormat(u8),
    /// Malformed `ExtendMode` value (valid values are 0, 1, 2).
    InvalidExtendMode(u8),
    /// Malformed `CompositeMode` value (valid values are 0..=27).
    InvalidCompositeMode(u8),
    /// Invalid or out-of-bounds offset inside a table.
    InvalidOffset {
        /// Contextual description.
        context: &'static str,
        /// Raw offset value.
        offset: usize,
    },
    /// Cycle detected in the `COLR` v1 Paint DAG (either paint offset cycle or `PaintColrGlyph` cycle).
    CycleDetected {
        /// Byte offset or glyph ID where the cycle closed.
        node: usize,
    },
    /// Evaluation exceeded the maximum allowed Paint DAG recursion depth.
    MaxDepthExceeded {
        /// Configured recursion depth limit.
        limit: usize,
    },
    /// Evaluation exceeded the maximum allowed paint operation budget.
    OperationBudgetExceeded {
        /// Configured operation limit.
        limit: usize,
    },
    /// Requested glyph ID is not present in the `COLR` table.
    GlyphNotFound(u16),
    /// Invalid canvas dimensions (width or height is 0 or too large).
    InvalidCanvasDimensions {
        /// Requested width in pixels.
        width: u32,
        /// Requested height in pixels.
        height: u32,
    },
    /// Table missing from an SFNT container.
    MissingTable([u8; 4]),
}

impl fmt::Display for ColrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof {
                offset,
                needed,
                available,
            } => write!(
                f,
                "unexpected EOF at offset {offset} (needed {needed} bytes, buffer len {available})"
            ),
            Self::UnsupportedVersion { table, version } => {
                write!(f, "unsupported {table} table version {version}")
            }
            Self::UnsupportedPaintFormat(fmt_id) => {
                write!(f, "unsupported COLRv1 paint format {fmt_id}")
            }
            Self::InvalidExtendMode(m) => write!(f, "invalid COLRv1 extend mode {m}"),
            Self::InvalidCompositeMode(m) => write!(f, "invalid COLRv1 composite mode {m}"),
            Self::InvalidOffset { context, offset } => {
                write!(f, "invalid offset {offset} in {context}")
            }
            Self::CycleDetected { node } => {
                write!(f, "cycle detected in COLRv1 paint DAG at node {node}")
            }
            Self::MaxDepthExceeded { limit } => {
                write!(f, "COLRv1 paint DAG exceeded max depth {limit}")
            }
            Self::OperationBudgetExceeded { limit } => {
                write!(f, "COLRv1 evaluation exceeded operation budget {limit}")
            }
            Self::GlyphNotFound(gid) => write!(f, "glyph {gid} not found in COLR table"),
            Self::InvalidCanvasDimensions { width, height } => {
                write!(f, "invalid canvas dimensions {width}x{height}")
            }
            Self::MissingTable(tag) => {
                let s = String::from_utf8_lossy(tag);
                write!(f, "SFNT table '{s}' not found")
            }
        }
    }
}

impl std::error::Error for ColrError {}

/// Safe bounds-checked big-endian binary reader for OpenType tables.
#[derive(Debug, Clone, Copy)]
pub struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    /// Creates a reader positioned at byte 0.
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Creates a reader positioned at `offset`.
    pub fn at(data: &'a [u8], offset: usize) -> Result<Self, ColrError> {
        if offset > data.len() {
            return Err(ColrError::UnexpectedEof {
                offset,
                needed: 0,
                available: data.len(),
            });
        }
        Ok(Self { data, pos: offset })
    }

    /// Current byte position.
    #[inline]
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Remaining unread bytes.
    #[inline]
    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    /// Underlying byte slice.
    #[inline]
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Reads an exact slice of `len` bytes and advances `pos`.
    pub fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], ColrError> {
        let end = self.pos.checked_add(len).ok_or(ColrError::UnexpectedEof {
            offset: self.pos,
            needed: len,
            available: self.data.len(),
        })?;
        if end > self.data.len() {
            return Err(ColrError::UnexpectedEof {
                offset: self.pos,
                needed: len,
                available: self.data.len(),
            });
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    /// Reads a big-endian `u8`.
    pub fn read_u8(&mut self) -> Result<u8, ColrError> {
        Ok(self.read_bytes(1)?[0])
    }

    /// Reads a signed `i8`.
    pub fn read_i8(&mut self) -> Result<i8, ColrError> {
        Ok(self.read_u8()? as i8)
    }

    /// Reads a big-endian `u16`.
    pub fn read_u16(&mut self) -> Result<u16, ColrError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    /// Reads a big-endian `i16`.
    pub fn read_i16(&mut self) -> Result<i16, ColrError> {
        let b = self.read_bytes(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    /// Reads a big-endian 24-bit unsigned integer (`Offset24`).
    pub fn read_u24(&mut self) -> Result<u32, ColrError> {
        let b = self.read_bytes(3)?;
        Ok(((b[0] as u32) << 16) | ((b[1] as u32) << 8) | (b[2] as u32))
    }

    /// Reads a big-endian `u32`.
    pub fn read_u32(&mut self) -> Result<u32, ColrError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Reads a big-endian `i32`.
    pub fn read_i32(&mut self) -> Result<i32, ColrError> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Reads a 4-byte OpenType tag.
    pub fn read_tag(&mut self) -> Result<[u8; 4], ColrError> {
        let b = self.read_bytes(4)?;
        Ok([b[0], b[1], b[2], b[3]])
    }

    /// Reads an OpenType `F2DOT14` (2.14 signed fixed-point) as `f32`.
    pub fn read_f2dot14(&mut self) -> Result<f32, ColrError> {
        let raw = self.read_i16()?;
        Ok(raw as f32 / 16384.0)
    }

    /// Reads an OpenType `Fixed` (16.16 signed fixed-point) as `f32`.
    pub fn read_fixed(&mut self) -> Result<f32, ColrError> {
        let raw = self.read_i32()?;
        Ok(raw as f32 / 65536.0)
    }
}

/// Record of a single OpenType SFNT table in a font binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SfntTableRecord {
    /// 4-byte table tag (e.g. `*b"COLR"`, `*b"CPAL"`, `*b"CBLC"`, `*b"CBDT"`).
    pub tag: [u8; 4],
    /// Table checksum.
    pub checksum: u32,
    /// Byte offset from start of font file.
    pub offset: u32,
    /// Byte length of the table.
    pub length: u32,
}

/// Lightweight OpenType SFNT table directory reader for extracting color tables from TTF/OTF bytes.
#[derive(Debug, Clone)]
pub struct SfntTableDirectory {
    /// SFNT version signature (`0x00010000`, `OTTO`, `true`).
    pub sfnt_version: u32,
    /// Table records indexed by 4-byte tag.
    pub tables: BTreeMap<[u8; 4], SfntTableRecord>,
}

impl SfntTableDirectory {
    /// Parses the SFNT offset table and table records from `font_bytes`.
    pub fn parse(font_bytes: &[u8]) -> Result<Self, ColrError> {
        let mut r = BinReader::new(font_bytes);
        let sfnt_version = r.read_u32()?;
        let num_tables = r.read_u16()? as usize;
        let _search_range = r.read_u16()?;
        let _entry_selector = r.read_u16()?;
        let _range_shift = r.read_u16()?;

        let mut tables = BTreeMap::new();
        for _ in 0..num_tables {
            let tag = r.read_tag()?;
            let checksum = r.read_u32()?;
            let offset = r.read_u32()?;
            let length = r.read_u32()?;
            tables.insert(
                tag,
                SfntTableRecord {
                    tag,
                    checksum,
                    offset,
                    length,
                },
            );
        }
        Ok(Self {
            sfnt_version,
            tables,
        })
    }

    /// Returns the raw byte slice for `tag`, bounds-checked against `font_bytes`.
    pub fn table_slice<'a>(&self, font_bytes: &'a [u8], tag: [u8; 4]) -> Result<&'a [u8], ColrError> {
        let rec = self.tables.get(&tag).ok_or(ColrError::MissingTable(tag))?;
        let start = rec.offset as usize;
        let len = rec.length as usize;
        let end = start.checked_add(len).ok_or(ColrError::InvalidOffset {
            context: "SFNT table record",
            offset: start,
        })?;
        if end > font_bytes.len() {
            return Err(ColrError::UnexpectedEof {
                offset: start,
                needed: len,
                available: font_bytes.len(),
            });
        }
        Ok(&font_bytes[start..end])
    }

    /// Returns true if `tag` is present in the SFNT directory.
    pub fn has_table(&self, tag: [u8; 4]) -> bool {
        self.tables.contains_key(&tag)
    }
}

/// Straight (non-premultiplied) 8-bit RGBA color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RgbaColor {
    /// Red channel `0..=255`.
    pub r: u8,
    /// Green channel `0..=255`.
    pub g: u8,
    /// Blue channel `0..=255`.
    pub b: u8,
    /// Alpha channel `0..=255`.
    pub a: u8,
}

impl RgbaColor {
    /// Opaque black.
    pub const BLACK: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    /// Opaque white.
    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };
    /// Fully transparent black.
    pub const TRANSPARENT: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    /// Constructs an `RgbaColor`.
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Converts from OpenType `CPAL` BGRA byte order.
    pub const fn from_bgra(b: u8, g: u8, r: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Scales alpha by `factor` in `[0.0, 1.0]`.
    pub fn with_alpha_scale(self, factor: f32) -> Self {
        let clamped = factor.clamp(0.0, 1.0);
        let a = ((self.a as f32) * clamped).round().clamp(0.0, 255.0) as u8;
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            a,
        }
    }

    /// Converts to normalized floating-point premultiplied RGBA `[r, g, b, a]` in `0.0..=1.0`.
    #[inline]
    pub fn to_premul_f32(self) -> [f32; 4] {
        let a = self.a as f32 / 255.0;
        [
            (self.r as f32 / 255.0) * a,
            (self.g as f32 / 255.0) * a,
            (self.b as f32 / 255.0) * a,
            a,
        ]
    }

    /// Converts from premultiplied floating-point RGBA `[r, g, b, a]` back to straight 8-bit RGBA.
    #[inline]
    pub fn from_premul_f32(p: [f32; 4]) -> Self {
        let a = p[3].clamp(0.0, 1.0);
        if a <= 1e-6 {
            return Self::TRANSPARENT;
        }
        let inv_a = 1.0 / a;
        Self {
            r: ((p[0] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8,
            g: ((p[1] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8,
            b: ((p[2] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8,
            a: (a * 255.0).round() as u8,
        }
    }
}

/// OpenType `CPAL` v1 palette type bitflags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpalPaletteType(pub u32);

impl CpalPaletteType {
    /// Palette is usable with a light background.
    pub const USABLE_WITH_LIGHT_BACKGROUND: u32 = 0x0001;
    /// Palette is usable with a dark background.
    pub const USABLE_WITH_DARK_BACKGROUND: u32 = 0x0002;

    /// Returns true if the palette is marked suitable for light backgrounds.
    pub fn usable_with_light(self) -> bool {
        (self.0 & Self::USABLE_WITH_LIGHT_BACKGROUND) != 0
    }

    /// Returns true if the palette is marked suitable for dark backgrounds.
    pub fn usable_with_dark(self) -> bool {
        (self.0 & Self::USABLE_WITH_DARK_BACKGROUND) != 0
    }
}

/// Special `CPAL` palette entry index indicating the current foreground text color.
pub const CPAL_FOREGROUND_COLOR_INDEX: u16 = 0xFFFF;

/// Parsed OpenType `CPAL` (Color Palette) table supporting versions 0 and 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpalTable {
    /// Table version (`0` or `1`).
    pub version: u16,
    /// Number of entries per palette.
    pub num_palette_entries: u16,
    /// Starting index into `color_records` for each palette.
    pub color_record_indices: Vec<u16>,
    /// Flat array of RGBA colors (decoded from on-disk BGRA).
    pub color_records: Vec<RgbaColor>,
    /// Optional v1 palette type flags (one per palette).
    pub palette_types: Vec<CpalPaletteType>,
    /// Optional v1 palette label `name` table IDs.
    pub palette_labels: Vec<u16>,
    /// Optional v1 palette entry label `name` table IDs.
    pub palette_entry_labels: Vec<u16>,
}

impl CpalTable {
    /// Parses a binary OpenType `CPAL` table (v0 or v1).
    pub fn parse(data: &[u8]) -> Result<Self, ColrError> {
        let mut r = BinReader::new(data);
        let version = r.read_u16()?;
        if version > 1 {
            return Err(ColrError::UnsupportedVersion {
                table: "CPAL",
                version,
            });
        }
        let num_palette_entries = r.read_u16()?;
        let num_palettes = r.read_u16()? as usize;
        let num_color_records = r.read_u16()? as usize;
        let color_records_offset = r.read_u32()? as usize;

        let mut color_record_indices = Vec::with_capacity(num_palettes);
        for _ in 0..num_palettes {
            color_record_indices.push(r.read_u16()?);
        }

        let mut palette_types = Vec::new();
        let mut palette_labels = Vec::new();
        let mut palette_entry_labels = Vec::new();

        if version == 1 {
            let palette_types_offset = r.read_u32()? as usize;
            let palette_labels_offset = r.read_u32()? as usize;
            let palette_entry_labels_offset = r.read_u32()? as usize;

            if palette_types_offset != 0 {
                let mut tr = BinReader::at(data, palette_types_offset)?;
                palette_types.reserve(num_palettes);
                for _ in 0..num_palettes {
                    palette_types.push(CpalPaletteType(tr.read_u32()?));
                }
            }
            if palette_labels_offset != 0 {
                let mut lr = BinReader::at(data, palette_labels_offset)?;
                palette_labels.reserve(num_palettes);
                for _ in 0..num_palettes {
                    palette_labels.push(lr.read_u16()?);
                }
            }
            if palette_entry_labels_offset != 0 {
                let mut elr = BinReader::at(data, palette_entry_labels_offset)?;
                palette_entry_labels.reserve(num_palette_entries as usize);
                for _ in 0..num_palette_entries {
                    palette_entry_labels.push(elr.read_u16()?);
                }
            }
        }

        let mut cr = BinReader::at(data, color_records_offset)?;
        let mut color_records = Vec::with_capacity(num_color_records);
        for _ in 0..num_color_records {
            let b = cr.read_u8()?;
            let g = cr.read_u8()?;
            let red = cr.read_u8()?;
            let a = cr.read_u8()?;
            color_records.push(RgbaColor::from_bgra(b, g, red, a));
        }

        Ok(Self {
            version,
            num_palette_entries,
            color_record_indices,
            color_records,
            palette_types,
            palette_labels,
            palette_entry_labels,
        })
    }

    /// Number of palettes defined in this `CPAL` table.
    pub fn num_palettes(&self) -> usize {
        self.color_record_indices.len()
    }

    /// Resolves `(palette_index, entry_index)` to an `RgbaColor`, honoring `0xFFFF` foreground
    /// color, optional CSS `@font-palette-values` overrides, and `alpha_scale`.
    pub fn resolve_color(
        &self,
        palette_index: u16,
        entry_index: u16,
        foreground: RgbaColor,
        alpha_scale: f32,
        overrides: Option<&HashMap<u16, RgbaColor>>,
    ) -> RgbaColor {
        if entry_index == CPAL_FOREGROUND_COLOR_INDEX {
            return foreground.with_alpha_scale(alpha_scale);
        }
        if let Some(ov) = overrides {
            if let Some(&color) = ov.get(&entry_index) {
                return color.with_alpha_scale(alpha_scale);
            }
        }
        let base_idx = match self.color_record_indices.get(palette_index as usize) {
            Some(&i) => i as usize,
            None => match self.color_record_indices.first() {
                Some(&i) => i as usize,
                None => return foreground.with_alpha_scale(alpha_scale),
            },
        };
        let record_idx = base_idx + entry_index as usize;
        self.color_records
            .get(record_idx)
            .copied()
            .unwrap_or(foreground)
            .with_alpha_scale(alpha_scale)
    }

    /// Selects the first palette flagged for dark backgrounds (or light backgrounds when `dark == false`).
    pub fn find_palette_for_theme(&self, dark: bool) -> u16 {
        for (idx, pt) in self.palette_types.iter().enumerate() {
            if (dark && pt.usable_with_dark()) || (!dark && pt.usable_with_light()) {
                return idx as u16;
            }
        }
        0
    }
}

/// OpenType `COLR` v1 gradient `ExtendMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExtendMode {
    /// Clamp coordinates outside `[0, 1]` to the edge stop colors.
    #[default]
    Pad = 0,
    /// Tile coordinates modulo `1.0`.
    Repeat = 1,
    /// Mirror coordinates every unit interval (`0..1..0..1`).
    Reflect = 2,
}

impl ExtendMode {
    /// Decodes an OpenType `Extend` byte (`0 = Pad, 1 = Repeat, 2 = Reflect`).
    pub fn from_u8(val: u8) -> Result<Self, ColrError> {
        match val {
            0 => Ok(Self::Pad),
            1 => Ok(Self::Repeat),
            2 => Ok(Self::Reflect),
            other => Err(ColrError::InvalidExtendMode(other)),
        }
    }

    /// Maps an arbitrary gradient parameter `t` into `[0.0, 1.0]` according to this extend mode.
    #[inline]
    pub fn apply(self, t: f32) -> f32 {
        match self {
            Self::Pad => t.clamp(0.0, 1.0),
            Self::Repeat => t.rem_euclid(1.0),
            Self::Reflect => {
                let period = t.rem_euclid(2.0);
                if period <= 1.0 {
                    period
                } else {
                    2.0 - period
                }
            }
        }
    }
}

/// Single color stop in a `COLR` v1 `ColorLine`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorStop {
    /// Normalized stop offset (`F2DOT14`).
    pub stop_offset: f32,
    /// Index into `CPAL` palette (or `0xFFFF` for foreground color).
    pub palette_index: u16,
    /// Alpha multiplier (`F2DOT14`, `0.0..=1.0`).
    pub alpha: f32,
}

/// Gradient color ramp (`ExtendMode` + ordered `ColorStop` list).
#[derive(Debug, Clone, PartialEq)]
pub struct ColorLine {
    /// Gradient extend mode outside the stop range.
    pub extend: ExtendMode,
    /// Ordered list of color stops.
    pub stops: Vec<ColorStop>,
}

impl ColorLine {
    /// Evaluates the color line at parameter `t`, normalizing stop ranges per OpenType `COLRv1` spec.
    pub fn sample(
        &self,
        t: f32,
        cpal: &CpalTable,
        palette_index: u16,
        foreground: RgbaColor,
        overrides: Option<&HashMap<u16, RgbaColor>>,
    ) -> [f32; 4] {
        if self.stops.is_empty() {
            return [0.0; 4];
        }
        if self.stops.len() == 1 {
            let s = self.stops[0];
            return cpal
                .resolve_color(palette_index, s.palette_index, foreground, s.alpha, overrides)
                .to_premul_f32();
        }

        // OpenType COLRv1 normalizes stop range [t_min, t_max] to [0, 1] before applying ExtendMode.
        let mut sorted = self.stops.clone();
        sorted.sort_by(|a, b| a.stop_offset.total_cmp(&b.stop_offset));

        let t_min = sorted.first().map(|s| s.stop_offset).unwrap_or(0.0);
        let t_max = sorted.last().map(|s| s.stop_offset).unwrap_or(1.0);
        let span = t_max - t_min;

        let u = if span.abs() <= 1e-6 {
            if t < t_min {
                0.0
            } else {
                1.0
            }
        } else {
            self.extend.apply((t - t_min) / span)
        };

        let mapped_t = t_min + u * span;

        // Find enclosing stops [prev, next].
        if mapped_t <= sorted[0].stop_offset {
            let s = sorted[0];
            return cpal
                .resolve_color(palette_index, s.palette_index, foreground, s.alpha, overrides)
                .to_premul_f32();
        }
        let last = sorted[sorted.len() - 1];
        if mapped_t >= last.stop_offset {
            return cpal
                .resolve_color(
                    palette_index,
                    last.palette_index,
                    foreground,
                    last.alpha,
                    overrides,
                )
                .to_premul_f32();
        }

        for pair in sorted.windows(2) {
            let s0 = pair[0];
            let s1 = pair[1];
            if mapped_t >= s0.stop_offset && mapped_t <= s1.stop_offset {
                let seg = s1.stop_offset - s0.stop_offset;
                let frac = if seg.abs() <= 1e-6 {
                    1.0
                } else {
                    ((mapped_t - s0.stop_offset) / seg).clamp(0.0, 1.0)
                };
                let c0 = cpal
                    .resolve_color(
                        palette_index,
                        s0.palette_index,
                        foreground,
                        s0.alpha,
                        overrides,
                    )
                    .to_premul_f32();
                let c1 = cpal
                    .resolve_color(
                        palette_index,
                        s1.palette_index,
                        foreground,
                        s1.alpha,
                        overrides,
                    )
                    .to_premul_f32();
                return [
                    c0[0] + (c1[0] - c0[0]) * frac,
                    c0[1] + (c1[1] - c0[1]) * frac,
                    c0[2] + (c1[2] - c0[2]) * frac,
                    c0[3] + (c1[3] - c0[3]) * frac,
                ];
            }
        }

        cpal.resolve_color(
            palette_index,
            last.palette_index,
            foreground,
            last.alpha,
            overrides,
        )
        .to_premul_f32()
    }
}

/// All 28 OpenType `COLR` v1 `CompositeMode` values (Porter-Duff + CSS Blend Modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CompositeMode {
    /// Porter-Duff Clear (`0`).
    Clear = 0,
    /// Porter-Duff Source (`1`).
    Src = 1,
    /// Porter-Duff Destination (`2`).
    Dest = 2,
    /// Porter-Duff Source-Over (`3`).
    SrcOver = 3,
    /// Porter-Duff Destination-Over (`4`).
    DestOver = 4,
    /// Porter-Duff Source-In (`5`).
    SrcIn = 5,
    /// Porter-Duff Destination-In (`6`).
    DestIn = 6,
    /// Porter-Duff Source-Out (`7`).
    SrcOut = 7,
    /// Porter-Duff Destination-Out (`8`).
    DestOut = 8,
    /// Porter-Duff Source-Atop (`9`).
    SrcAtop = 9,
    /// Porter-Duff Destination-Atop (`10`).
    DestAtop = 10,
    /// Porter-Duff XOR (`11`).
    Xor = 11,
    /// Porter-Duff Plus / Lighter (`12`).
    Plus = 12,
    /// CSS Screen blend (`13`).
    Screen = 13,
    /// CSS Overlay blend (`14`).
    Overlay = 14,
    /// CSS Darken blend (`15`).
    Darken = 15,
    /// CSS Lighten blend (`16`).
    Lighten = 16,
    /// CSS Color-Dodge blend (`17`).
    ColorDodge = 17,
    /// CSS Color-Burn blend (`18`).
    ColorBurn = 18,
    /// CSS Hard-Light blend (`19`).
    HardLight = 19,
    /// CSS Soft-Light blend (`20`).
    SoftLight = 20,
    /// CSS Difference blend (`21`).
    Difference = 21,
    /// CSS Exclusion blend (`22`).
    Exclusion = 22,
    /// CSS Multiply blend (`23`).
    Multiply = 23,
    /// CSS HSL Hue blend (`24`).
    HslHue = 24,
    /// CSS HSL Saturation blend (`25`).
    HslSaturation = 25,
    /// CSS HSL Color blend (`26`).
    HslColor = 26,
    /// CSS HSL Luminosity blend (`27`).
    HslLuminosity = 27,
}

impl CompositeMode {
    /// Decodes an OpenType `CompositeMode` byte (`0..=27`).
    pub fn from_u8(val: u8) -> Result<Self, ColrError> {
        match val {
            0 => Ok(Self::Clear),
            1 => Ok(Self::Src),
            2 => Ok(Self::Dest),
            3 => Ok(Self::SrcOver),
            4 => Ok(Self::DestOver),
            5 => Ok(Self::SrcIn),
            6 => Ok(Self::DestIn),
            7 => Ok(Self::SrcOut),
            8 => Ok(Self::DestOut),
            9 => Ok(Self::SrcAtop),
            10 => Ok(Self::DestAtop),
            11 => Ok(Self::Xor),
            12 => Ok(Self::Plus),
            13 => Ok(Self::Screen),
            14 => Ok(Self::Overlay),
            15 => Ok(Self::Darken),
            16 => Ok(Self::Lighten),
            17 => Ok(Self::ColorDodge),
            18 => Ok(Self::ColorBurn),
            19 => Ok(Self::HardLight),
            20 => Ok(Self::SoftLight),
            21 => Ok(Self::Difference),
            22 => Ok(Self::Exclusion),
            23 => Ok(Self::Multiply),
            24 => Ok(Self::HslHue),
            25 => Ok(Self::HslSaturation),
            26 => Ok(Self::HslColor),
            27 => Ok(Self::HslLuminosity),
            other => Err(ColrError::InvalidCompositeMode(other)),
        }
    }

    /// Composites premultiplied `src` over premultiplied `dst` according to this mode.
    pub fn composite_premul(self, src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
        let sa = src[3].clamp(0.0, 1.0);
        let da = dst[3].clamp(0.0, 1.0);

        match self {
            Self::Clear => [0.0; 4],
            Self::Src => src,
            Self::Dest => dst,
            Self::SrcOver => [
                src[0] + dst[0] * (1.0 - sa),
                src[1] + dst[1] * (1.0 - sa),
                src[2] + dst[2] * (1.0 - sa),
                sa + da * (1.0 - sa),
            ],
            Self::DestOver => [
                dst[0] + src[0] * (1.0 - da),
                dst[1] + src[1] * (1.0 - da),
                dst[2] + src[2] * (1.0 - da),
                da + sa * (1.0 - da),
            ],
            Self::SrcIn => [src[0] * da, src[1] * da, src[2] * da, sa * da],
            Self::DestIn => [dst[0] * sa, dst[1] * sa, dst[2] * sa, da * sa],
            Self::SrcOut => [
                src[0] * (1.0 - da),
                src[1] * (1.0 - da),
                src[2] * (1.0 - da),
                sa * (1.0 - da),
            ],
            Self::DestOut => [
                dst[0] * (1.0 - sa),
                dst[1] * (1.0 - sa),
                dst[2] * (1.0 - sa),
                da * (1.0 - sa),
            ],
            Self::SrcAtop => [
                src[0] * da + dst[0] * (1.0 - sa),
                src[1] * da + dst[1] * (1.0 - sa),
                src[2] * da + dst[2] * (1.0 - sa),
                da,
            ],
            Self::DestAtop => [
                dst[0] * sa + src[0] * (1.0 - da),
                dst[1] * sa + src[1] * (1.0 - da),
                dst[2] * sa + src[2] * (1.0 - da),
                sa,
            ],
            Self::Xor => [
                src[0] * (1.0 - da) + dst[0] * (1.0 - sa),
                src[1] * (1.0 - da) + dst[1] * (1.0 - sa),
                src[2] * (1.0 - da) + dst[2] * (1.0 - sa),
                sa + da - 2.0 * sa * da,
            ],
            Self::Plus => [
                (src[0] + dst[0]).min(1.0),
                (src[1] + dst[1]).min(1.0),
                (src[2] + dst[2]).min(1.0),
                (sa + da).min(1.0),
            ],
            _ => {
                // CSS Compositing & Blending Level 1 formula:
                // C_out_premul = (1 - da) * Cs_premul + (1 - sa) * Cb_premul + sa * da * B(Cb, Cs)
                let cs = if sa > 1e-6 {
                    [
                        (src[0] / sa).clamp(0.0, 1.0),
                        (src[1] / sa).clamp(0.0, 1.0),
                        (src[2] / sa).clamp(0.0, 1.0),
                    ]
                } else {
                    [0.0; 3]
                };
                let cb = if da > 1e-6 {
                    [
                        (dst[0] / da).clamp(0.0, 1.0),
                        (dst[1] / da).clamp(0.0, 1.0),
                        (dst[2] / da).clamp(0.0, 1.0),
                    ]
                } else {
                    [0.0; 3]
                };

                let blended = match self {
                    Self::Screen => [
                        blend_screen(cb[0], cs[0]),
                        blend_screen(cb[1], cs[1]),
                        blend_screen(cb[2], cs[2]),
                    ],
                    Self::Overlay => [
                        blend_hard_light(cs[0], cb[0]),
                        blend_hard_light(cs[1], cb[1]),
                        blend_hard_light(cs[2], cb[2]),
                    ],
                    Self::Darken => [cb[0].min(cs[0]), cb[1].min(cs[1]), cb[2].min(cs[2])],
                    Self::Lighten => [cb[0].max(cs[0]), cb[1].max(cs[1]), cb[2].max(cs[2])],
                    Self::ColorDodge => [
                        blend_color_dodge(cb[0], cs[0]),
                        blend_color_dodge(cb[1], cs[1]),
                        blend_color_dodge(cb[2], cs[2]),
                    ],
                    Self::ColorBurn => [
                        blend_color_burn(cb[0], cs[0]),
                        blend_color_burn(cb[1], cs[1]),
                        blend_color_burn(cb[2], cs[2]),
                    ],
                    Self::HardLight => [
                        blend_hard_light(cb[0], cs[0]),
                        blend_hard_light(cb[1], cs[1]),
                        blend_hard_light(cb[2], cs[2]),
                    ],
                    Self::SoftLight => [
                        blend_soft_light(cb[0], cs[0]),
                        blend_soft_light(cb[1], cs[1]),
                        blend_soft_light(cb[2], cs[2]),
                    ],
                    Self::Difference => [
                        (cb[0] - cs[0]).abs(),
                        (cb[1] - cs[1]).abs(),
                        (cb[2] - cs[2]).abs(),
                    ],
                    Self::Exclusion => [
                        cb[0] + cs[0] - 2.0 * cb[0] * cs[0],
                        cb[1] + cs[1] - 2.0 * cb[1] * cs[1],
                        cb[2] + cs[2] - 2.0 * cb[2] * cs[2],
                    ],
                    Self::Multiply => [cb[0] * cs[0], cb[1] * cs[1], cb[2] * cs[2]],
                    Self::HslHue => hsl_set_lum(hsl_set_sat(cs, hsl_sat(cb)), hsl_lum(cb)),
                    Self::HslSaturation => hsl_set_lum(hsl_set_sat(cb, hsl_sat(cs)), hsl_lum(cb)),
                    Self::HslColor => hsl_set_lum(cs, hsl_lum(cb)),
                    Self::HslLuminosity => hsl_set_lum(cb, hsl_lum(cs)),
                    _ => cs,
                };

                let out_a = sa + da - sa * da;
                let sda = sa * da;
                [
                    (1.0 - da) * src[0] + (1.0 - sa) * dst[0] + sda * blended[0],
                    (1.0 - da) * src[1] + (1.0 - sa) * dst[1] + sda * blended[1],
                    (1.0 - da) * src[2] + (1.0 - sa) * dst[2] + sda * blended[2],
                    out_a,
                ]
            }
        }
    }
}

#[inline]
fn blend_screen(cb: f32, cs: f32) -> f32 {
    cb + cs - cb * cs
}

#[inline]
fn blend_hard_light(cb: f32, cs: f32) -> f32 {
    if cs <= 0.5 {
        cb * (2.0 * cs)
    } else {
        blend_screen(cb, 2.0 * cs - 1.0)
    }
}

#[inline]
fn blend_color_dodge(cb: f32, cs: f32) -> f32 {
    if cb <= 0.0 {
        0.0
    } else if cs >= 1.0 {
        1.0
    } else {
        (cb / (1.0 - cs)).min(1.0)
    }
}

#[inline]
fn blend_color_burn(cb: f32, cs: f32) -> f32 {
    if cb >= 1.0 {
        1.0
    } else if cs <= 0.0 {
        0.0
    } else {
        1.0 - ((1.0 - cb) / cs).min(1.0)
    }
}

#[inline]
fn blend_soft_light(cb: f32, cs: f32) -> f32 {
    if cs <= 0.5 {
        cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
    } else {
        let d = if cb <= 0.25 {
            ((16.0 * cb - 12.0) * cb + 4.0) * cb
        } else {
            cb.sqrt()
        };
        cb + (2.0 * cs - 1.0) * (d - cb)
    }
}

#[inline]
fn hsl_lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

#[inline]
fn hsl_sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn hsl_clip_color(mut c: [f32; 3]) -> [f32; 3] {
    let l = hsl_lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    if n < 0.0 {
        let denom = (l - n).max(1e-6);
        for ch in &mut c {
            *ch = l + ((*ch - l) * l) / denom;
        }
    }
    if x > 1.0 {
        let denom = (x - l).max(1e-6);
        for ch in &mut c {
            *ch = l + ((*ch - l) * (1.0 - l)) / denom;
        }
    }
    c
}

fn hsl_set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - hsl_lum(c);
    hsl_clip_color([c[0] + d, c[1] + d, c[2] + d])
}

fn hsl_set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let mut idx = [0usize, 1, 2];
    if c[idx[0]] > c[idx[1]] {
        idx.swap(0, 1);
    }
    if c[idx[1]] > c[idx[2]] {
        idx.swap(1, 2);
    }
    if c[idx[0]] > c[idx[1]] {
        idx.swap(0, 1);
    }
    let mut out = [0.0_f32; 3];
    let min_v = c[idx[0]];
    let mid_v = c[idx[1]];
    let max_v = c[idx[2]];
    if max_v > min_v {
        out[idx[1]] = ((mid_v - min_v) * s) / (max_v - min_v);
        out[idx[2]] = s;
    }
    out
}

/// 2D affine transformation matrix `[xx, yx, xy, yy, dx, dy]` per OpenType `Affine2x3`.
///
/// Maps point `(x, y)` to:
/// `x' = xx * x + xy * y + dx`
/// `y' = yx * x + yy * y + dy`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine2x3 {
    /// X scale / cosine term.
    pub xx: f32,
    /// Y shear / sine term.
    pub yx: f32,
    /// X shear / -sine term.
    pub xy: f32,
    /// Y scale / cosine term.
    pub yy: f32,
    /// X translation.
    pub dx: f32,
    /// Y translation.
    pub dy: f32,
}

impl Default for Affine2x3 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine2x3 {
    /// Identity 2x3 transform.
    pub const IDENTITY: Self = Self {
        xx: 1.0,
        yx: 0.0,
        xy: 0.0,
        yy: 1.0,
        dx: 0.0,
        dy: 0.0,
    };

    /// Creates a translation matrix.
    pub const fn translate(dx: f32, dy: f32) -> Self {
        Self {
            xx: 1.0,
            yx: 0.0,
            xy: 0.0,
            yy: 1.0,
            dx,
            dy,
        }
    }

    /// Creates a scaling matrix.
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self {
            xx: sx,
            yx: 0.0,
            xy: 0.0,
            yy: sy,
            dx: 0.0,
            dy: 0.0,
        }
    }

    /// Creates a rotation matrix for `angle_turns` where `1.0` equals 180 degrees (`pi` radians),
    /// matching OpenType `COLRv1` `F2DOT14` angle convention (`angle * 180°`).
    pub fn rotate_colr(angle_half_turns: f32) -> Self {
        let rad = angle_half_turns * std::f32::consts::PI;
        let (s, c) = rad.sin_cos();
        Self {
            xx: c,
            yx: s,
            xy: -s,
            yy: c,
            dx: 0.0,
            dy: 0.0,
        }
    }

    /// Creates a skew matrix using OpenType `COLRv1` `xSkewAngle`, `ySkewAngle` (in half-turns).
    pub fn skew_colr(x_skew_half_turns: f32, y_skew_half_turns: f32) -> Self {
        let tx = (-x_skew_half_turns * std::f32::consts::PI).tan();
        let ty = (y_skew_half_turns * std::f32::consts::PI).tan();
        Self {
            xx: 1.0,
            yx: ty,
            xy: tx,
            yy: 1.0,
            dx: 0.0,
            dy: 0.0,
        }
    }

    /// Composes `self * rhs` (applies `rhs` first, then `self`).
    pub fn concat(self, rhs: Self) -> Self {
        Self {
            xx: self.xx * rhs.xx + self.xy * rhs.yx,
            yx: self.yx * rhs.xx + self.yy * rhs.yx,
            xy: self.xx * rhs.xy + self.xy * rhs.yy,
            yy: self.yx * rhs.xy + self.yy * rhs.yy,
            dx: self.xx * rhs.dx + self.xy * rhs.dy + self.dx,
            dy: self.yx * rhs.dx + self.yy * rhs.dy + self.dy,
        }
    }

    /// Transforms a 2D point `(x, y)`.
    #[inline]
    pub fn transform_point(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.xx * x + self.xy * y + self.dx,
            self.yx * x + self.yy * y + self.dy,
        )
    }

    /// Computes the inverse affine matrix, returning `None` if singular.
    pub fn invert(self) -> Option<Self> {
        let det = self.xx * self.yy - self.xy * self.yx;
        if det.abs() <= 1e-12 {
            return None;
        }
        let inv_det = 1.0 / det;
        let xx = self.yy * inv_det;
        let yx = -self.yx * inv_det;
        let xy = -self.xy * inv_det;
        let yy = self.xx * inv_det;
        let dx = -(xx * self.dx + xy * self.dy);
        let dy = -(yx * self.dx + yy * self.dy);
        Some(Self {
            xx,
            yx,
            xy,
            yy,
            dx,
            dy,
        })
    }
}

/// COLR v0 `BaseGlyphRecord`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColrV0BaseGlyphRecord {
    /// Base glyph ID.
    pub glyph_id: u16,
    /// First index into `v0_layers`.
    pub first_layer_index: u16,
    /// Number of layers.
    pub num_layers: u16,
}

/// COLR v0 `LayerRecord`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColrV0LayerRecord {
    /// Layer glyph ID.
    pub glyph_id: u16,
    /// CPAL palette entry index (or `0xFFFF` for foreground).
    pub palette_index: u16,
}

/// Axis-aligned clipping rectangle from `COLR` v1 `ClipList` (in font design units).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipBox {
    /// Minimum X coordinate.
    pub x_min: f32,
    /// Minimum Y coordinate.
    pub y_min: f32,
    /// Maximum X coordinate.
    pub x_max: f32,
    /// Maximum Y coordinate.
    pub y_max: f32,
}

/// OpenType `COLR` v1 Paint table AST (formats 1 through 32).
///
/// Child paint references are stored as absolute byte offsets into the `COLR` table so
/// that shared DAG subgraphs and cyclic graphs are represented faithfully and checked
/// safely at evaluation time.
#[derive(Debug, Clone, PartialEq)]
pub enum ColrPaint {
    /// Format 1: Paints a sequence of layers from `LayerList`.
    ColrLayers {
        /// Number of layers to draw.
        num_layers: u8,
        /// Starting index into `LayerList`.
        first_layer_index: u32,
    },
    /// Format 2/3: Solid color fill from `CPAL`.
    Solid {
        /// CPAL palette entry index (`0xFFFF` = foreground).
        palette_index: u16,
        /// Alpha scale (`0.0..=1.0`).
        alpha: f32,
    },
    /// Format 4/5: 3-point OpenType linear gradient.
    LinearGradient {
        /// Gradient color stops & extend mode.
        color_line: ColorLine,
        /// Start point X.
        x0: f32,
        /// Start point Y.
        y0: f32,
        /// End point X.
        x1: f32,
        /// End point Y.
        y1: f32,
        /// Rotation reference point X.
        x2: f32,
        /// Rotation reference point Y.
        y2: f32,
    },
    /// Format 6/7: Two-circle radial gradient.
    RadialGradient {
        /// Gradient color stops & extend mode.
        color_line: ColorLine,
        /// Start circle center X.
        x0: f32,
        /// Start circle center Y.
        y0: f32,
        /// Start circle radius.
        r0: f32,
        /// End circle center X.
        x1: f32,
        /// End circle center Y.
        y1: f32,
        /// End circle radius.
        r1: f32,
    },
    /// Format 8/9: Conic/sweep gradient around `(center_x, center_y)`.
    SweepGradient {
        /// Gradient color stops & extend mode.
        color_line: ColorLine,
        /// Sweep center X.
        center_x: f32,
        /// Sweep center Y.
        center_y: f32,
        /// Start angle in half-turns (`1.0` = 180°).
        start_angle: f32,
        /// End angle in half-turns (`1.0` = 180°).
        end_angle: f32,
    },
    /// Format 10: Clips child paint to the outline of `glyph_id`.
    Glyph {
        /// Absolute offset of child Paint table inside `COLR`.
        paint_offset: usize,
        /// Glyph ID whose outline acts as the clip mask.
        glyph_id: u16,
    },
    /// Format 11: References another COLRv1 base glyph's paint subgraph.
    ColrGlyph {
        /// Referenced COLRv1 base glyph ID.
        glyph_id: u16,
    },
    /// Format 12/13: Applies a general `Affine2x3` transform to child paint.
    Transform {
        /// Absolute offset of child Paint table.
        paint_offset: usize,
        /// 2x3 affine matrix.
        transform: Affine2x3,
    },
    /// Format 14/15: Translates child paint by `(dx, dy)`.
    Translate {
        /// Absolute offset of child Paint table.
        paint_offset: usize,
        /// X offset.
        dx: f32,
        /// Y offset.
        dy: f32,
    },
    /// Format 16..23: Scales child paint (optionally around `(center_x, center_y)`).
    Scale {
        /// Absolute offset of child Paint table.
        paint_offset: usize,
        /// X scale factor.
        scale_x: f32,
        /// Y scale factor.
        scale_y: f32,
        /// Optional pivot center `(cx, cy)`.
        center: Option<(f32, f32)>,
    },
    /// Format 24..27: Rotates child paint by `angle` half-turns (optionally around center).
    Rotate {
        /// Absolute offset of child Paint table.
        paint_offset: usize,
        /// Rotation angle in half-turns (`1.0` = 180°).
        angle: f32,
        /// Optional pivot center `(cx, cy)`.
        center: Option<(f32, f32)>,
    },
    /// Format 28..31: Skews child paint by `(x_skew, y_skew)` half-turns (optionally around center).
    Skew {
        /// Absolute offset of child Paint table.
        paint_offset: usize,
        /// X skew angle in half-turns.
        x_skew: f32,
        /// Y skew angle in half-turns.
        y_skew: f32,
        /// Optional pivot center `(cx, cy)`.
        center: Option<(f32, f32)>,
    },
    /// Format 32: Composites `source_paint_offset` over `backdrop_paint_offset` using `composite_mode`.
    Composite {
        /// Absolute offset of source Paint table.
        source_paint_offset: usize,
        /// Porter-Duff or CSS blend mode.
        composite_mode: CompositeMode,
        /// Absolute offset of backdrop Paint table.
        backdrop_paint_offset: usize,
    },
}

/// Parsed OpenType `COLR` table supporting both version 0 and version 1.
#[derive(Debug, Clone)]
pub struct ColrV1Table {
    /// Raw backing bytes (retained for on-demand paint offset parsing with cycle checks).
    raw_bytes: Vec<u8>,
    /// Table version (`0` or `1`).
    pub version: u16,
    /// COLR v0 base glyph records sorted by `glyph_id`.
    pub v0_base_glyphs: Vec<ColrV0BaseGlyphRecord>,
    /// COLR v0 layer records.
    pub v0_layers: Vec<ColrV0LayerRecord>,
    /// COLR v1 base glyph ID -> absolute byte offset of root `Paint` table.
    pub v1_base_glyph_paints: BTreeMap<u16, usize>,
    /// COLR v1 `LayerList`: array of absolute byte offsets of layer `Paint` tables.
    pub v1_layer_paint_offsets: Vec<usize>,
    /// COLR v1 `ClipList`: glyph ID -> `ClipBox`.
    pub clip_boxes: BTreeMap<u16, ClipBox>,
}

impl ColrV1Table {
    /// Parses a binary OpenType `COLR` v0 or v1 table.
    pub fn parse(data: &[u8]) -> Result<Self, ColrError> {
        let mut r = BinReader::new(data);
        let version = r.read_u16()?;
        if version > 1 {
            return Err(ColrError::UnsupportedVersion {
                table: "COLR",
                version,
            });
        }

        let num_v0_base = r.read_u16()? as usize;
        let v0_base_offset = r.read_u32()? as usize;
        let v0_layers_offset = r.read_u32()? as usize;
        let num_v0_layers = r.read_u16()? as usize;

        let mut v0_base_glyphs = Vec::with_capacity(num_v0_base);
        if num_v0_base > 0 && v0_base_offset != 0 {
            let mut br = BinReader::at(data, v0_base_offset)?;
            for _ in 0..num_v0_base {
                let glyph_id = br.read_u16()?;
                let first_layer_index = br.read_u16()?;
                let num_layers = br.read_u16()?;
                v0_base_glyphs.push(ColrV0BaseGlyphRecord {
                    glyph_id,
                    first_layer_index,
                    num_layers,
                });
            }
            v0_base_glyphs.sort_unstable_by_key(|rec| rec.glyph_id);
        }

        let mut v0_layers = Vec::with_capacity(num_v0_layers);
        if num_v0_layers > 0 && v0_layers_offset != 0 {
            let mut lr = BinReader::at(data, v0_layers_offset)?;
            for _ in 0..num_v0_layers {
                let glyph_id = lr.read_u16()?;
                let palette_index = lr.read_u16()?;
                v0_layers.push(ColrV0LayerRecord {
                    glyph_id,
                    palette_index,
                });
            }
        }

        let mut v1_base_glyph_paints = BTreeMap::new();
        let mut v1_layer_paint_offsets = Vec::new();
        let mut clip_boxes = BTreeMap::new();

        if version == 1 {
            let base_glyph_list_offset = r.read_u32()? as usize;
            let layer_list_offset = r.read_u32()? as usize;
            let clip_list_offset = r.read_u32()? as usize;
            let _var_index_map_offset = r.read_u32()?;
            let _item_var_store_offset = r.read_u32()?;

            if base_glyph_list_offset != 0 {
                let mut blr = BinReader::at(data, base_glyph_list_offset)?;
                let num_records = blr.read_u32()? as usize;
                for _ in 0..num_records {
                    let glyph_id = blr.read_u16()?;
                    let paint_rel = blr.read_u32()? as usize;
                    let paint_abs = base_glyph_list_offset.checked_add(paint_rel).ok_or(
                        ColrError::InvalidOffset {
                            context: "BaseGlyphList",
                            offset: paint_rel,
                        },
                    )?;
                    if paint_abs >= data.len() {
                        return Err(ColrError::InvalidOffset {
                            context: "BaseGlyphList paint",
                            offset: paint_abs,
                        });
                    }
                    v1_base_glyph_paints.insert(glyph_id, paint_abs);
                }
            }

            if layer_list_offset != 0 {
                let mut llr = BinReader::at(data, layer_list_offset)?;
                let layer_count = llr.read_u32()? as usize;
                v1_layer_paint_offsets.reserve(layer_count);
                for _ in 0..layer_count {
                    let rel = llr.read_u32()? as usize;
                    let abs = layer_list_offset.checked_add(rel).ok_or(
                        ColrError::InvalidOffset {
                            context: "LayerList",
                            offset: rel,
                        },
                    )?;
                    if abs >= data.len() {
                        return Err(ColrError::InvalidOffset {
                            context: "LayerList paint",
                            offset: abs,
                        });
                    }
                    v1_layer_paint_offsets.push(abs);
                }
            }

            if clip_list_offset != 0 {
                let mut clr = BinReader::at(data, clip_list_offset)?;
                let format = clr.read_u8()?;
                if format == 1 {
                    let num_clips = clr.read_u32()? as usize;
                    for _ in 0..num_clips {
                        let start_gid = clr.read_u16()?;
                        let end_gid = clr.read_u16()?;
                        let clip_box_rel = clr.read_u24()? as usize;
                        let clip_box_abs = clip_list_offset.checked_add(clip_box_rel).ok_or(
                            ColrError::InvalidOffset {
                                context: "ClipList",
                                offset: clip_box_rel,
                            },
                        )?;
                        let mut cbr = BinReader::at(data, clip_box_abs)?;
                        let cb_fmt = cbr.read_u8()?;
                        if cb_fmt == 1 || cb_fmt == 2 {
                            let x_min = cbr.read_i16()? as f32;
                            let y_min = cbr.read_i16()? as f32;
                            let x_max = cbr.read_i16()? as f32;
                            let y_max = cbr.read_i16()? as f32;
                            let cb = ClipBox {
                                x_min,
                                y_min,
                                x_max,
                                y_max,
                            };
                            for gid in start_gid..=end_gid {
                                clip_boxes.insert(gid, cb);
                            }
                        }
                    }
                }
            }
        }

        Ok(Self {
            raw_bytes: data.to_vec(),
            version,
            v0_base_glyphs,
            v0_layers,
            v1_base_glyph_paints,
            v1_layer_paint_offsets,
            clip_boxes,
        })
    }

    /// Returns true if `glyph_id` has either a COLR v1 paint graph or a COLR v0 layer list.
    pub fn has_glyph(&self, glyph_id: u16) -> bool {
        self.v1_base_glyph_paints.contains_key(&glyph_id)
            || self
                .v0_base_glyphs
                .binary_search_by_key(&glyph_id, |r| r.glyph_id)
                .is_ok()
    }

    /// Looks up the COLR v0 layers for `glyph_id`, if present.
    pub fn v0_layers_for(&self, glyph_id: u16) -> Option<&[ColrV0LayerRecord]> {
        let idx = self
            .v0_base_glyphs
            .binary_search_by_key(&glyph_id, |r| r.glyph_id)
            .ok()?;
        let rec = self.v0_base_glyphs[idx];
        let start = rec.first_layer_index as usize;
        let end = start.checked_add(rec.num_layers as usize)?;
        self.v0_layers.get(start..end)
    }

    /// Parses the `ColrPaint` record located at absolute byte `offset` in this `COLR` table.
    pub fn parse_paint_at(&self, offset: usize) -> Result<ColrPaint, ColrError> {
        let mut r = BinReader::at(&self.raw_bytes, offset)?;
        let format = r.read_u8()?;
        match format {
            1 => {
                let num_layers = r.read_u8()?;
                let first_layer_index = r.read_u32()?;
                Ok(ColrPaint::ColrLayers {
                    num_layers,
                    first_layer_index,
                })
            }
            2 | 3 => {
                let palette_index = r.read_u16()?;
                let alpha = r.read_f2dot14()?;
                if format == 3 {
                    let _var_index_base = r.read_u32()?;
                }
                Ok(ColrPaint::Solid {
                    palette_index,
                    alpha,
                })
            }
            4 | 5 => {
                let cl_rel = r.read_u24()? as usize;
                let color_line = self.parse_color_line(offset, cl_rel, format == 5)?;
                let x0 = r.read_i16()? as f32;
                let y0 = r.read_i16()? as f32;
                let x1 = r.read_i16()? as f32;
                let y1 = r.read_i16()? as f32;
                let x2 = r.read_i16()? as f32;
                let y2 = r.read_i16()? as f32;
                if format == 5 {
                    let _var_index_base = r.read_u32()?;
                }
                Ok(ColrPaint::LinearGradient {
                    color_line,
                    x0,
                    y0,
                    x1,
                    y1,
                    x2,
                    y2,
                })
            }
            6 | 7 => {
                let cl_rel = r.read_u24()? as usize;
                let color_line = self.parse_color_line(offset, cl_rel, format == 7)?;
                let x0 = r.read_i16()? as f32;
                let y0 = r.read_i16()? as f32;
                let r0 = r.read_u16()? as f32;
                let x1 = r.read_i16()? as f32;
                let y1 = r.read_i16()? as f32;
                let r1 = r.read_u16()? as f32;
                if format == 7 {
                    let _var_index_base = r.read_u32()?;
                }
                Ok(ColrPaint::RadialGradient {
                    color_line,
                    x0,
                    y0,
                    r0,
                    x1,
                    y1,
                    r1,
                })
            }
            8 | 9 => {
                let cl_rel = r.read_u24()? as usize;
                let color_line = self.parse_color_line(offset, cl_rel, format == 9)?;
                let center_x = r.read_i16()? as f32;
                let center_y = r.read_i16()? as f32;
                let start_angle = r.read_f2dot14()?;
                let end_angle = r.read_f2dot14()?;
                if format == 9 {
                    let _var_index_base = r.read_u32()?;
                }
                Ok(ColrPaint::SweepGradient {
                    color_line,
                    center_x,
                    center_y,
                    start_angle,
                    end_angle,
                })
            }
            10 => {
                let rel = r.read_u24()? as usize;
                let glyph_id = r.read_u16()?;
                let paint_offset = self.resolve_child_offset(offset, rel, "PaintGlyph")?;
                Ok(ColrPaint::Glyph {
                    paint_offset,
                    glyph_id,
                })
            }
            11 => {
                let glyph_id = r.read_u16()?;
                Ok(ColrPaint::ColrGlyph { glyph_id })
            }
            12 | 13 => {
                let paint_rel = r.read_u24()? as usize;
                let transform_rel = r.read_u24()? as usize;
                let paint_offset = self.resolve_child_offset(offset, paint_rel, "PaintTransform")?;
                let tf_abs =
                    self.resolve_child_offset(offset, transform_rel, "Affine2x3")?;
                let mut tfr = BinReader::at(&self.raw_bytes, tf_abs)?;
                let transform = Affine2x3 {
                    xx: tfr.read_fixed()?,
                    yx: tfr.read_fixed()?,
                    xy: tfr.read_fixed()?,
                    yy: tfr.read_fixed()?,
                    dx: tfr.read_fixed()?,
                    dy: tfr.read_fixed()?,
                };
                Ok(ColrPaint::Transform {
                    paint_offset,
                    transform,
                })
            }
            14 | 15 => {
                let paint_rel = r.read_u24()? as usize;
                let dx = r.read_i16()? as f32;
                let dy = r.read_i16()? as f32;
                if format == 15 {
                    let _var_index_base = r.read_u32()?;
                }
                let paint_offset = self.resolve_child_offset(offset, paint_rel, "PaintTranslate")?;
                Ok(ColrPaint::Translate {
                    paint_offset,
                    dx,
                    dy,
                })
            }
            16 | 17 => {
                let paint_rel = r.read_u24()? as usize;
                let scale_x = r.read_f2dot14()?;
                let scale_y = r.read_f2dot14()?;
                if format == 17 {
                    let _var_index_base = r.read_u32()?;
                }
                let paint_offset = self.resolve_child_offset(offset, paint_rel, "PaintScale")?;
                Ok(ColrPaint::Scale {
                    paint_offset,
                    scale_x,
                    scale_y,
                    center: None,
                })
            }
            18 | 19 => {
                let paint_rel = r.read_u24()? as usize;
                let scale_x = r.read_f2dot14()?;
                let scale_y = r.read_f2dot14()?;
                let cx = r.read_i16()? as f32;
                let cy = r.read_i16()? as f32;
                if format == 19 {
                    let _var_index_base = r.read_u32()?;
                }
                let paint_offset =
                    self.resolve_child_offset(offset, paint_rel, "PaintScaleAroundCenter")?;
                Ok(ColrPaint::Scale {
                    paint_offset,
                    scale_x,
                    scale_y,
                    center: Some((cx, cy)),
                })
            }
            20 | 21 => {
                let paint_rel = r.read_u24()? as usize;
                let scale = r.read_f2dot14()?;
                if format == 21 {
                    let _var_index_base = r.read_u32()?;
                }
                let paint_offset =
                    self.resolve_child_offset(offset, paint_rel, "PaintScaleUniform")?;
                Ok(ColrPaint::Scale {
                    paint_offset,
                    scale_x: scale,
                    scale_y: scale,
                    center: None,
                })
            }
            22 | 23 => {
                let paint_rel = r.read_u24()? as usize;
                let scale = r.read_f2dot14()?;
                let cx = r.read_i16()? as f32;
                let cy = r.read_i16()? as f32;
                if format == 23 {
                    let _var_index_base = r.read_u32()?;
                }
                let paint_offset = self.resolve_child_offset(
                    offset,
                    paint_rel,
                    "PaintScaleUniformAroundCenter",
                )?;
                Ok(ColrPaint::Scale {
                    paint_offset,
                    scale_x: scale,
                    scale_y: scale,
                    center: Some((cx, cy)),
                })
            }
            24 | 25 => {
                let paint_rel = r.read_u24()? as usize;
                let angle = r.read_f2dot14()?;
                if format == 25 {
                    let _var_index_base = r.read_u32()?;
                }
                let paint_offset = self.resolve_child_offset(offset, paint_rel, "PaintRotate")?;
                Ok(ColrPaint::Rotate {
                    paint_offset,
                    angle,
                    center: None,
                })
            }
            26 | 27 => {
                let paint_rel = r.read_u24()? as usize;
                let angle = r.read_f2dot14()?;
                let cx = r.read_i16()? as f32;
                let cy = r.read_i16()? as f32;
                if format == 27 {
                    let _var_index_base = r.read_u32()?;
                }
                let paint_offset =
                    self.resolve_child_offset(offset, paint_rel, "PaintRotateAroundCenter")?;
                Ok(ColrPaint::Rotate {
                    paint_offset,
                    angle,
                    center: Some((cx, cy)),
                })
            }
            28 | 29 => {
                let paint_rel = r.read_u24()? as usize;
                let x_skew = r.read_f2dot14()?;
                let y_skew = r.read_f2dot14()?;
                if format == 29 {
                    let _var_index_base = r.read_u32()?;
                }
                let paint_offset = self.resolve_child_offset(offset, paint_rel, "PaintSkew")?;
                Ok(ColrPaint::Skew {
                    paint_offset,
                    x_skew,
                    y_skew,
                    center: None,
                })
            }
            30 | 31 => {
                let paint_rel = r.read_u24()? as usize;
                let x_skew = r.read_f2dot14()?;
                let y_skew = r.read_f2dot14()?;
                let cx = r.read_i16()? as f32;
                let cy = r.read_i16()? as f32;
                if format == 31 {
                    let _var_index_base = r.read_u32()?;
                }
                let paint_offset =
                    self.resolve_child_offset(offset, paint_rel, "PaintSkewAroundCenter")?;
                Ok(ColrPaint::Skew {
                    paint_offset,
                    x_skew,
                    y_skew,
                    center: Some((cx, cy)),
                })
            }
            32 => {
                let src_rel = r.read_u24()? as usize;
                let mode_byte = r.read_u8()?;
                let dst_rel = r.read_u24()? as usize;
                let composite_mode = CompositeMode::from_u8(mode_byte)?;
                let source_paint_offset =
                    self.resolve_child_offset(offset, src_rel, "PaintComposite source")?;
                let backdrop_paint_offset =
                    self.resolve_child_offset(offset, dst_rel, "PaintComposite backdrop")?;
                Ok(ColrPaint::Composite {
                    source_paint_offset,
                    composite_mode,
                    backdrop_paint_offset,
                })
            }
            other => Err(ColrError::UnsupportedPaintFormat(other)),
        }
    }

    fn resolve_child_offset(
        &self,
        parent_offset: usize,
        rel: usize,
        context: &'static str,
    ) -> Result<usize, ColrError> {
        let abs = parent_offset
            .checked_add(rel)
            .ok_or(ColrError::InvalidOffset {
                context,
                offset: rel,
            })?;
        if abs >= self.raw_bytes.len() {
            return Err(ColrError::InvalidOffset {
                context,
                offset: abs,
            });
        }
        Ok(abs)
    }

    fn parse_color_line(
        &self,
        parent_offset: usize,
        rel_offset: usize,
        is_var: bool,
    ) -> Result<ColorLine, ColrError> {
        let abs = self.resolve_child_offset(parent_offset, rel_offset, "ColorLine")?;
        let mut r = BinReader::at(&self.raw_bytes, abs)?;
        let extend = ExtendMode::from_u8(r.read_u8()?)?;
        let num_stops = r.read_u16()? as usize;
        let mut stops = Vec::with_capacity(num_stops);
        for _ in 0..num_stops {
            let stop_offset = r.read_f2dot14()?;
            let palette_index = r.read_u16()?;
            let alpha = r.read_f2dot14()?;
            if is_var {
                let _var_index_base = r.read_u32()?;
            }
            stops.push(ColorStop {
                stop_offset,
                palette_index,
                alpha,
            });
        }
        Ok(ColorLine { extend, stops })
    }
}

// ============================================================================
// SECTION 3B: `COLRv1` CYCLE-SAFE DAG EVALUATOR, SOFTWARE RASTERIZER & BUILDERS
// ============================================================================

/// Closed polygon contour in font design coordinates (2D points).
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphContour {
    /// Ordered polygon vertices forming a closed ring.
    pub points: Vec<(f32, f32)>,
}

/// Flattened vector outline for a glyph (one or more closed contours).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GlyphOutline {
    /// Closed contours evaluated with the non-zero winding rule.
    pub contours: Vec<GlyphContour>,
}

impl GlyphOutline {
    /// Creates an axis-aligned rectangular outline `[x0, x1] x [y0, y1]`.
    pub fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self {
            contours: vec![GlyphContour {
                points: vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)],
            }],
        }
    }

    /// Creates a regular polygon approximating a circle centered at `(cx, cy)` with radius `r`.
    pub fn circle(cx: f32, cy: f32, r: f32, segments: usize) -> Self {
        let segs = segments.max(8);
        let mut pts = Vec::with_capacity(segs);
        for i in 0..segs {
            let theta = (i as f32 / segs as f32) * std::f32::consts::TAU;
            pts.push((cx + r * theta.cos(), cy + r * theta.sin()));
        }
        Self {
            contours: vec![GlyphContour { points: pts }],
        }
    }

    /// Creates a triangle outline.
    pub fn triangle(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> Self {
        Self {
            contours: vec![GlyphContour {
                points: vec![p0, p1, p2],
            }],
        }
    }

    /// Transforms all contours by `transform`.
    pub fn transformed(&self, transform: Affine2x3) -> Self {
        Self {
            contours: self
                .contours
                .iter()
                .map(|c| GlyphContour {
                    points: c
                        .points
                        .iter()
                        .map(|&(x, y)| transform.transform_point(x, y))
                        .collect(),
                })
                .collect(),
        }
    }
}

/// Source of vector glyph outlines for `COLR` v0/v1 `PaintGlyph` masking.
pub trait GlyphOutlineProvider {
    /// Returns the vector outline for `glyph_id` in font design units, if available.
    fn glyph_outline(&self, glyph_id: u16) -> Option<GlyphOutline>;
}

/// Map-backed `GlyphOutlineProvider` for programmatic shapes and unit/integration testing.
#[derive(Debug, Clone, Default)]
pub struct SimpleGlyphOutlines {
    outlines: HashMap<u16, GlyphOutline>,
}

impl SimpleGlyphOutlines {
    /// Creates an empty outline map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an outline for `glyph_id`.
    pub fn insert(&mut self, glyph_id: u16, outline: GlyphOutline) {
        self.outlines.insert(glyph_id, outline);
    }
}

impl GlyphOutlineProvider for SimpleGlyphOutlines {
    fn glyph_outline(&self, glyph_id: u16) -> Option<GlyphOutline> {
        self.outlines.get(&glyph_id).cloned()
    }
}

/// `ttf_parser::Face`-backed `GlyphOutlineProvider` that flattens TrueType quadratic and
/// CFF cubic Bezier curves into polygon contours.
pub struct TtfGlyphOutlines<'a> {
    face: &'a ttf_parser::Face<'a>,
    flatness_steps: usize,
}

impl<'a> TtfGlyphOutlines<'a> {
    /// Wraps a parsed `ttf_parser::Face` with configurable curve tessellation steps.
    pub fn new(face: &'a ttf_parser::Face<'a>, flatness_steps: usize) -> Self {
        Self {
            face,
            flatness_steps: flatness_steps.clamp(2, 32),
        }
    }
}

struct OutlineCollector {
    contours: Vec<GlyphContour>,
    current: Vec<(f32, f32)>,
    last: (f32, f32),
    steps: usize,
}

impl ttf_parser::OutlineBuilder for OutlineCollector {
    fn move_to(&mut self, x: f32, y: f32) {
        if self.current.len() >= 3 {
            self.contours.push(GlyphContour {
                points: std::mem::take(&mut self.current),
            });
        } else {
            self.current.clear();
        }
        self.current.push((x, y));
        self.last = (x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.current.push((x, y));
        self.last = (x, y);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (x0, y0) = self.last;
        for i in 1..=self.steps {
            let t = i as f32 / self.steps as f32;
            let mt = 1.0 - t;
            let px = mt * mt * x0 + 2.0 * mt * t * x1 + t * t * x;
            let py = mt * mt * y0 + 2.0 * mt * t * y1 + t * t * y;
            self.current.push((px, py));
        }
        self.last = (x, y);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (x0, y0) = self.last;
        for i in 1..=self.steps {
            let t = i as f32 / self.steps as f32;
            let mt = 1.0 - t;
            let px = mt * mt * mt * x0
                + 3.0 * mt * mt * t * x1
                + 3.0 * mt * t * t * x2
                + t * t * t * x;
            let py = mt * mt * mt * y0
                + 3.0 * mt * mt * t * y1
                + 3.0 * mt * t * t * y2
                + t * t * t * y;
            self.current.push((px, py));
        }
        self.last = (x, y);
    }

    fn close(&mut self) {
        if self.current.len() >= 3 {
            self.contours.push(GlyphContour {
                points: std::mem::take(&mut self.current),
            });
        } else {
            self.current.clear();
        }
    }
}

impl<'a> GlyphOutlineProvider for TtfGlyphOutlines<'a> {
    fn glyph_outline(&self, glyph_id: u16) -> Option<GlyphOutline> {
        let mut collector = OutlineCollector {
            contours: Vec::new(),
            current: Vec::new(),
            last: (0.0, 0.0),
            steps: self.flatness_steps,
        };
        self.face
            .outline_glyph(ttf_parser::GlyphId(glyph_id), &mut collector)?;
        if collector.current.len() >= 3 {
            collector.contours.push(GlyphContour {
                points: collector.current,
            });
        }
        Some(GlyphOutline {
            contours: collector.contours,
        })
    }
}

/// Premultiplied floating-point RGBA software canvas used by `ColrV1Evaluator`.
#[derive(Debug, Clone)]
pub struct RgbaCanvas {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Premultiplied linear-ish `[r, g, b, a]` pixels in row-major order.
    pixels: Vec<[f32; 4]>,
}

impl RgbaCanvas {
    /// Maximum supported software rasterization dimension per side.
    pub const MAX_DIMENSION: u32 = 4096;

    /// Allocates a transparent `width x height` canvas.
    pub fn new(width: u32, height: u32) -> Result<Self, ColrError> {
        if width == 0 || height == 0 || width > Self::MAX_DIMENSION || height > Self::MAX_DIMENSION {
            return Err(ColrError::InvalidCanvasDimensions { width, height });
        }
        let len = (width as usize)
            .checked_mul(height as usize)
            .ok_or(ColrError::InvalidCanvasDimensions { width, height })?;
        Ok(Self {
            width,
            height,
            pixels: vec![[0.0; 4]; len],
        })
    }

    /// Reads the straight 8-bit `RgbaColor` at `(x, y)`.
    pub fn pixel_rgba8(&self, x: u32, y: u32) -> Option<RgbaColor> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        Some(RgbaColor::from_premul_f32(self.pixels[idx]))
    }

    /// Converts the entire canvas to packed straight RGBA8 bytes (`width * height * 4`).
    pub fn to_rgba8_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for &p in &self.pixels {
            let c = RgbaColor::from_premul_f32(p);
            out.push(c.r);
            out.push(c.g);
            out.push(c.b);
            out.push(c.a);
        }
        out
    }

    /// Counts how many pixels have non-zero alpha.
    pub fn non_transparent_pixel_count(&self) -> usize {
        self.pixels.iter().filter(|p| p[3] > 1e-4).count()
    }

    /// Composites `src` over `self` using `mode` with an optional per-pixel alpha mask.
    pub fn composite_from(
        &mut self,
        src: &Self,
        mode: CompositeMode,
        mask: Option<&[f32]>,
    ) {
        let len = self.pixels.len().min(src.pixels.len());
        match mask {
            Some(m) => {
                for i in 0..len {
                    let cov = m[i].clamp(0.0, 1.0);
                    if cov <= 0.0 && matches!(mode, CompositeMode::SrcOver) {
                        continue;
                    }
                    let s = src.pixels[i];
                    let masked_s = [s[0] * cov, s[1] * cov, s[2] * cov, s[3] * cov];
                    self.pixels[i] = mode.composite_premul(masked_s, self.pixels[i]);
                }
            }
            None => {
                for i in 0..len {
                    self.pixels[i] = mode.composite_premul(src.pixels[i], self.pixels[i]);
                }
            }
        }
    }

    /// Clips all pixels outside `[x_min, x_max) x [y_min, y_max)` to transparent.
    pub fn apply_pixel_clip(&mut self, x_min: f32, y_min: f32, x_max: f32, y_max: f32) {
        for y in 0..self.height {
            let py = y as f32 + 0.5;
            for x in 0..self.width {
                let px = x as f32 + 0.5;
                if px < x_min || px > x_max || py < y_min || py > y_max {
                    let idx = (y as usize) * (self.width as usize) + (x as usize);
                    self.pixels[idx] = [0.0; 4];
                }
            }
        }
    }
}

/// Rasterizes a transformed `GlyphOutline` into a per-pixel coverage mask `[0.0, 1.0]`
/// using 2x2 supersampled non-zero winding evaluation.
pub fn rasterize_outline_mask(outline: &GlyphOutline, width: u32, height: u32) -> Vec<f32> {
    let w = width as usize;
    let h = height as usize;
    let mut mask = vec![0.0_f32; w * h];
    if outline.contours.is_empty() || w == 0 || h == 0 {
        return mask;
    }

    // Precompute bounding box of the outline to skip empty scanlines.
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for contour in &outline.contours {
        for &(x, y) in &contour.points {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
    }
    if !min_x.is_finite() {
        return mask;
    }

    let y_start = (min_y.floor().max(0.0) as usize).min(h);
    let y_end = ((max_y.ceil().max(0.0) as usize) + 1).min(h);
    let x_start = (min_x.floor().max(0.0) as usize).min(w);
    let x_end = ((max_x.ceil().max(0.0) as usize) + 1).min(w);

    const SUB_OFFSETS: [(f32, f32); 4] = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];

    for y in y_start..y_end {
        for x in x_start..x_end {
            let mut hits = 0u32;
            for &(ox, oy) in &SUB_OFFSETS {
                let sx = x as f32 + ox;
                let sy = y as f32 + oy;
                if point_in_outline_nonzero(outline, sx, sy) {
                    hits += 1;
                }
            }
            if hits > 0 {
                mask[y * w + x] = hits as f32 * 0.25;
            }
        }
    }
    mask
}

/// Non-zero winding point-in-polygon test across all contours of `outline`.
fn point_in_outline_nonzero(outline: &GlyphOutline, px: f32, py: f32) -> bool {
    let mut winding: i32 = 0;
    for contour in &outline.contours {
        let pts = &contour.points;
        let n = pts.len();
        if n < 3 {
            continue;
        }
        for i in 0..n {
            let (x0, y0) = pts[i];
            let (x1, y1) = pts[(i + 1) % n];
            if y0 <= py {
                if y1 > py && is_left(x0, y0, x1, y1, px, py) > 0.0 {
                    winding += 1;
                }
            } else if y1 <= py && is_left(x0, y0, x1, y1, px, py) < 0.0 {
                winding -= 1;
            }
        }
    }
    winding != 0
}

#[inline]
fn is_left(x0: f32, y0: f32, x1: f32, y1: f32, px: f32, py: f32) -> f32 {
    (x1 - x0) * (py - y0) - (px - x0) * (y1 - y0)
}

/// Configuration for `ColrV1Evaluator`.
#[derive(Debug, Clone)]
pub struct ColrEvalConfig {
    /// Maximum allowed recursion depth for Paint DAG traversal (default 64).
    pub max_depth: usize,
    /// Maximum total paint node visits per glyph evaluation (default 10,000).
    pub max_operations: usize,
    /// CPAL palette index to use (default 0).
    pub palette_index: u16,
    /// Foreground text color for CPAL index `0xFFFF`.
    pub foreground: RgbaColor,
    /// Optional CSS `@font-palette-values` color overrides.
    pub palette_overrides: Option<HashMap<u16, RgbaColor>>,
}

impl Default for ColrEvalConfig {
    fn default() -> Self {
        Self {
            max_depth: 64,
            max_operations: 10_000,
            palette_index: 0,
            foreground: RgbaColor::BLACK,
            palette_overrides: None,
        }
    }
}

/// Cycle-safe OpenType `COLR` v0/v1 Paint DAG evaluator and software RGBA8 rasterizer.
pub struct ColrV1Evaluator<'a> {
    colr: &'a ColrV1Table,
    cpal: &'a CpalTable,
    outlines: &'a dyn GlyphOutlineProvider,
    config: ColrEvalConfig,
}

struct EvalGuard {
    active_paint_offsets: HashSet<usize>,
    active_colr_glyphs: HashSet<u16>,
    operations: usize,
    max_depth: usize,
    max_operations: usize,
}

impl EvalGuard {
    fn new(max_depth: usize, max_operations: usize) -> Self {
        Self {
            active_paint_offsets: HashSet::new(),
            active_colr_glyphs: HashSet::new(),
            operations: 0,
            max_depth,
            max_operations,
        }
    }

    fn enter_paint(&mut self, offset: usize, depth: usize) -> Result<(), ColrError> {
        if depth > self.max_depth {
            return Err(ColrError::MaxDepthExceeded {
                limit: self.max_depth,
            });
        }
        self.operations += 1;
        if self.operations > self.max_operations {
            return Err(ColrError::OperationBudgetExceeded {
                limit: self.max_operations,
            });
        }
        if !self.active_paint_offsets.insert(offset) {
            return Err(ColrError::CycleDetected { node: offset });
        }
        Ok(())
    }

    fn leave_paint(&mut self, offset: usize) {
        self.active_paint_offsets.remove(&offset);
    }

    fn enter_colr_glyph(&mut self, glyph_id: u16, depth: usize) -> Result<(), ColrError> {
        if depth > self.max_depth {
            return Err(ColrError::MaxDepthExceeded {
                limit: self.max_depth,
            });
        }
        if !self.active_colr_glyphs.insert(glyph_id) {
            return Err(ColrError::CycleDetected {
                node: glyph_id as usize,
            });
        }
        Ok(())
    }

    fn leave_colr_glyph(&mut self, glyph_id: u16) {
        self.active_colr_glyphs.remove(&glyph_id);
    }
}

impl<'a> ColrV1Evaluator<'a> {
    /// Creates a new `COLR` v0/v1 evaluator.
    pub fn new(
        colr: &'a ColrV1Table,
        cpal: &'a CpalTable,
        outlines: &'a dyn GlyphOutlineProvider,
        config: ColrEvalConfig,
    ) -> Self {
        Self {
            colr,
            cpal,
            outlines,
            config,
        }
    }

    /// Rasterizes `glyph_id` into a `width x height` `RgbaCanvas` using `base_transform`
    /// (which maps font design coordinates into canvas pixel coordinates).
    ///
    /// Automatically prefers `COLR` v1 if `glyph_id` is in `v1_base_glyph_paints`,
    /// falling back to `COLR` v0 if present.
    pub fn rasterize_glyph(
        &self,
        glyph_id: u16,
        width: u32,
        height: u32,
        base_transform: Affine2x3,
    ) -> Result<RgbaCanvas, ColrError> {
        let mut canvas = RgbaCanvas::new(width, height)?;
        let mut guard = EvalGuard::new(self.config.max_depth, self.config.max_operations);

        if let Some(&root_offset) = self.colr.v1_base_glyph_paints.get(&glyph_id) {
            guard.enter_colr_glyph(glyph_id, 0)?;
            let res = self.eval_paint(
                root_offset,
                base_transform,
                None,
                &mut canvas,
                &mut guard,
                0,
            );
            guard.leave_colr_glyph(glyph_id);
            res?;

            if let Some(clip) = self.colr.clip_boxes.get(&glyph_id) {
                let (p0x, p0y) = base_transform.transform_point(clip.x_min, clip.y_min);
                let (p1x, p1y) = base_transform.transform_point(clip.x_max, clip.y_max);
                canvas.apply_pixel_clip(
                    p0x.min(p1x),
                    p0y.min(p1y),
                    p0x.max(p1x),
                    p0y.max(p1y),
                );
            }
            return Ok(canvas);
        }

        if let Some(layers) = self.colr.v0_layers_for(glyph_id) {
            for layer in layers {
                if let Some(outline) = self.outlines.glyph_outline(layer.glyph_id) {
                    let transformed = outline.transformed(base_transform);
                    let mask = rasterize_outline_mask(&transformed, width, height);
                    let color = self
                        .cpal
                        .resolve_color(
                            self.config.palette_index,
                            layer.palette_index,
                            self.config.foreground,
                            1.0,
                            self.config.palette_overrides.as_ref(),
                        )
                        .to_premul_f32();
                    fill_solid_masked(&mut canvas, color, Some(&mask));
                }
            }
            return Ok(canvas);
        }

        Err(ColrError::GlyphNotFound(glyph_id))
    }

    /// Validates the Paint DAG for `glyph_id` without rasterizing pixels, verifying there
    /// are no cycles, depth violations, or malformed paint offsets.
    pub fn validate_glyph_dag(&self, glyph_id: u16) -> Result<usize, ColrError> {
        let Some(&root_offset) = self.colr.v1_base_glyph_paints.get(&glyph_id) else {
            if self.colr.v0_layers_for(glyph_id).is_some() {
                return Ok(1);
            }
            return Err(ColrError::GlyphNotFound(glyph_id));
        };
        let mut guard = EvalGuard::new(self.config.max_depth, self.config.max_operations);
        guard.enter_colr_glyph(glyph_id, 0)?;
        let res = self.validate_paint_node(root_offset, &mut guard, 0);
        guard.leave_colr_glyph(glyph_id);
        res?;
        Ok(guard.operations)
    }

    fn validate_paint_node(
        &self,
        offset: usize,
        guard: &mut EvalGuard,
        depth: usize,
    ) -> Result<(), ColrError> {
        guard.enter_paint(offset, depth)?;
        let paint = self.colr.parse_paint_at(offset)?;
        let res = match paint {
            ColrPaint::ColrLayers {
                num_layers,
                first_layer_index,
            } => {
                let start = first_layer_index as usize;
                let end = start.saturating_add(num_layers as usize);
                if end > self.colr.v1_layer_paint_offsets.len() {
                    Err(ColrError::InvalidOffset {
                        context: "PaintColrLayers range",
                        offset: end,
                    })
                } else {
                    for &layer_off in &self.colr.v1_layer_paint_offsets[start..end] {
                        self.validate_paint_node(layer_off, guard, depth + 1)?;
                    }
                    Ok(())
                }
            }
            ColrPaint::Solid { .. }
            | ColrPaint::LinearGradient { .. }
            | ColrPaint::RadialGradient { .. }
            | ColrPaint::SweepGradient { .. } => Ok(()),
            ColrPaint::Glyph { paint_offset, .. }
            | ColrPaint::Transform { paint_offset, .. }
            | ColrPaint::Translate { paint_offset, .. }
            | ColrPaint::Scale { paint_offset, .. }
            | ColrPaint::Rotate { paint_offset, .. }
            | ColrPaint::Skew { paint_offset, .. } => {
                self.validate_paint_node(paint_offset, guard, depth + 1)
            }
            ColrPaint::ColrGlyph { glyph_id } => {
                let &target = self
                    .colr
                    .v1_base_glyph_paints
                    .get(&glyph_id)
                    .ok_or(ColrError::GlyphNotFound(glyph_id))?;
                guard.enter_colr_glyph(glyph_id, depth + 1)?;
                let r = self.validate_paint_node(target, guard, depth + 1);
                guard.leave_colr_glyph(glyph_id);
                r
            }
            ColrPaint::Composite {
                source_paint_offset,
                backdrop_paint_offset,
                ..
            } => {
                self.validate_paint_node(backdrop_paint_offset, guard, depth + 1)?;
                self.validate_paint_node(source_paint_offset, guard, depth + 1)
            }
        };
        guard.leave_paint(offset);
        res
    }

    fn eval_paint(
        &self,
        offset: usize,
        transform: Affine2x3,
        mask: Option<&[f32]>,
        canvas: &mut RgbaCanvas,
        guard: &mut EvalGuard,
        depth: usize,
    ) -> Result<(), ColrError> {
        guard.enter_paint(offset, depth)?;
        let paint = self.colr.parse_paint_at(offset)?;
        let result = match paint {
            ColrPaint::ColrLayers {
                num_layers,
                first_layer_index,
            } => {
                let start = first_layer_index as usize;
                let end = start.saturating_add(num_layers as usize);
                if end > self.colr.v1_layer_paint_offsets.len() {
                    Err(ColrError::InvalidOffset {
                        context: "PaintColrLayers range",
                        offset: end,
                    })
                } else {
                    for &layer_off in &self.colr.v1_layer_paint_offsets[start..end] {
                        self.eval_paint(layer_off, transform, mask, canvas, guard, depth + 1)?;
                    }
                    Ok(())
                }
            }
            ColrPaint::Solid {
                palette_index,
                alpha,
            } => {
                let color = self
                    .cpal
                    .resolve_color(
                        self.config.palette_index,
                        palette_index,
                        self.config.foreground,
                        alpha,
                        self.config.palette_overrides.as_ref(),
                    )
                    .to_premul_f32();
                fill_solid_masked(canvas, color, mask);
                Ok(())
            }
            ColrPaint::LinearGradient {
                color_line,
                x0,
                y0,
                x1,
                y1,
                x2,
                y2,
            } => {
                self.fill_linear_gradient(
                    canvas,
                    &color_line,
                    (x0, y0),
                    (x1, y1),
                    (x2, y2),
                    transform,
                    mask,
                );
                Ok(())
            }
            ColrPaint::RadialGradient {
                color_line,
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
            } => {
                self.fill_radial_gradient(
                    canvas,
                    &color_line,
                    (x0, y0, r0),
                    (x1, y1, r1),
                    transform,
                    mask,
                );
                Ok(())
            }
            ColrPaint::SweepGradient {
                color_line,
                center_x,
                center_y,
                start_angle,
                end_angle,
            } => {
                self.fill_sweep_gradient(
                    canvas,
                    &color_line,
                    (center_x, center_y),
                    start_angle,
                    end_angle,
                    transform,
                    mask,
                );
                Ok(())
            }
            ColrPaint::Glyph {
                paint_offset,
                glyph_id,
            } => {
                let Some(outline) = self.outlines.glyph_outline(glyph_id) else {
                    return Ok(());
                };
                let transformed = outline.transformed(transform);
                let mut glyph_mask =
                    rasterize_outline_mask(&transformed, canvas.width, canvas.height);
                if let Some(outer) = mask {
                    for (gm, &om) in glyph_mask.iter_mut().zip(outer.iter()) {
                        *gm *= om;
                    }
                }
                self.eval_paint(
                    paint_offset,
                    transform,
                    Some(&glyph_mask),
                    canvas,
                    guard,
                    depth + 1,
                )
            }
            ColrPaint::ColrGlyph { glyph_id } => {
                let &target = self
                    .colr
                    .v1_base_glyph_paints
                    .get(&glyph_id)
                    .ok_or(ColrError::GlyphNotFound(glyph_id))?;
                guard.enter_colr_glyph(glyph_id, depth + 1)?;
                let r = self.eval_paint(target, transform, mask, canvas, guard, depth + 1);
                guard.leave_colr_glyph(glyph_id);
                r
            }
            ColrPaint::Transform {
                paint_offset,
                transform: local,
            } => self.eval_paint(
                paint_offset,
                transform.concat(local),
                mask,
                canvas,
                guard,
                depth + 1,
            ),
            ColrPaint::Translate {
                paint_offset,
                dx,
                dy,
            } => self.eval_paint(
                paint_offset,
                transform.concat(Affine2x3::translate(dx, dy)),
                mask,
                canvas,
                guard,
                depth + 1,
            ),
            ColrPaint::Scale {
                paint_offset,
                scale_x,
                scale_y,
                center,
            } => {
                let local = match center {
                    Some((cx, cy)) => Affine2x3::translate(cx, cy)
                        .concat(Affine2x3::scale(scale_x, scale_y))
                        .concat(Affine2x3::translate(-cx, -cy)),
                    None => Affine2x3::scale(scale_x, scale_y),
                };
                self.eval_paint(
                    paint_offset,
                    transform.concat(local),
                    mask,
                    canvas,
                    guard,
                    depth + 1,
                )
            }
            ColrPaint::Rotate {
                paint_offset,
                angle,
                center,
            } => {
                let local = match center {
                    Some((cx, cy)) => Affine2x3::translate(cx, cy)
                        .concat(Affine2x3::rotate_colr(angle))
                        .concat(Affine2x3::translate(-cx, -cy)),
                    None => Affine2x3::rotate_colr(angle),
                };
                self.eval_paint(
                    paint_offset,
                    transform.concat(local),
                    mask,
                    canvas,
                    guard,
                    depth + 1,
                )
            }
            ColrPaint::Skew {
                paint_offset,
                x_skew,
                y_skew,
                center,
            } => {
                let local = match center {
                    Some((cx, cy)) => Affine2x3::translate(cx, cy)
                        .concat(Affine2x3::skew_colr(x_skew, y_skew))
                        .concat(Affine2x3::translate(-cx, -cy)),
                    None => Affine2x3::skew_colr(x_skew, y_skew),
                };
                self.eval_paint(
                    paint_offset,
                    transform.concat(local),
                    mask,
                    canvas,
                    guard,
                    depth + 1,
                )
            }
            ColrPaint::Composite {
                source_paint_offset,
                composite_mode,
                backdrop_paint_offset,
            } => {
                let mut backdrop_buf = RgbaCanvas::new(canvas.width, canvas.height)?;
                let mut source_buf = RgbaCanvas::new(canvas.width, canvas.height)?;
                self.eval_paint(
                    backdrop_paint_offset,
                    transform,
                    None,
                    &mut backdrop_buf,
                    guard,
                    depth + 1,
                )?;
                self.eval_paint(
                    source_paint_offset,
                    transform,
                    None,
                    &mut source_buf,
                    guard,
                    depth + 1,
                )?;
                backdrop_buf.composite_from(&source_buf, composite_mode, None);
                canvas.composite_from(&backdrop_buf, CompositeMode::SrcOver, mask);
                Ok(())
            }
        };
        guard.leave_paint(offset);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_linear_gradient(
        &self,
        canvas: &mut RgbaCanvas,
        color_line: &ColorLine,
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
        transform: Affine2x3,
        mask: Option<&[f32]>,
    ) {
        let Some(inv) = transform.invert() else {
            return;
        };
        // OpenType COLRv1 3-point linear gradient reduction:
        // Project (p1 - p0) onto the perpendicular of (p2 - p0) to obtain reduced p1'.
        let v1 = (p1.0 - p0.0, p1.1 - p0.1);
        let v2 = (p2.0 - p0.0, p2.1 - p0.1);
        let perp = (-v2.1, v2.0);
        let perp_len_sq = perp.0 * perp.0 + perp.1 * perp.1;
        let grad_vec = if perp_len_sq > 1e-8 {
            let proj = (v1.0 * perp.0 + v1.1 * perp.1) / perp_len_sq;
            (perp.0 * proj, perp.1 * proj)
        } else {
            v1
        };
        let denom = grad_vec.0 * grad_vec.0 + grad_vec.1 * grad_vec.1;
        if denom <= 1e-8 {
            return;
        }

        let w = canvas.width as usize;
        for y in 0..canvas.height {
            for x in 0..canvas.width {
                let idx = (y as usize) * w + (x as usize);
                let cov = mask.map_or(1.0, |m| m[idx]);
                if cov <= 0.0 {
                    continue;
                }
                let (gx, gy) = inv.transform_point(x as f32 + 0.5, y as f32 + 0.5);
                let t = ((gx - p0.0) * grad_vec.0 + (gy - p0.1) * grad_vec.1) / denom;
                let c = color_line.sample(
                    t,
                    self.cpal,
                    self.config.palette_index,
                    self.config.foreground,
                    self.config.palette_overrides.as_ref(),
                );
                let src = [c[0] * cov, c[1] * cov, c[2] * cov, c[3] * cov];
                canvas.pixels[idx] = CompositeMode::SrcOver.composite_premul(src, canvas.pixels[idx]);
            }
        }
    }

    fn fill_radial_gradient(
        &self,
        canvas: &mut RgbaCanvas,
        color_line: &ColorLine,
        c0: (f32, f32, f32),
        c1: (f32, f32, f32),
        transform: Affine2x3,
        mask: Option<&[f32]>,
    ) {
        let Some(inv) = transform.invert() else {
            return;
        };
        let (x0, y0, r0) = c0;
        let (x1, y1, r1) = c1;
        let dx = x1 - x0;
        let dy = y1 - y0;
        let dr = r1 - r0;
        let a_coeff = dx * dx + dy * dy - dr * dr;

        let w = canvas.width as usize;
        for y in 0..canvas.height {
            for x in 0..canvas.width {
                let idx = (y as usize) * w + (x as usize);
                let cov = mask.map_or(1.0, |m| m[idx]);
                if cov <= 0.0 {
                    continue;
                }
                let (gx, gy) = inv.transform_point(x as f32 + 0.5, y as f32 + 0.5);
                let px = gx - x0;
                let py = gy - y0;
                let b_half = -(px * dx + py * dy + r0 * dr);
                let c_coeff = px * px + py * py - r0 * r0;

                let t_opt = if a_coeff.abs() <= 1e-8 {
                    if b_half.abs() <= 1e-8 {
                        None
                    } else {
                        let t = -c_coeff / (2.0 * b_half);
                        (r0 + t * dr >= 0.0).then_some(t)
                    }
                } else {
                    let disc = b_half * b_half - a_coeff * c_coeff;
                    if disc < 0.0 {
                        None
                    } else {
                        let sqrt_d = disc.sqrt();
                        let t1 = (-b_half + sqrt_d) / a_coeff;
                        let t2 = (-b_half - sqrt_d) / a_coeff;
                        let hi = t1.max(t2);
                        let lo = t1.min(t2);
                        if r0 + hi * dr >= 0.0 {
                            Some(hi)
                        } else if r0 + lo * dr >= 0.0 {
                            Some(lo)
                        } else {
                            None
                        }
                    }
                };

                if let Some(t) = t_opt {
                    let c = color_line.sample(
                        t,
                        self.cpal,
                        self.config.palette_index,
                        self.config.foreground,
                        self.config.palette_overrides.as_ref(),
                    );
                    let src = [c[0] * cov, c[1] * cov, c[2] * cov, c[3] * cov];
                    canvas.pixels[idx] =
                        CompositeMode::SrcOver.composite_premul(src, canvas.pixels[idx]);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_sweep_gradient(
        &self,
        canvas: &mut RgbaCanvas,
        color_line: &ColorLine,
        center: (f32, f32),
        start_angle: f32,
        end_angle: f32,
        transform: Affine2x3,
        mask: Option<&[f32]>,
    ) {
        let Some(inv) = transform.invert() else {
            return;
        };
        // OpenType COLRv1 sweep angles are in half-turns (0..2 = 0°..360°), counterclockwise from +X.
        let start_rad = (start_angle * std::f32::consts::PI).rem_euclid(std::f32::consts::TAU);
        let span_rad = (end_angle - start_angle) * std::f32::consts::PI;
        if span_rad.abs() <= 1e-6 {
            return;
        }

        let w = canvas.width as usize;
        for y in 0..canvas.height {
            for x in 0..canvas.width {
                let idx = (y as usize) * w + (x as usize);
                let cov = mask.map_or(1.0, |m| m[idx]);
                if cov <= 0.0 {
                    continue;
                }
                let (gx, gy) = inv.transform_point(x as f32 + 0.5, y as f32 + 0.5);
                let ang = (gy - center.1)
                    .atan2(gx - center.0)
                    .rem_euclid(std::f32::consts::TAU);
                let delta = (ang - start_rad).rem_euclid(std::f32::consts::TAU);
                let t = delta / span_rad;
                let c = color_line.sample(
                    t,
                    self.cpal,
                    self.config.palette_index,
                    self.config.foreground,
                    self.config.palette_overrides.as_ref(),
                );
                let src = [c[0] * cov, c[1] * cov, c[2] * cov, c[3] * cov];
                canvas.pixels[idx] = CompositeMode::SrcOver.composite_premul(src, canvas.pixels[idx]);
            }
        }
    }
}

fn fill_solid_masked(canvas: &mut RgbaCanvas, color: [f32; 4], mask: Option<&[f32]>) {
    match mask {
        Some(m) => {
            for (dst, &cov) in canvas.pixels.iter_mut().zip(m.iter()) {
                if cov <= 0.0 {
                    continue;
                }
                let src = [
                    color[0] * cov,
                    color[1] * cov,
                    color[2] * cov,
                    color[3] * cov,
                ];
                *dst = CompositeMode::SrcOver.composite_premul(src, *dst);
            }
        }
        None => {
            for dst in &mut canvas.pixels {
                *dst = CompositeMode::SrcOver.composite_premul(color, *dst);
            }
        }
    }
}

/// Binary builder for OpenType `CPAL` v0/v1 tables.
#[derive(Debug, Clone, Default)]
pub struct CpalBuilder {
    palettes: Vec<Vec<RgbaColor>>,
    palette_types: Vec<CpalPaletteType>,
}

impl CpalBuilder {
    /// Creates an empty `CPAL` table builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a palette of colors (all palettes should share the same entry count).
    pub fn add_palette(&mut self, colors: Vec<RgbaColor>, palette_type: CpalPaletteType) -> u16 {
        let idx = self.palettes.len() as u16;
        self.palettes.push(colors);
        self.palette_types.push(palette_type);
        idx
    }

    /// Serializes the `CPAL` table to OpenType binary bytes (v1 when palette types are non-zero).
    pub fn build(&self) -> Vec<u8> {
        let num_palettes = self.palettes.len() as u16;
        let num_entries = self.palettes.first().map(|p| p.len() as u16).unwrap_or(0);
        let use_v1 = self.palette_types.iter().any(|pt| pt.0 != 0);
        let version: u16 = if use_v1 { 1 } else { 0 };

        let mut all_colors = Vec::new();
        let mut indices = Vec::with_capacity(self.palettes.len());
        for p in &self.palettes {
            indices.push(all_colors.len() as u16);
            all_colors.extend_from_slice(p);
        }

        let header_size = 12 + (num_palettes as usize) * 2 + if use_v1 { 12 } else { 0 };
        let color_records_offset = header_size as u32;
        let palette_types_offset = if use_v1 {
            (header_size + all_colors.len() * 4) as u32
        } else {
            0
        };

        let mut out = Vec::with_capacity(header_size + all_colors.len() * 4 + 64);
        out.extend_from_slice(&version.to_be_bytes());
        out.extend_from_slice(&num_entries.to_be_bytes());
        out.extend_from_slice(&num_palettes.to_be_bytes());
        out.extend_from_slice(&(all_colors.len() as u16).to_be_bytes());
        out.extend_from_slice(&color_records_offset.to_be_bytes());
        for idx in indices {
            out.extend_from_slice(&idx.to_be_bytes());
        }
        if use_v1 {
            out.extend_from_slice(&palette_types_offset.to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes()); // paletteLabelsArrayOffset
            out.extend_from_slice(&0u32.to_be_bytes()); // paletteEntryLabelsArrayOffset
        }
        for c in all_colors {
            out.push(c.b);
            out.push(c.g);
            out.push(c.r);
            out.push(c.a);
        }
        if use_v1 {
            for pt in &self.palette_types {
                out.extend_from_slice(&pt.0.to_be_bytes());
            }
        }
        out
    }
}

/// High-level node specification for constructing binary `COLR` v1 Paint tables with `ColrV1Builder`.
#[derive(Debug, Clone)]
pub enum PaintNodeSpec {
    /// Format 2: Solid color fill.
    Solid {
        /// CPAL entry index.
        palette_index: u16,
        /// Alpha in `0.0..=1.0`.
        alpha: f32,
    },
    /// Format 4: Linear gradient.
    LinearGradient {
        /// Gradient color line.
        color_line: ColorLine,
        /// Start point `(x0, y0)`.
        p0: (i16, i16),
        /// End point `(x1, y1)`.
        p1: (i16, i16),
        /// Rotation point `(x2, y2)`.
        p2: (i16, i16),
    },
    /// Format 6: Radial gradient.
    RadialGradient {
        /// Gradient color line.
        color_line: ColorLine,
        /// Circle 0 `(x0, y0, r0)`.
        c0: (i16, i16, u16),
        /// Circle 1 `(x1, y1, r1)`.
        c1: (i16, i16, u16),
    },
    /// Format 8: Sweep gradient.
    SweepGradient {
        /// Gradient color line.
        color_line: ColorLine,
        /// Center `(cx, cy)`.
        center: (i16, i16),
        /// Start angle in half-turns.
        start_angle: f32,
        /// End angle in half-turns.
        end_angle: f32,
    },
    /// Format 10: PaintGlyph clipping child paint to `glyph_id`.
    Glyph {
        /// Clipping glyph ID.
        glyph_id: u16,
        /// Child paint node.
        paint: Box<PaintNodeSpec>,
    },
    /// Format 11: PaintColrGlyph referencing another COLRv1 base glyph.
    ColrGlyph {
        /// Referenced base glyph ID.
        glyph_id: u16,
    },
    /// Format 12: General `Affine2x3` transform.
    Transform {
        /// Affine matrix.
        transform: Affine2x3,
        /// Child paint node.
        paint: Box<PaintNodeSpec>,
    },
    /// Format 14: Translation.
    Translate {
        /// X translation.
        dx: i16,
        /// Y translation.
        dy: i16,
        /// Child paint node.
        paint: Box<PaintNodeSpec>,
    },
    /// Format 16: Scale.
    Scale {
        /// X scale.
        scale_x: f32,
        /// Y scale.
        scale_y: f32,
        /// Child paint node.
        paint: Box<PaintNodeSpec>,
    },
    /// Format 24: Rotate.
    Rotate {
        /// Angle in half-turns (`1.0` = 180°).
        angle: f32,
        /// Child paint node.
        paint: Box<PaintNodeSpec>,
    },
    /// Format 28: Skew.
    Skew {
        /// X skew in half-turns.
        x_skew: f32,
        /// Y skew in half-turns.
        y_skew: f32,
        /// Child paint node.
        paint: Box<PaintNodeSpec>,
    },
    /// Format 1: Ordered layers painted bottom-to-top.
    Layers(Vec<PaintNodeSpec>),
    /// Format 32: Composite source over backdrop.
    Composite {
        /// Source paint.
        source: Box<PaintNodeSpec>,
        /// Porter-Duff / CSS blend mode.
        mode: CompositeMode,
        /// Backdrop paint.
        backdrop: Box<PaintNodeSpec>,
    },
}

/// Binary builder for OpenType `COLR` v0/v1 tables.
#[derive(Debug, Clone, Default)]
pub struct ColrV1Builder {
    v0_glyphs: Vec<(u16, Vec<ColrV0LayerRecord>)>,
    v1_glyphs: BTreeMap<u16, PaintNodeSpec>,
    clips: BTreeMap<u16, ClipBox>,
}

impl ColrV1Builder {
    /// Creates an empty `COLR` table builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a COLR v0 base glyph and its layer stack.
    pub fn add_v0_glyph(&mut self, glyph_id: u16, layers: Vec<ColrV0LayerRecord>) {
        self.v0_glyphs.push((glyph_id, layers));
    }

    /// Adds a COLR v1 base glyph with its root `PaintNodeSpec`.
    pub fn add_v1_glyph(&mut self, glyph_id: u16, paint: PaintNodeSpec) {
        self.v1_glyphs.insert(glyph_id, paint);
    }

    /// Attaches a `ClipBox` to `glyph_id`.
    pub fn add_clip_box(&mut self, glyph_id: u16, clip: ClipBox) {
        self.clips.insert(glyph_id, clip);
    }

    /// Encodes the `COLR` v1 table into OpenType binary bytes.
    pub fn build(&self) -> Vec<u8> {
        let mut v0_sorted = self.v0_glyphs.clone();
        v0_sorted.sort_by_key(|(gid, _)| *gid);

        let mut v0_layers_flat = Vec::new();
        let mut v0_base_records = Vec::new();
        for (gid, layers) in &v0_sorted {
            let first = v0_layers_flat.len() as u16;
            let count = layers.len() as u16;
            v0_layers_flat.extend_from_slice(layers);
            v0_base_records.push((*gid, first, count));
        }

        // Header size for COLR v1 is 34 bytes.
        let mut buf = vec![0u8; 34];

        let v0_base_offset = if v0_base_records.is_empty() {
            0u32
        } else {
            let off = buf.len() as u32;
            for (gid, first, count) in &v0_base_records {
                buf.extend_from_slice(&gid.to_be_bytes());
                buf.extend_from_slice(&first.to_be_bytes());
                buf.extend_from_slice(&count.to_be_bytes());
            }
            off
        };

        let v0_layers_offset = if v0_layers_flat.is_empty() {
            0u32
        } else {
            let off = buf.len() as u32;
            for l in &v0_layers_flat {
                buf.extend_from_slice(&l.glyph_id.to_be_bytes());
                buf.extend_from_slice(&l.palette_index.to_be_bytes());
            }
            off
        };

        // Serialize Paint subgraphs into a paint pool and collect LayerList offsets.
        let mut paint_pool = Vec::<u8>::new();
        let mut layer_pool_offsets = Vec::<usize>::new();
        let mut base_glyph_pool_offsets = Vec::<(u16, usize)>::new();

        for (&gid, spec) in &self.v1_glyphs {
            let off = encode_paint_node(spec, &mut paint_pool, &mut layer_pool_offsets);
            base_glyph_pool_offsets.push((gid, off));
        }

        // BaseGlyphList: 4 bytes count + 6 bytes per record, followed by LayerList, then paint_pool.
        let base_glyph_list_offset = if base_glyph_pool_offsets.is_empty() {
            0u32
        } else {
            buf.len() as u32
        };
        let bgl_header_size = if base_glyph_pool_offsets.is_empty() {
            0
        } else {
            4 + base_glyph_pool_offsets.len() * 6
        };
        let layer_list_offset = if layer_pool_offsets.is_empty() {
            0u32
        } else {
            (buf.len() + bgl_header_size) as u32
        };
        let ll_header_size = if layer_pool_offsets.is_empty() {
            0
        } else {
            4 + layer_pool_offsets.len() * 4
        };
        let paint_pool_abs = buf.len() + bgl_header_size + ll_header_size;

        if !base_glyph_pool_offsets.is_empty() {
            buf.extend_from_slice(&(base_glyph_pool_offsets.len() as u32).to_be_bytes());
            for (gid, pool_off) in &base_glyph_pool_offsets {
                let abs = paint_pool_abs + *pool_off;
                let rel = (abs - base_glyph_list_offset as usize) as u32;
                buf.extend_from_slice(&gid.to_be_bytes());
                buf.extend_from_slice(&rel.to_be_bytes());
            }
        }

        if !layer_pool_offsets.is_empty() {
            buf.extend_from_slice(&(layer_pool_offsets.len() as u32).to_be_bytes());
            for pool_off in &layer_pool_offsets {
                let abs = paint_pool_abs + *pool_off;
                let rel = (abs - layer_list_offset as usize) as u32;
                buf.extend_from_slice(&rel.to_be_bytes());
            }
        }

        buf.extend_from_slice(&paint_pool);

        // ClipList (format 1).
        let clip_list_offset = if self.clips.is_empty() {
            0u32
        } else {
            let cl_start = buf.len();
            buf.push(1u8); // format 1
            buf.extend_from_slice(&(self.clips.len() as u32).to_be_bytes());
            let records_size = self.clips.len() * 7;
            let boxes_start_rel = 5 + records_size;
            for (i, (&gid, _)) in self.clips.iter().enumerate() {
                buf.extend_from_slice(&gid.to_be_bytes());
                buf.extend_from_slice(&gid.to_be_bytes());
                let rel = (boxes_start_rel + i * 9) as u32;
                push_u24(&mut buf, rel);
            }
            for clip in self.clips.values() {
                buf.push(1u8); // ClipBoxFormat1
                buf.extend_from_slice(&(clip.x_min.round() as i16).to_be_bytes());
                buf.extend_from_slice(&(clip.y_min.round() as i16).to_be_bytes());
                buf.extend_from_slice(&(clip.x_max.round() as i16).to_be_bytes());
                buf.extend_from_slice(&(clip.y_max.round() as i16).to_be_bytes());
            }
            cl_start as u32
        };

        // Patch 34-byte COLR v1 header.
        buf[0..2].copy_from_slice(&1u16.to_be_bytes());
        buf[2..4].copy_from_slice(&(v0_base_records.len() as u16).to_be_bytes());
        buf[4..8].copy_from_slice(&v0_base_offset.to_be_bytes());
        buf[8..12].copy_from_slice(&v0_layers_offset.to_be_bytes());
        buf[12..14].copy_from_slice(&(v0_layers_flat.len() as u16).to_be_bytes());
        buf[14..18].copy_from_slice(&base_glyph_list_offset.to_be_bytes());
        buf[18..22].copy_from_slice(&layer_list_offset.to_be_bytes());
        buf[22..26].copy_from_slice(&clip_list_offset.to_be_bytes());
        buf[26..30].copy_from_slice(&0u32.to_be_bytes()); // varIndexMapOffset
        buf[30..34].copy_from_slice(&0u32.to_be_bytes()); // itemVariationStoreOffset
        buf
    }
}

fn push_u24(out: &mut Vec<u8>, val: u32) {
    out.push(((val >> 16) & 0xFF) as u8);
    out.push(((val >> 8) & 0xFF) as u8);
    out.push((val & 0xFF) as u8);
}

fn encode_f2dot14(v: f32) -> [u8; 2] {
    let raw = (v * 16384.0).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
    raw.to_be_bytes()
}

fn encode_fixed(v: f32) -> [u8; 4] {
    let raw = (v * 65536.0).round().clamp(i32::MIN as f32, i32::MAX as f32) as i32;
    raw.to_be_bytes()
}

fn encode_color_line(cl: &ColorLine, pool: &mut Vec<u8>) -> usize {
    let start = pool.len();
    pool.push(cl.extend as u8);
    pool.extend_from_slice(&(cl.stops.len() as u16).to_be_bytes());
    for s in &cl.stops {
        pool.extend_from_slice(&encode_f2dot14(s.stop_offset));
        pool.extend_from_slice(&s.palette_index.to_be_bytes());
        pool.extend_from_slice(&encode_f2dot14(s.alpha));
    }
    start
}

fn encode_paint_node(
    spec: &PaintNodeSpec,
    pool: &mut Vec<u8>,
    layers_out: &mut Vec<usize>,
) -> usize {
    match spec {
        PaintNodeSpec::Solid {
            palette_index,
            alpha,
        } => {
            let start = pool.len();
            pool.push(2u8);
            pool.extend_from_slice(&palette_index.to_be_bytes());
            pool.extend_from_slice(&encode_f2dot14(*alpha));
            start
        }
        PaintNodeSpec::LinearGradient {
            color_line,
            p0,
            p1,
            p2,
        } => {
            let start = pool.len();
            pool.push(4u8);
            let cl_rel_pos = pool.len();
            push_u24(pool, 0);
            pool.extend_from_slice(&p0.0.to_be_bytes());
            pool.extend_from_slice(&p0.1.to_be_bytes());
            pool.extend_from_slice(&p1.0.to_be_bytes());
            pool.extend_from_slice(&p1.1.to_be_bytes());
            pool.extend_from_slice(&p2.0.to_be_bytes());
            pool.extend_from_slice(&p2.1.to_be_bytes());
            let cl_off = encode_color_line(color_line, pool);
            let rel = (cl_off - start) as u32;
            pool[cl_rel_pos] = ((rel >> 16) & 0xFF) as u8;
            pool[cl_rel_pos + 1] = ((rel >> 8) & 0xFF) as u8;
            pool[cl_rel_pos + 2] = (rel & 0xFF) as u8;
            start
        }
        PaintNodeSpec::RadialGradient { color_line, c0, c1 } => {
            let start = pool.len();
            pool.push(6u8);
            let cl_rel_pos = pool.len();
            push_u24(pool, 0);
            pool.extend_from_slice(&c0.0.to_be_bytes());
            pool.extend_from_slice(&c0.1.to_be_bytes());
            pool.extend_from_slice(&c0.2.to_be_bytes());
            pool.extend_from_slice(&c1.0.to_be_bytes());
            pool.extend_from_slice(&c1.1.to_be_bytes());
            pool.extend_from_slice(&c1.2.to_be_bytes());
            let cl_off = encode_color_line(color_line, pool);
            let rel = (cl_off - start) as u32;
            pool[cl_rel_pos] = ((rel >> 16) & 0xFF) as u8;
            pool[cl_rel_pos + 1] = ((rel >> 8) & 0xFF) as u8;
            pool[cl_rel_pos + 2] = (rel & 0xFF) as u8;
            start
        }
        PaintNodeSpec::SweepGradient {
            color_line,
            center,
            start_angle,
            end_angle,
        } => {
            let start = pool.len();
            pool.push(8u8);
            let cl_rel_pos = pool.len();
            push_u24(pool, 0);
            pool.extend_from_slice(&center.0.to_be_bytes());
            pool.extend_from_slice(&center.1.to_be_bytes());
            pool.extend_from_slice(&encode_f2dot14(*start_angle));
            pool.extend_from_slice(&encode_f2dot14(*end_angle));
            let cl_off = encode_color_line(color_line, pool);
            let rel = (cl_off - start) as u32;
            pool[cl_rel_pos] = ((rel >> 16) & 0xFF) as u8;
            pool[cl_rel_pos + 1] = ((rel >> 8) & 0xFF) as u8;
            pool[cl_rel_pos + 2] = (rel & 0xFF) as u8;
            start
        }
        PaintNodeSpec::Glyph { glyph_id, paint } => {
            let start = pool.len();
            pool.push(10u8);
            let rel_pos = pool.len();
            push_u24(pool, 0);
            pool.extend_from_slice(&glyph_id.to_be_bytes());
            let child_off = encode_paint_node(paint, pool, layers_out);
            let rel = (child_off - start) as u32;
            pool[rel_pos] = ((rel >> 16) & 0xFF) as u8;
            pool[rel_pos + 1] = ((rel >> 8) & 0xFF) as u8;
            pool[rel_pos + 2] = (rel & 0xFF) as u8;
            start
        }
        PaintNodeSpec::ColrGlyph { glyph_id } => {
            let start = pool.len();
            pool.push(11u8);
            pool.extend_from_slice(&glyph_id.to_be_bytes());
            start
        }
        PaintNodeSpec::Transform { transform, paint } => {
            let start = pool.len();
            pool.push(12u8);
            let p_rel_pos = pool.len();
            push_u24(pool, 0);
            let t_rel_pos = pool.len();
            push_u24(pool, 0);
            let tf_off = pool.len();
            pool.extend_from_slice(&encode_fixed(transform.xx));
            pool.extend_from_slice(&encode_fixed(transform.yx));
            pool.extend_from_slice(&encode_fixed(transform.xy));
            pool.extend_from_slice(&encode_fixed(transform.yy));
            pool.extend_from_slice(&encode_fixed(transform.dx));
            pool.extend_from_slice(&encode_fixed(transform.dy));
            let child_off = encode_paint_node(paint, pool, layers_out);
            let p_rel = (child_off - start) as u32;
            let t_rel = (tf_off - start) as u32;
            pool[p_rel_pos] = ((p_rel >> 16) & 0xFF) as u8;
            pool[p_rel_pos + 1] = ((p_rel >> 8) & 0xFF) as u8;
            pool[p_rel_pos + 2] = (p_rel & 0xFF) as u8;
            pool[t_rel_pos] = ((t_rel >> 16) & 0xFF) as u8;
            pool[t_rel_pos + 1] = ((t_rel >> 8) & 0xFF) as u8;
            pool[t_rel_pos + 2] = (t_rel & 0xFF) as u8;
            start
        }
        PaintNodeSpec::Translate { dx, dy, paint } => {
            let start = pool.len();
            pool.push(14u8);
            let rel_pos = pool.len();
            push_u24(pool, 0);
            pool.extend_from_slice(&dx.to_be_bytes());
            pool.extend_from_slice(&dy.to_be_bytes());
            let child_off = encode_paint_node(paint, pool, layers_out);
            let rel = (child_off - start) as u32;
            pool[rel_pos] = ((rel >> 16) & 0xFF) as u8;
            pool[rel_pos + 1] = ((rel >> 8) & 0xFF) as u8;
            pool[rel_pos + 2] = (rel & 0xFF) as u8;
            start
        }
        PaintNodeSpec::Scale {
            scale_x,
            scale_y,
            paint,
        } => {
            let start = pool.len();
            pool.push(16u8);
            let rel_pos = pool.len();
            push_u24(pool, 0);
            pool.extend_from_slice(&encode_f2dot14(*scale_x));
            pool.extend_from_slice(&encode_f2dot14(*scale_y));
            let child_off = encode_paint_node(paint, pool, layers_out);
            let rel = (child_off - start) as u32;
            pool[rel_pos] = ((rel >> 16) & 0xFF) as u8;
            pool[rel_pos + 1] = ((rel >> 8) & 0xFF) as u8;
            pool[rel_pos + 2] = (rel & 0xFF) as u8;
            start
        }
        PaintNodeSpec::Rotate { angle, paint } => {
            let start = pool.len();
            pool.push(24u8);
            let rel_pos = pool.len();
            push_u24(pool, 0);
            pool.extend_from_slice(&encode_f2dot14(*angle));
            let child_off = encode_paint_node(paint, pool, layers_out);
            let rel = (child_off - start) as u32;
            pool[rel_pos] = ((rel >> 16) & 0xFF) as u8;
            pool[rel_pos + 1] = ((rel >> 8) & 0xFF) as u8;
            pool[rel_pos + 2] = (rel & 0xFF) as u8;
            start
        }
        PaintNodeSpec::Skew {
            x_skew,
            y_skew,
            paint,
        } => {
            let start = pool.len();
            pool.push(28u8);
            let rel_pos = pool.len();
            push_u24(pool, 0);
            pool.extend_from_slice(&encode_f2dot14(*x_skew));
            pool.extend_from_slice(&encode_f2dot14(*y_skew));
            let child_off = encode_paint_node(paint, pool, layers_out);
            let rel = (child_off - start) as u32;
            pool[rel_pos] = ((rel >> 16) & 0xFF) as u8;
            pool[rel_pos + 1] = ((rel >> 8) & 0xFF) as u8;
            pool[rel_pos + 2] = (rel & 0xFF) as u8;
            start
        }
        PaintNodeSpec::Layers(items) => {
            let mut offsets = Vec::with_capacity(items.len());
            for item in items {
                offsets.push(encode_paint_node(item, pool, layers_out));
            }
            let first_layer_index = layers_out.len() as u32;
            let num_layers = offsets.len().min(255) as u8;
            layers_out.extend_from_slice(&offsets[..num_layers as usize]);
            let start = pool.len();
            pool.push(1u8);
            pool.push(num_layers);
            pool.extend_from_slice(&first_layer_index.to_be_bytes());
            start
        }
        PaintNodeSpec::Composite {
            source,
            mode,
            backdrop,
        } => {
            let start = pool.len();
            pool.push(32u8);
            let src_rel_pos = pool.len();
            push_u24(pool, 0);
            pool.push(*mode as u8);
            let dst_rel_pos = pool.len();
            push_u24(pool, 0);
            let src_off = encode_paint_node(source, pool, layers_out);
            let dst_off = encode_paint_node(backdrop, pool, layers_out);
            let src_rel = (src_off - start) as u32;
            let dst_rel = (dst_off - start) as u32;
            pool[src_rel_pos] = ((src_rel >> 16) & 0xFF) as u8;
            pool[src_rel_pos + 1] = ((src_rel >> 8) & 0xFF) as u8;
            pool[src_rel_pos + 2] = (src_rel & 0xFF) as u8;
            pool[dst_rel_pos] = ((dst_rel >> 16) & 0xFF) as u8;
            pool[dst_rel_pos + 1] = ((dst_rel >> 8) & 0xFF) as u8;
            pool[dst_rel_pos + 2] = (dst_rel & 0xFF) as u8;
            start
        }
    }
}

// ============================================================================
// SECTION 4: OPENTYPE `CBDT` / `CBLC` BITMAP COLOR EMOJI
// ============================================================================

/// Error returned while parsing or decoding OpenType `CBLC` / `CBDT` bitmap color emoji tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CbdtError {
    /// Unexpected end of binary data.
    UnexpectedEof {
        /// Byte offset.
        offset: usize,
        /// Bytes needed.
        needed: usize,
        /// Buffer size.
        available: usize,
    },
    /// Unsupported `CBLC` or `CBDT` major/minor version (expected `3.0`).
    UnsupportedVersion {
        /// Table name (`"CBLC"` or `"CBDT"`).
        table: &'static str,
        /// Major version.
        major: u16,
        /// Minor version.
        minor: u16,
    },
    /// Unsupported `CBLC` index subtable format (valid: 1..=5).
    UnsupportedIndexFormat(u16),
    /// Unsupported `CBDT` image format.
    UnsupportedImageFormat(u16),
    /// Invalid or out-of-bounds table offset.
    InvalidOffset {
        /// Context string.
        context: &'static str,
        /// Offset value.
        offset: usize,
    },
    /// No bitmap strike available in `CBLC`.
    NoStrikesAvailable,
    /// Glyph ID not found in the selected strike.
    GlyphNotFound {
        /// Requested glyph ID.
        glyph_id: u16,
        /// Strike index searched.
        strike_index: usize,
    },
    /// Embedded PNG payload failed signature or decode validation.
    InvalidPngPayload(String),
    /// Missing constant metrics required by `CBDT` Format 19 or Format 5.
    MissingConstantMetrics(u16),
}

impl fmt::Display for CbdtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof {
                offset,
                needed,
                available,
            } => write!(
                f,
                "CBDT/CBLC unexpected EOF at {offset} (needed {needed}, len {available})"
            ),
            Self::UnsupportedVersion {
                table,
                major,
                minor,
            } => write!(f, "unsupported {table} version {major}.{minor}"),
            Self::UnsupportedIndexFormat(fmt_id) => {
                write!(f, "unsupported CBLC index subtable format {fmt_id}")
            }
            Self::UnsupportedImageFormat(fmt_id) => {
                write!(f, "unsupported CBDT image format {fmt_id}")
            }
            Self::InvalidOffset { context, offset } => {
                write!(f, "invalid CBDT/CBLC offset {offset} in {context}")
            }
            Self::NoStrikesAvailable => write!(f, "CBLC table contains no bitmap strikes"),
            Self::GlyphNotFound {
                glyph_id,
                strike_index,
            } => write!(
                f,
                "glyph {glyph_id} not found in CBLC strike {strike_index}"
            ),
            Self::InvalidPngPayload(msg) => write!(f, "invalid embedded PNG payload: {msg}"),
            Self::MissingConstantMetrics(gid) => {
                write!(f, "glyph {gid} requires constant metrics from CBLC subtable")
            }
        }
    }
}

impl std::error::Error for CbdtError {}

impl From<ColrError> for CbdtError {
    fn from(err: ColrError) -> Self {
        match err {
            ColrError::UnexpectedEof {
                offset,
                needed,
                available,
            } => Self::UnexpectedEof {
                offset,
                needed,
                available,
            },
            ColrError::InvalidOffset { context, offset } => {
                Self::InvalidOffset { context, offset }
            }
            other => Self::InvalidPngPayload(other.to_string()),
        }
    }
}

/// 12-byte OpenType `SbitLineMetrics` structure embedded in `CBLC` `BitmapSize` records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SbitLineMetrics {
    /// Ascender in pixels.
    pub ascender: i8,
    /// Descender in pixels.
    pub descender: i8,
    /// Maximum glyph width in pixels.
    pub width_max: u8,
    /// Caret slope numerator.
    pub caret_slope_numerator: i8,
    /// Caret slope denominator.
    pub caret_slope_denominator: i8,
    /// Caret offset.
    pub caret_offset: i8,
    /// Minimum origin SB.
    pub min_origin_sb: i8,
    /// Minimum advance SB.
    pub min_advance_sb: i8,
    /// Maximum before BL.
    pub max_before_bl: i8,
    /// Minimum after BL.
    pub min_after_bl: i8,
    /// Reserved pad byte 1.
    pub pad1: i8,
    /// Reserved pad byte 2.
    pub pad2: i8,
}

impl SbitLineMetrics {
    fn parse(r: &mut BinReader<'_>) -> Result<Self, CbdtError> {
        Ok(Self {
            ascender: r.read_i8()?,
            descender: r.read_i8()?,
            width_max: r.read_u8()?,
            caret_slope_numerator: r.read_i8()?,
            caret_slope_denominator: r.read_i8()?,
            caret_offset: r.read_i8()?,
            min_origin_sb: r.read_i8()?,
            min_advance_sb: r.read_i8()?,
            max_before_bl: r.read_i8()?,
            min_after_bl: r.read_i8()?,
            pad1: r.read_i8()?,
            pad2: r.read_i8()?,
        })
    }

    fn write_to(&self, out: &mut Vec<u8>) {
        out.push(self.ascender as u8);
        out.push(self.descender as u8);
        out.push(self.width_max);
        out.push(self.caret_slope_numerator as u8);
        out.push(self.caret_slope_denominator as u8);
        out.push(self.caret_offset as u8);
        out.push(self.min_origin_sb as u8);
        out.push(self.min_advance_sb as u8);
        out.push(self.max_before_bl as u8);
        out.push(self.min_after_bl as u8);
        out.push(self.pad1 as u8);
        out.push(self.pad2 as u8);
    }
}

/// 5-byte OpenType `SmallGlyphMetrics` structure (used by `CBDT` Format 17 & Format 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SmallGlyphMetrics {
    /// Bitmap height in pixels.
    pub height: u8,
    /// Bitmap width in pixels.
    pub width: u8,
    /// Horizontal (or vertical) left-side bearing in pixels.
    pub bearing_x: i8,
    /// Horizontal (or vertical) top-side bearing in pixels.
    pub bearing_y: i8,
    /// Advance width in pixels.
    pub advance: u8,
}

impl SmallGlyphMetrics {
    fn parse(r: &mut BinReader<'_>) -> Result<Self, CbdtError> {
        Ok(Self {
            height: r.read_u8()?,
            width: r.read_u8()?,
            bearing_x: r.read_i8()?,
            bearing_y: r.read_i8()?,
            advance: r.read_u8()?,
        })
    }

    /// Promotes `SmallGlyphMetrics` into `BigGlyphMetrics`.
    pub fn to_big(self) -> BigGlyphMetrics {
        BigGlyphMetrics {
            height: self.height,
            width: self.width,
            hori_bearing_x: self.bearing_x,
            hori_bearing_y: self.bearing_y,
            hori_advance: self.advance,
            vert_bearing_x: -(self.width as i8 / 2),
            vert_bearing_y: 0,
            vert_advance: self.height,
        }
    }

    fn write_to(&self, out: &mut Vec<u8>) {
        out.push(self.height);
        out.push(self.width);
        out.push(self.bearing_x as u8);
        out.push(self.bearing_y as u8);
        out.push(self.advance);
    }
}

/// 8-byte OpenType `BigGlyphMetrics` structure (used by `CBDT` Format 18, Format 2, and `CBLC` Formats 2/5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BigGlyphMetrics {
    /// Bitmap height in pixels.
    pub height: u8,
    /// Bitmap width in pixels.
    pub width: u8,
    /// Horizontal left-side bearing.
    pub hori_bearing_x: i8,
    /// Horizontal top-side bearing.
    pub hori_bearing_y: i8,
    /// Horizontal advance width.
    pub hori_advance: u8,
    /// Vertical bearing X.
    pub vert_bearing_x: i8,
    /// Vertical bearing Y.
    pub vert_bearing_y: i8,
    /// Vertical advance height.
    pub vert_advance: u8,
}

impl BigGlyphMetrics {
    fn parse(r: &mut BinReader<'_>) -> Result<Self, CbdtError> {
        Ok(Self {
            height: r.read_u8()?,
            width: r.read_u8()?,
            hori_bearing_x: r.read_i8()?,
            hori_bearing_y: r.read_i8()?,
            hori_advance: r.read_u8()?,
            vert_bearing_x: r.read_i8()?,
            vert_bearing_y: r.read_i8()?,
            vert_advance: r.read_u8()?,
        })
    }

    fn write_to(&self, out: &mut Vec<u8>) {
        out.push(self.height);
        out.push(self.width);
        out.push(self.hori_bearing_x as u8);
        out.push(self.hori_bearing_y as u8);
        out.push(self.hori_advance);
        out.push(self.vert_bearing_x as u8);
        out.push(self.vert_bearing_y as u8);
        out.push(self.vert_advance);
    }
}

/// Supported `CBLC` `IndexSubTable` formats (Formats 1..=5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CblcIndexSubTableData {
    /// Format 1: Variable metrics, contiguous glyph range, 4-byte offsets into `CBDT`.
    Format1 {
        /// `num_glyphs + 1` offsets relative to `image_data_offset`.
        sbit_offsets: Vec<u32>,
    },
    /// Format 2: Constant metrics & constant byte size across contiguous glyph range.
    Format2 {
        /// Fixed byte size of every glyph's `CBDT` record.
        image_size: u32,
        /// Shared `BigGlyphMetrics` for all glyphs in this subtable.
        big_metrics: BigGlyphMetrics,
    },
    /// Format 3: Variable metrics, contiguous glyph range, 2-byte offsets into `CBDT`.
    Format3 {
        /// `num_glyphs + 1` 16-bit offsets relative to `image_data_offset`.
        sbit_offsets: Vec<u16>,
    },
    /// Format 4: Variable metrics, sparse glyph ID -> offset pairs.
    Format4 {
        /// Sorted `(glyph_id, offset)` pairs plus trailing sentinel `(0, end_offset)`.
        glyph_offset_pairs: Vec<(u16, u16)>,
    },
    /// Format 5: Constant metrics & constant byte size, sparse sorted glyph ID array.
    Format5 {
        /// Fixed byte size of every glyph's `CBDT` record.
        image_size: u32,
        /// Shared `BigGlyphMetrics`.
        big_metrics: BigGlyphMetrics,
        /// Sorted list of covered glyph IDs.
        glyph_ids: Vec<u16>,
    },
}

/// Parsed `CBLC` `IndexSubTable` covering `[first_glyph_index, last_glyph_index]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CblcIndexSubTable {
    /// First glyph ID covered by this subtable.
    pub first_glyph_index: u16,
    /// Last glyph ID covered by this subtable (inclusive).
    pub last_glyph_index: u16,
    /// `CBDT` image format code (e.g. `17`, `18`, `19`).
    pub image_format: u16,
    /// Base byte offset inside `CBDT` for this subtable's glyph records.
    pub image_data_offset: u32,
    /// Format-specific offset/metrics data.
    pub data: CblcIndexSubTableData,
}

/// Location of a single glyph's bitmap record inside `CBDT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphBitmapLocation {
    /// Byte offset inside `CBDT`.
    pub cbdt_offset: usize,
    /// Byte length inside `CBDT`.
    pub cbdt_length: usize,
    /// `CBDT` image format (`17`, `18`, `19`, `1`, `2`, `5`).
    pub image_format: u16,
    /// Constant metrics supplied by `CBLC` Format 2 or 5 (needed for `CBDT` Format 19 / Format 5).
    pub constant_metrics: Option<BigGlyphMetrics>,
}

impl CblcIndexSubTable {
    /// Looks up `glyph_id` in this index subtable and returns its `CBDT` byte range.
    pub fn lookup(&self, glyph_id: u16) -> Option<GlyphBitmapLocation> {
        if glyph_id < self.first_glyph_index || glyph_id > self.last_glyph_index {
            return None;
        }
        let base = self.image_data_offset as usize;
        match &self.data {
            CblcIndexSubTableData::Format1 { sbit_offsets } => {
                let idx = (glyph_id - self.first_glyph_index) as usize;
                let start = *sbit_offsets.get(idx)? as usize;
                let end = *sbit_offsets.get(idx + 1)? as usize;
                if end < start {
                    return None;
                }
                let len = end - start;
                if len == 0 {
                    return None;
                }
                Some(GlyphBitmapLocation {
                    cbdt_offset: base.checked_add(start)?,
                    cbdt_length: len,
                    image_format: self.image_format,
                    constant_metrics: None,
                })
            }
            CblcIndexSubTableData::Format2 {
                image_size,
                big_metrics,
            } => {
                let idx = (glyph_id - self.first_glyph_index) as usize;
                let size = *image_size as usize;
                if size == 0 {
                    return None;
                }
                Some(GlyphBitmapLocation {
                    cbdt_offset: base.checked_add(idx.checked_mul(size)?)?,
                    cbdt_length: size,
                    image_format: self.image_format,
                    constant_metrics: Some(*big_metrics),
                })
            }
            CblcIndexSubTableData::Format3 { sbit_offsets } => {
                let idx = (glyph_id - self.first_glyph_index) as usize;
                let start = *sbit_offsets.get(idx)? as usize;
                let end = *sbit_offsets.get(idx + 1)? as usize;
                if end < start {
                    return None;
                }
                let len = end - start;
                if len == 0 {
                    return None;
                }
                Some(GlyphBitmapLocation {
                    cbdt_offset: base.checked_add(start)?,
                    cbdt_length: len,
                    image_format: self.image_format,
                    constant_metrics: None,
                })
            }
            CblcIndexSubTableData::Format4 { glyph_offset_pairs } => {
                if glyph_offset_pairs.len() < 2 {
                    return None;
                }
                let searchable = &glyph_offset_pairs[..glyph_offset_pairs.len() - 1];
                let idx = searchable
                    .binary_search_by_key(&glyph_id, |&(g, _)| g)
                    .ok()?;
                let start = glyph_offset_pairs[idx].1 as usize;
                let end = glyph_offset_pairs[idx + 1].1 as usize;
                if end <= start {
                    return None;
                }
                Some(GlyphBitmapLocation {
                    cbdt_offset: base.checked_add(start)?,
                    cbdt_length: end - start,
                    image_format: self.image_format,
                    constant_metrics: None,
                })
            }
            CblcIndexSubTableData::Format5 {
                image_size,
                big_metrics,
                glyph_ids,
            } => {
                let idx = glyph_ids.binary_search(&glyph_id).ok()?;
                let size = *image_size as usize;
                if size == 0 {
                    return None;
                }
                Some(GlyphBitmapLocation {
                    cbdt_offset: base.checked_add(idx.checked_mul(size)?)?,
                    cbdt_length: size,
                    image_format: self.image_format,
                    constant_metrics: Some(*big_metrics),
                })
            }
        }
    }
}

/// Single `CBLC` bitmap strike (`BitmapSize` header + its parsed `IndexSubTable`s).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitmapStrike {
    /// Offset to `IndexSubTableArray` from start of `CBLC`.
    pub index_subtable_array_offset: u32,
    /// Total byte size of the index subtables for this strike.
    pub index_tables_size: u32,
    /// Number of `IndexSubTable`s in this strike.
    pub number_of_index_subtables: u32,
    /// Reserved color reference (0).
    pub color_ref: u32,
    /// Horizontal line metrics.
    pub hori: SbitLineMetrics,
    /// Vertical line metrics.
    pub vert: SbitLineMetrics,
    /// Lowest glyph ID in this strike.
    pub start_glyph_index: u16,
    /// Highest glyph ID in this strike.
    pub end_glyph_index: u16,
    /// Horizontal pixels per em.
    pub ppem_x: u8,
    /// Vertical pixels per em.
    pub ppem_y: u8,
    /// Bit depth (typically 32 for color PNG strikes).
    pub bit_depth: u8,
    /// Strike flags (`0x01` = horizontal, `0x02` = vertical).
    pub flags: i8,
    /// Parsed index subtables for glyph lookup.
    pub subtables: Vec<CblcIndexSubTable>,
}

impl BitmapStrike {
    /// Looks up `glyph_id` across all `IndexSubTable`s in this strike.
    pub fn lookup_glyph(&self, glyph_id: u16) -> Option<GlyphBitmapLocation> {
        if glyph_id < self.start_glyph_index || glyph_id > self.end_glyph_index {
            return None;
        }
        for sub in &self.subtables {
            if let Some(loc) = sub.lookup(glyph_id) {
                return Some(loc);
            }
        }
        None
    }
}

/// Parsed OpenType `CBLC` (Color Bitmap Location) table (version 3.0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CblcTable {
    /// Major version (3).
    pub major_version: u16,
    /// Minor version (0).
    pub minor_version: u16,
    /// Available bitmap strikes at various `ppem` sizes.
    pub strikes: Vec<BitmapStrike>,
}

impl CblcTable {
    /// Parses a binary OpenType `CBLC` table.
    pub fn parse(data: &[u8]) -> Result<Self, CbdtError> {
        let mut r = BinReader::new(data);
        let major_version = r.read_u16()?;
        let minor_version = r.read_u16()?;
        if major_version != 3 || minor_version != 0 {
            return Err(CbdtError::UnsupportedVersion {
                table: "CBLC",
                major: major_version,
                minor: minor_version,
            });
        }
        let num_sizes = r.read_u32()? as usize;
        let mut strikes = Vec::with_capacity(num_sizes);

        for _ in 0..num_sizes {
            let index_subtable_array_offset = r.read_u32()?;
            let index_tables_size = r.read_u32()?;
            let number_of_index_subtables = r.read_u32()?;
            let color_ref = r.read_u32()?;
            let hori = SbitLineMetrics::parse(&mut r)?;
            let vert = SbitLineMetrics::parse(&mut r)?;
            let start_glyph_index = r.read_u16()?;
            let end_glyph_index = r.read_u16()?;
            let ppem_x = r.read_u8()?;
            let ppem_y = r.read_u8()?;
            let bit_depth = r.read_u8()?;
            let flags = r.read_i8()?;

            let subtables = parse_index_subtables(
                data,
                index_subtable_array_offset as usize,
                number_of_index_subtables as usize,
            )?;

            strikes.push(BitmapStrike {
                index_subtable_array_offset,
                index_tables_size,
                number_of_index_subtables,
                color_ref,
                hori,
                vert,
                start_glyph_index,
                end_glyph_index,
                ppem_x,
                ppem_y,
                bit_depth,
                flags,
                subtables,
            });
        }

        Ok(Self {
            major_version,
            minor_version,
            strikes,
        })
    }

    /// Selects the best strike index for `requested_ppem`:
    /// 1. Exact `ppem_y == requested_ppem` match if available.
    /// 2. Otherwise the smallest strike with `ppem_y > requested_ppem` (crisp downscaling).
    /// 3. Otherwise the largest available strike with `ppem_y < requested_ppem` (minimal upscaling).
    pub fn select_best_strike(&self, requested_ppem: u16) -> Option<usize> {
        if self.strikes.is_empty() {
            return None;
        }
        let req = requested_ppem.max(1);
        let mut best_ge: Option<(usize, u16)> = None;
        let mut best_lt: Option<(usize, u16)> = None;

        for (idx, strike) in self.strikes.iter().enumerate() {
            let ppem = strike.ppem_y.max(strike.ppem_x) as u16;
            if ppem == req {
                return Some(idx);
            }
            if ppem > req {
                match best_ge {
                    None => best_ge = Some((idx, ppem)),
                    Some((_, cur)) if ppem < cur => best_ge = Some((idx, ppem)),
                    _ => {}
                }
            } else {
                match best_lt {
                    None => best_lt = Some((idx, ppem)),
                    Some((_, cur)) if ppem > cur => best_lt = Some((idx, ppem)),
                    _ => {}
                }
            }
        }

        best_ge.or(best_lt).map(|(idx, _)| idx)
    }

    /// Selects the best strike that actually contains `glyph_id` for `requested_ppem`.
    pub fn select_best_strike_for_glyph(
        &self,
        glyph_id: u16,
        requested_ppem: u16,
    ) -> Option<(usize, GlyphBitmapLocation)> {
        let req = requested_ppem.max(1);
        let mut best_ge: Option<(usize, u16, GlyphBitmapLocation)> = None;
        let mut best_lt: Option<(usize, u16, GlyphBitmapLocation)> = None;

        for (idx, strike) in self.strikes.iter().enumerate() {
            let Some(loc) = strike.lookup_glyph(glyph_id) else {
                continue;
            };
            let ppem = strike.ppem_y.max(strike.ppem_x) as u16;
            if ppem == req {
                return Some((idx, loc));
            }
            if ppem > req {
                match best_ge {
                    None => best_ge = Some((idx, ppem, loc)),
                    Some((_, cur, _)) if ppem < cur => best_ge = Some((idx, ppem, loc)),
                    _ => {}
                }
            } else {
                match best_lt {
                    None => best_lt = Some((idx, ppem, loc)),
                    Some((_, cur, _)) if ppem > cur => best_lt = Some((idx, ppem, loc)),
                    _ => {}
                }
            }
        }

        best_ge
            .or(best_lt)
            .map(|(idx, _, loc)| (idx, loc))
    }
}

fn parse_index_subtables(
    data: &[u8],
    array_offset: usize,
    count: usize,
) -> Result<Vec<CblcIndexSubTable>, CbdtError> {
    let mut ar = BinReader::at(data, array_offset)?;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let first_glyph_index = ar.read_u16()?;
        let last_glyph_index = ar.read_u16()?;
        let additional_offset = ar.read_u32()? as usize;
        entries.push((first_glyph_index, last_glyph_index, additional_offset));
    }

    let mut out = Vec::with_capacity(count);
    for (first_glyph_index, last_glyph_index, add_off) in entries {
        if last_glyph_index < first_glyph_index {
            continue;
        }
        let sub_abs = array_offset.checked_add(add_off).ok_or(CbdtError::InvalidOffset {
            context: "CBLC IndexSubTable",
            offset: add_off,
        })?;
        let mut sr = BinReader::at(data, sub_abs)?;
        let index_format = sr.read_u16()?;
        let image_format = sr.read_u16()?;
        let image_data_offset = sr.read_u32()?;
        let num_glyphs = (last_glyph_index - first_glyph_index) as usize + 1;

        let sub_data = match index_format {
            1 => {
                let mut offsets = Vec::with_capacity(num_glyphs + 1);
                for _ in 0..=num_glyphs {
                    offsets.push(sr.read_u32()?);
                }
                CblcIndexSubTableData::Format1 {
                    sbit_offsets: offsets,
                }
            }
            2 => {
                let image_size = sr.read_u32()?;
                let big_metrics = BigGlyphMetrics::parse(&mut sr)?;
                CblcIndexSubTableData::Format2 {
                    image_size,
                    big_metrics,
                }
            }
            3 => {
                let mut offsets = Vec::with_capacity(num_glyphs + 1);
                for _ in 0..=num_glyphs {
                    offsets.push(sr.read_u16()?);
                }
                CblcIndexSubTableData::Format3 {
                    sbit_offsets: offsets,
                }
            }
            4 => {
                let num_pairs = sr.read_u32()? as usize;
                let mut pairs = Vec::with_capacity(num_pairs + 1);
                for _ in 0..=num_pairs {
                    let gid = sr.read_u16()?;
                    let off = sr.read_u16()?;
                    pairs.push((gid, off));
                }
                CblcIndexSubTableData::Format4 {
                    glyph_offset_pairs: pairs,
                }
            }
            5 => {
                let image_size = sr.read_u32()?;
                let big_metrics = BigGlyphMetrics::parse(&mut sr)?;
                let num_gids = sr.read_u32()? as usize;
                let mut glyph_ids = Vec::with_capacity(num_gids);
                for _ in 0..num_gids {
                    glyph_ids.push(sr.read_u16()?);
                }
                CblcIndexSubTableData::Format5 {
                    image_size,
                    big_metrics,
                    glyph_ids,
                }
            }
            other => return Err(CbdtError::UnsupportedIndexFormat(other)),
        };

        out.push(CblcIndexSubTable {
            first_glyph_index,
            last_glyph_index,
            image_format,
            image_data_offset,
            data: sub_data,
        });
    }
    Ok(out)
}

/// Decoded PNG IHDR metadata for quick inspection without full decompression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PngHeaderInfo {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Bits per channel.
    pub bit_depth: u8,
    /// PNG color type (2 = RGB, 3 = Indexed, 6 = RGBA).
    pub color_type: u8,
}

/// Validates PNG magic signature and extracts IHDR dimensions & color type.
pub fn inspect_png_header(bytes: &[u8]) -> Result<PngHeaderInfo, CbdtError> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if bytes.len() < 24 || bytes[0..8] != PNG_SIG {
        return Err(CbdtError::InvalidPngPayload(
            "missing PNG signature or truncated IHDR".to_string(),
        ));
    }
    if &bytes[12..16] != b"IHDR" {
        return Err(CbdtError::InvalidPngPayload(
            "first PNG chunk is not IHDR".to_string(),
        ));
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let bit_depth = *bytes.get(24).ok_or_else(|| {
        CbdtError::InvalidPngPayload("truncated IHDR bit_depth".to_string())
    })?;
    let color_type = *bytes.get(25).ok_or_else(|| {
        CbdtError::InvalidPngPayload("truncated IHDR color_type".to_string())
    })?;
    Ok(PngHeaderInfo {
        width,
        height,
        bit_depth,
        color_type,
    })
}

/// Raw or encoded bitmap payload extracted from `CBDT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmojiBitmapPayload {
    /// Embedded PNG image bytes (`CBDT` Formats 17, 18, 19).
    Png(Vec<u8>),
    /// Uncompressed raw pixel bytes (`CBDT` Formats 1, 2, 5).
    Raw {
        /// Bit depth from strike header (`1`, `2`, `4`, `8`, `32`).
        bit_depth: u8,
        /// Raw pixel bytes.
        data: Vec<u8>,
    },
}

/// Decoded color emoji bitmap glyph from `CBDT`/`CBLC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmojiBitmapGlyph {
    /// Glyph ID.
    pub glyph_id: u16,
    /// Horizontal ppem of the source strike.
    pub strike_ppem_x: u8,
    /// Vertical ppem of the source strike.
    pub strike_ppem_y: u8,
    /// `CBDT` image format code (`17`, `18`, `19`, `1`, `2`, `5`).
    pub image_format: u16,
    /// Glyph metrics (promoted to `BigGlyphMetrics`).
    pub metrics: BigGlyphMetrics,
    /// Original payload bytes (PNG or raw).
    pub payload: EmojiBitmapPayload,
    /// Decoded straight RGBA8 pixels (`pixel_width * pixel_height * 4`).
    pub rgba8: Vec<u8>,
    /// Decoded bitmap width in pixels.
    pub pixel_width: u32,
    /// Decoded bitmap height in pixels.
    pub pixel_height: u32,
}

impl EmojiBitmapGlyph {
    /// Scales the decoded RGBA8 bitmap to `target_ppem` using bilinear filtering,
    /// returning `(scaled_width, scaled_height, scaled_rgba8)`.
    pub fn scale_to_ppem(&self, target_ppem: u16) -> (u32, u32, Vec<u8>) {
        let src_ppem = self.strike_ppem_y.max(self.strike_ppem_x).max(1) as f32;
        let factor = (target_ppem.max(1) as f32) / src_ppem;
        let dst_w = ((self.pixel_width as f32 * factor).round() as u32).max(1);
        let dst_h = ((self.pixel_height as f32 * factor).round() as u32).max(1);
        if dst_w == self.pixel_width && dst_h == self.pixel_height {
            return (dst_w, dst_h, self.rgba8.clone());
        }
        let scaled = bilinear_scale_rgba8(
            &self.rgba8,
            self.pixel_width,
            self.pixel_height,
            dst_w,
            dst_h,
        );
        (dst_w, dst_h, scaled)
    }
}

/// Pure-Rust bilinear scaler for straight RGBA8 bitmaps.
pub fn bilinear_scale_rgba8(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Vec::new();
    }
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let x_ratio = src_w as f32 / dst_w as f32;
    let y_ratio = src_h as f32 / dst_h as f32;

    for dy in 0..dst_h {
        let sy = ((dy as f32 + 0.5) * y_ratio - 0.5).clamp(0.0, (src_h - 1) as f32);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(src_h - 1);
        let fy = sy - y0 as f32;

        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * x_ratio - 0.5).clamp(0.0, (src_w - 1) as f32);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(src_w - 1);
            let fx = sx - x0 as f32;

            let i00 = ((y0 * src_w + x0) * 4) as usize;
            let i10 = ((y0 * src_w + x1) * 4) as usize;
            let i01 = ((y1 * src_w + x0) * 4) as usize;
            let i11 = ((y1 * src_w + x1) * 4) as usize;
            let o = ((dy * dst_w + dx) * 4) as usize;

            for c in 0..4 {
                let v00 = src.get(i00 + c).copied().unwrap_or(0) as f32;
                let v10 = src.get(i10 + c).copied().unwrap_or(0) as f32;
                let v01 = src.get(i01 + c).copied().unwrap_or(0) as f32;
                let v11 = src.get(i11 + c).copied().unwrap_or(0) as f32;
                let top = v00 + (v10 - v00) * fx;
                let bot = v01 + (v11 - v01) * fx;
                let val = top + (bot - top) * fy;
                out[o + c] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Parsed OpenType `CBDT` (Color Bitmap Data) table (version 3.0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CbdtTable {
    /// Major version (3).
    pub major_version: u16,
    /// Minor version (0).
    pub minor_version: u16,
    /// Raw backing bytes of the `CBDT` table.
    raw_bytes: Vec<u8>,
}

impl CbdtTable {
    /// Parses the `CBDT` header (`majorVersion = 3, minorVersion = 0`) and stores backing bytes.
    pub fn parse(data: &[u8]) -> Result<Self, CbdtError> {
        let mut r = BinReader::new(data);
        let major_version = r.read_u16()?;
        let minor_version = r.read_u16()?;
        if major_version != 3 || minor_version != 0 {
            return Err(CbdtError::UnsupportedVersion {
                table: "CBDT",
                major: major_version,
                minor: minor_version,
            });
        }
        Ok(Self {
            major_version,
            minor_version,
            raw_bytes: data.to_vec(),
        })
    }

    /// Returns the raw `CBDT` byte slice.
    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_bytes
    }
}

/// Combined `CBLC` + `CBDT` color emoji bitmap decoder.
#[derive(Debug, Clone)]
pub struct CbdtCblcDecoder {
    /// Parsed `CBLC` table.
    pub cblc: CblcTable,
    /// Parsed `CBDT` table.
    pub cbdt: CbdtTable,
}

impl CbdtCblcDecoder {
    /// Parses standalone `CBLC` and `CBDT` table byte slices.
    pub fn from_tables(cblc_bytes: &[u8], cbdt_bytes: &[u8]) -> Result<Self, CbdtError> {
        let cblc = CblcTable::parse(cblc_bytes)?;
        let cbdt = CbdtTable::parse(cbdt_bytes)?;
        Ok(Self { cblc, cbdt })
    }

    /// Extracts and parses `CBLC` + `CBDT` directly from an OpenType SFNT font binary.
    pub fn from_sfnt(font_bytes: &[u8]) -> Result<Self, CbdtError> {
        let dir = SfntTableDirectory::parse(font_bytes)?;
        let cblc_bytes = dir.table_slice(font_bytes, *b"CBLC")?;
        let cbdt_bytes = dir.table_slice(font_bytes, *b"CBDT")?;
        Self::from_tables(cblc_bytes, cbdt_bytes)
    }

    /// Lists all available `(strike_index, ppem_x, ppem_y, bit_depth)` tuples.
    pub fn available_strikes(&self) -> Vec<(usize, u8, u8, u8)> {
        self.cblc
            .strikes
            .iter()
            .enumerate()
            .map(|(i, s)| (i, s.ppem_x, s.ppem_y, s.bit_depth))
            .collect()
    }

    /// Selects the optimal strike for `requested_ppem` and decodes `glyph_id`.
    pub fn decode_glyph(
        &self,
        glyph_id: u16,
        requested_ppem: u16,
    ) -> Result<EmojiBitmapGlyph, CbdtError> {
        if self.cblc.strikes.is_empty() {
            return Err(CbdtError::NoStrikesAvailable);
        }
        let (strike_idx, loc) = self
            .cblc
            .select_best_strike_for_glyph(glyph_id, requested_ppem)
            .ok_or(CbdtError::GlyphNotFound {
                glyph_id,
                strike_index: self.cblc.select_best_strike(requested_ppem).unwrap_or(0),
            })?;
        self.decode_at_location(glyph_id, strike_idx, loc)
    }

    /// Decodes `glyph_id` from a specific `strike_index`.
    pub fn decode_glyph_in_strike(
        &self,
        glyph_id: u16,
        strike_index: usize,
    ) -> Result<EmojiBitmapGlyph, CbdtError> {
        let strike = self
            .cblc
            .strikes
            .get(strike_index)
            .ok_or(CbdtError::NoStrikesAvailable)?;
        let loc = strike
            .lookup_glyph(glyph_id)
            .ok_or(CbdtError::GlyphNotFound {
                glyph_id,
                strike_index,
            })?;
        self.decode_at_location(glyph_id, strike_index, loc)
    }

    fn decode_at_location(
        &self,
        glyph_id: u16,
        strike_index: usize,
        loc: GlyphBitmapLocation,
    ) -> Result<EmojiBitmapGlyph, CbdtError> {
        let strike = &self.cblc.strikes[strike_index];
        let end = loc
            .cbdt_offset
            .checked_add(loc.cbdt_length)
            .ok_or(CbdtError::InvalidOffset {
                context: "CBDT glyph slice",
                offset: loc.cbdt_offset,
            })?;
        if end > self.cbdt.raw_bytes.len() {
            return Err(CbdtError::UnexpectedEof {
                offset: loc.cbdt_offset,
                needed: loc.cbdt_length,
                available: self.cbdt.raw_bytes.len(),
            });
        }
        let slice = &self.cbdt.raw_bytes[loc.cbdt_offset..end];
        let mut r = BinReader::new(slice);

        match loc.image_format {
            // Format 17: SmallGlyphMetrics + uint32 dataLen + PNG bytes
            17 => {
                let small = SmallGlyphMetrics::parse(&mut r)?;
                let data_len = r.read_u32()? as usize;
                let png_bytes = r.read_bytes(data_len)?.to_vec();
                let (pixel_width, pixel_height, rgba8) = decode_embedded_png(&png_bytes)?;
                Ok(EmojiBitmapGlyph {
                    glyph_id,
                    strike_ppem_x: strike.ppem_x,
                    strike_ppem_y: strike.ppem_y,
                    image_format: 17,
                    metrics: small.to_big(),
                    payload: EmojiBitmapPayload::Png(png_bytes),
                    rgba8,
                    pixel_width,
                    pixel_height,
                })
            }
            // Format 18: BigGlyphMetrics + uint32 dataLen + PNG bytes
            18 => {
                let big = BigGlyphMetrics::parse(&mut r)?;
                let data_len = r.read_u32()? as usize;
                let png_bytes = r.read_bytes(data_len)?.to_vec();
                let (pixel_width, pixel_height, rgba8) = decode_embedded_png(&png_bytes)?;
                Ok(EmojiBitmapGlyph {
                    glyph_id,
                    strike_ppem_x: strike.ppem_x,
                    strike_ppem_y: strike.ppem_y,
                    image_format: 18,
                    metrics: big,
                    payload: EmojiBitmapPayload::Png(png_bytes),
                    rgba8,
                    pixel_width,
                    pixel_height,
                })
            }
            // Format 19: Metrics from CBLC subtable + uint32 dataLen + PNG bytes
            19 => {
                let big = loc
                    .constant_metrics
                    .ok_or(CbdtError::MissingConstantMetrics(glyph_id))?;
                let data_len = r.read_u32()? as usize;
                let png_bytes = r.read_bytes(data_len)?.to_vec();
                let (pixel_width, pixel_height, rgba8) = decode_embedded_png(&png_bytes)?;
                Ok(EmojiBitmapGlyph {
                    glyph_id,
                    strike_ppem_x: strike.ppem_x,
                    strike_ppem_y: strike.ppem_y,
                    image_format: 19,
                    metrics: big,
                    payload: EmojiBitmapPayload::Png(png_bytes),
                    rgba8,
                    pixel_width,
                    pixel_height,
                })
            }
            // Format 1: SmallGlyphMetrics + byte-aligned raw bitmap
            1 => {
                let small = SmallGlyphMetrics::parse(&mut r)?;
                let big = small.to_big();
                let raw = r.read_bytes(r.remaining())?.to_vec();
                let rgba8 = decode_raw_bitmap(&raw, big.width as u32, big.height as u32, strike.bit_depth);
                Ok(EmojiBitmapGlyph {
                    glyph_id,
                    strike_ppem_x: strike.ppem_x,
                    strike_ppem_y: strike.ppem_y,
                    image_format: 1,
                    metrics: big,
                    payload: EmojiBitmapPayload::Raw {
                        bit_depth: strike.bit_depth,
                        data: raw,
                    },
                    rgba8,
                    pixel_width: big.width as u32,
                    pixel_height: big.height as u32,
                })
            }
            // Format 2: BigGlyphMetrics + byte-aligned raw bitmap
            2 => {
                let big = BigGlyphMetrics::parse(&mut r)?;
                let raw = r.read_bytes(r.remaining())?.to_vec();
                let rgba8 = decode_raw_bitmap(&raw, big.width as u32, big.height as u32, strike.bit_depth);
                Ok(EmojiBitmapGlyph {
                    glyph_id,
                    strike_ppem_x: strike.ppem_x,
                    strike_ppem_y: strike.ppem_y,
                    image_format: 2,
                    metrics: big,
                    payload: EmojiBitmapPayload::Raw {
                        bit_depth: strike.bit_depth,
                        data: raw,
                    },
                    rgba8,
                    pixel_width: big.width as u32,
                    pixel_height: big.height as u32,
                })
            }
            // Format 5: Metrics from CBLC subtable + byte-aligned raw bitmap
            5 => {
                let big = loc
                    .constant_metrics
                    .ok_or(CbdtError::MissingConstantMetrics(glyph_id))?;
                let raw = r.read_bytes(r.remaining())?.to_vec();
                let rgba8 = decode_raw_bitmap(&raw, big.width as u32, big.height as u32, strike.bit_depth);
                Ok(EmojiBitmapGlyph {
                    glyph_id,
                    strike_ppem_x: strike.ppem_x,
                    strike_ppem_y: strike.ppem_y,
                    image_format: 5,
                    metrics: big,
                    payload: EmojiBitmapPayload::Raw {
                        bit_depth: strike.bit_depth,
                        data: raw,
                    },
                    rgba8,
                    pixel_width: big.width as u32,
                    pixel_height: big.height as u32,
                })
            }
            other => Err(CbdtError::UnsupportedImageFormat(other)),
        }
    }
}

fn decode_embedded_png(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), CbdtError> {
    let _hdr = inspect_png_header(png_bytes)?;
    let pixmap = tiny_skia::Pixmap::decode_png(png_bytes)
        .map_err(|e| CbdtError::InvalidPngPayload(e.to_string()))?;
    let w = pixmap.width();
    let h = pixmap.height();
    let mut rgba8 = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        rgba8.push(c.red());
        rgba8.push(c.green());
        rgba8.push(c.blue());
        rgba8.push(c.alpha());
    }
    Ok((w, h, rgba8))
}

fn decode_raw_bitmap(raw: &[u8], width: u32, height: u32, bit_depth: u8) -> Vec<u8> {
    let total_pixels = (width as usize).saturating_mul(height as usize);
    let mut rgba = vec![0u8; total_pixels * 4];
    match bit_depth {
        32 => {
            // BGRA8 or RGBA8 32-bit raw pixels (OpenType CBDT raw 32-bit uses BGRA).
            for i in 0..total_pixels {
                let s = i * 4;
                if s + 3 < raw.len() {
                    rgba[s] = raw[s + 2];
                    rgba[s + 1] = raw[s + 1];
                    rgba[s + 2] = raw[s];
                    rgba[s + 3] = raw[s + 3];
                }
            }
        }
        8 => {
            for i in 0..total_pixels {
                let v = raw.get(i).copied().unwrap_or(0);
                let d = i * 4;
                rgba[d] = 255;
                rgba[d + 1] = 255;
                rgba[d + 2] = 255;
                rgba[d + 3] = v;
            }
        }
        1 => {
            let row_bytes = (width as usize).div_ceil(8);
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let byte = raw.get(y * row_bytes + (x / 8)).copied().unwrap_or(0);
                    let bit = (byte >> (7 - (x % 8))) & 1;
                    let d = (y * width as usize + x) * 4;
                    let a = if bit != 0 { 255 } else { 0 };
                    rgba[d] = 255;
                    rgba[d + 1] = 255;
                    rgba[d + 2] = 255;
                    rgba[d + 3] = a;
                }
            }
        }
        _ => {}
    }
    rgba
}

/// Encodes a straight RGBA8 image into valid PNG bytes via `tiny_skia::Pixmap::encode_png`.
pub fn encode_rgba8_to_png(width: u32, height: u32, rgba8: &[u8]) -> Result<Vec<u8>, CbdtError> {
    let mut pm = tiny_skia::Pixmap::new(width, height).ok_or_else(|| {
        CbdtError::InvalidPngPayload(format!("invalid PNG dimensions {width}x{height}"))
    })?;
    let expected = (width as usize) * (height as usize) * 4;
    if rgba8.len() != expected {
        return Err(CbdtError::InvalidPngPayload(format!(
            "expected {expected} RGBA bytes, got {}",
            rgba8.len()
        )));
    }
    let pm_data = pm.data_mut();
    for i in (0..expected).step_by(4) {
        let r = rgba8[i];
        let g = rgba8[i + 1];
        let b = rgba8[i + 2];
        let a = rgba8[i + 3];
        let premul = tiny_skia::ColorU8::from_rgba(r, g, b, a).premultiply();
        pm_data[i] = premul.red();
        pm_data[i + 1] = premul.green();
        pm_data[i + 2] = premul.blue();
        pm_data[i + 3] = premul.alpha();
    }
    pm.encode_png()
        .map_err(|e| CbdtError::InvalidPngPayload(e.to_string()))
}

/// Glyph entry specification for `CblcCbdtBuilder`.
#[derive(Debug, Clone)]
pub enum CbdtGlyphSpec {
    /// Format 17: Small metrics + PNG bytes.
    Format17Png {
        /// Glyph ID.
        glyph_id: u16,
        /// Small metrics.
        metrics: SmallGlyphMetrics,
        /// Embedded PNG bytes.
        png_bytes: Vec<u8>,
    },
    /// Format 18: Big metrics + PNG bytes.
    Format18Png {
        /// Glyph ID.
        glyph_id: u16,
        /// Big metrics.
        metrics: BigGlyphMetrics,
        /// Embedded PNG bytes.
        png_bytes: Vec<u8>,
    },
    /// Format 19: Constant CBLC Format 2 metrics + PNG bytes.
    Format19Png {
        /// Glyph ID.
        glyph_id: u16,
        /// Shared big metrics (used for CBLC Format 2 subtable).
        metrics: BigGlyphMetrics,
        /// Embedded PNG bytes (all Format 19 entries in a strike are padded to equal record size).
        png_bytes: Vec<u8>,
    },
}

/// Strike specification for `CblcCbdtBuilder`.
#[derive(Debug, Clone)]
pub struct CbdtStrikeSpec {
    /// Horizontal ppem.
    pub ppem_x: u8,
    /// Vertical ppem.
    pub ppem_y: u8,
    /// Bit depth (32 for color PNG).
    pub bit_depth: u8,
    /// Glyphs included in this strike.
    pub glyphs: Vec<CbdtGlyphSpec>,
}

/// Binary builder that emits spec-compliant paired `CBLC` + `CBDT` v3.0 tables.
#[derive(Debug, Clone, Default)]
pub struct CblcCbdtBuilder {
    strikes: Vec<CbdtStrikeSpec>,
}

impl CblcCbdtBuilder {
    /// Creates an empty `CBLC`/`CBDT` builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a strike specification.
    pub fn add_strike(&mut self, strike: CbdtStrikeSpec) {
        self.strikes.push(strike);
    }

    /// Builds `(cblc_bytes, cbdt_bytes)`.
    pub fn build(&self) -> (Vec<u8>, Vec<u8>) {
        let mut cbdt = Vec::new();
        // CBDT v3.0 header: major=3, minor=0.
        cbdt.extend_from_slice(&3u16.to_be_bytes());
        cbdt.extend_from_slice(&0u16.to_be_bytes());

        // CBLC v3.0 header: major=3, minor=0, numSizes.
        let num_strikes = self.strikes.len();
        let header_and_sizes_len = 8 + num_strikes * 48;
        let mut cblc = vec![0u8; header_and_sizes_len];
        cblc[0..2].copy_from_slice(&3u16.to_be_bytes());
        cblc[2..4].copy_from_slice(&0u16.to_be_bytes());
        cblc[4..8].copy_from_slice(&(num_strikes as u32).to_be_bytes());

        for (s_idx, strike) in self.strikes.iter().enumerate() {
            let sub_array_offset = cblc.len() as u32;
            let mut min_gid = u16::MAX;
            let mut max_gid = 0u16;

            // Emit one IndexSubTable per glyph group (simple and supports mixed Formats 17/18/19).
            let mut subtable_blobs: Vec<(u16, u16, Vec<u8>)> = Vec::new();
            for g in &strike.glyphs {
                match g {
                    CbdtGlyphSpec::Format17Png {
                        glyph_id,
                        metrics,
                        png_bytes,
                    } => {
                        min_gid = min_gid.min(*glyph_id);
                        max_gid = max_gid.max(*glyph_id);
                        let img_base = cbdt.len() as u32;
                        metrics.write_to(&mut cbdt);
                        cbdt.extend_from_slice(&(png_bytes.len() as u32).to_be_bytes());
                        cbdt.extend_from_slice(png_bytes);
                        let rec_len = (cbdt.len() as u32) - img_base;

                        let mut sub = Vec::new();
                        sub.extend_from_slice(&1u16.to_be_bytes()); // indexFormat = 1
                        sub.extend_from_slice(&17u16.to_be_bytes()); // imageFormat = 17
                        sub.extend_from_slice(&img_base.to_be_bytes());
                        sub.extend_from_slice(&0u32.to_be_bytes());
                        sub.extend_from_slice(&rec_len.to_be_bytes());
                        subtable_blobs.push((*glyph_id, *glyph_id, sub));
                    }
                    CbdtGlyphSpec::Format18Png {
                        glyph_id,
                        metrics,
                        png_bytes,
                    } => {
                        min_gid = min_gid.min(*glyph_id);
                        max_gid = max_gid.max(*glyph_id);
                        let img_base = cbdt.len() as u32;
                        metrics.write_to(&mut cbdt);
                        cbdt.extend_from_slice(&(png_bytes.len() as u32).to_be_bytes());
                        cbdt.extend_from_slice(png_bytes);
                        let rec_len = (cbdt.len() as u32) - img_base;

                        let mut sub = Vec::new();
                        sub.extend_from_slice(&3u16.to_be_bytes()); // indexFormat = 3 (16-bit offsets)
                        sub.extend_from_slice(&18u16.to_be_bytes()); // imageFormat = 18
                        sub.extend_from_slice(&img_base.to_be_bytes());
                        sub.extend_from_slice(&0u16.to_be_bytes());
                        sub.extend_from_slice(&(rec_len as u16).to_be_bytes());
                        subtable_blobs.push((*glyph_id, *glyph_id, sub));
                    }
                    CbdtGlyphSpec::Format19Png {
                        glyph_id,
                        metrics,
                        png_bytes,
                    } => {
                        min_gid = min_gid.min(*glyph_id);
                        max_gid = max_gid.max(*glyph_id);
                        let img_base = cbdt.len() as u32;
                        cbdt.extend_from_slice(&(png_bytes.len() as u32).to_be_bytes());
                        cbdt.extend_from_slice(png_bytes);
                        let rec_len = (cbdt.len() as u32) - img_base;

                        let mut sub = Vec::new();
                        sub.extend_from_slice(&2u16.to_be_bytes()); // indexFormat = 2 (constant metrics)
                        sub.extend_from_slice(&19u16.to_be_bytes()); // imageFormat = 19
                        sub.extend_from_slice(&img_base.to_be_bytes());
                        sub.extend_from_slice(&rec_len.to_be_bytes());
                        metrics.write_to(&mut sub);
                        subtable_blobs.push((*glyph_id, *glyph_id, sub));
                    }
                }
            }

            if min_gid > max_gid {
                min_gid = 0;
                max_gid = 0;
            }

            let num_sub = subtable_blobs.len() as u32;
            let array_bytes_len = subtable_blobs.len() * 8;
            let mut running_off = array_bytes_len as u32;
            for (first, last, blob) in &subtable_blobs {
                cblc.extend_from_slice(&first.to_be_bytes());
                cblc.extend_from_slice(&last.to_be_bytes());
                cblc.extend_from_slice(&running_off.to_be_bytes());
                running_off += blob.len() as u32;
            }
            for (_, _, blob) in &subtable_blobs {
                cblc.extend_from_slice(blob);
            }
            let index_tables_size = (cblc.len() as u32) - sub_array_offset;

            // Write 48-byte BitmapSize record at 8 + s_idx * 48.
            let rec_off = 8 + s_idx * 48;
            let mut rec = Vec::with_capacity(48);
            rec.extend_from_slice(&sub_array_offset.to_be_bytes());
            rec.extend_from_slice(&index_tables_size.to_be_bytes());
            rec.extend_from_slice(&num_sub.to_be_bytes());
            rec.extend_from_slice(&0u32.to_be_bytes()); // colorRef
            let hori = SbitLineMetrics {
                ascender: strike.ppem_y as i8,
                descender: 0,
                width_max: strike.ppem_x,
                ..SbitLineMetrics::default()
            };
            hori.write_to(&mut rec);
            SbitLineMetrics::default().write_to(&mut rec);
            rec.extend_from_slice(&min_gid.to_be_bytes());
            rec.extend_from_slice(&max_gid.to_be_bytes());
            rec.push(strike.ppem_x);
            rec.push(strike.ppem_y);
            rec.push(strike.bit_depth);
            rec.push(1u8); // flags = horizontal
            cblc[rec_off..rec_off + 48].copy_from_slice(&rec);
        }

        (cblc, cbdt)
    }
}

// ============================================================================
// SECTION 5: UNIFIED COLOR EMOJI FORMAT DETECTION & RENDERING PIPELINE
// ============================================================================

/// Detected OpenType color emoji format inside a font binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorEmojiFormat {
    /// Vector `COLR` v1 + `CPAL`.
    ColrV1,
    /// Layered `COLR` v0 + `CPAL`.
    ColrV0,
    /// Embedded PNG/raw bitmap `CBDT` + `CBLC`.
    CbdtCblc,
    /// No color emoji tables present.
    None,
}

/// Inspects an SFNT font binary and returns the highest-fidelity color emoji format available.
pub fn detect_color_emoji_format(font_bytes: &[u8]) -> ColorEmojiFormat {
    let Ok(dir) = SfntTableDirectory::parse(font_bytes) else {
        return ColorEmojiFormat::None;
    };
    if dir.has_table(*b"COLR") && dir.has_table(*b"CPAL") {
        if let Ok(colr_slice) = dir.table_slice(font_bytes, *b"COLR") {
            if colr_slice.len() >= 2 {
                let ver = u16::from_be_bytes([colr_slice[0], colr_slice[1]]);
                if ver >= 1 {
                    return ColorEmojiFormat::ColrV1;
                }
                return ColorEmojiFormat::ColrV0;
            }
        }
    }
    if dir.has_table(*b"CBDT") && dir.has_table(*b"CBLC") {
        return ColorEmojiFormat::CbdtCblc;
    }
    ColorEmojiFormat::None
}

/// Packs an arbitrary map of `(tag, bytes)` tables into a valid OpenType SFNT binary container.
pub fn build_sfnt_container(tables: &[([u8; 4], &[u8])]) -> Vec<u8> {
    let mut sorted: Vec<([u8; 4], &[u8])> = tables.to_vec();
    sorted.sort_by_key(|(tag, _)| *tag);
    let num_tables = sorted.len() as u16;
    let entry_selector = if num_tables > 0 {
        15u16.saturating_sub(num_tables.leading_zeros() as u16)
    } else {
        0
    };
    let search_range = (1u16 << entry_selector) * 16;
    let range_shift = num_tables * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12usize + sorted.len() * 16;
    let mut record_meta = Vec::with_capacity(sorted.len());
    for (tag, data) in &sorted {
        let padded_len = (data.len() + 3) & !3;
        record_meta.push((*tag, offset as u32, data.len() as u32));
        offset += padded_len;
    }

    for (tag, off, len) in record_meta {
        out.extend_from_slice(&tag);
        out.extend_from_slice(&0u32.to_be_bytes()); // checksum
        out.extend_from_slice(&off.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
    }

    for (_, data) in &sorted {
        out.extend_from_slice(data);
        let pad = (4 - (data.len() % 4)) % 4;
        for _ in 0..pad {
            out.push(0);
        }
    }
    out
}
