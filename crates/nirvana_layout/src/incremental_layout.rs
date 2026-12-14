#![forbid(unsafe_code)]

//! Phase 3/10 Incremental Layout, Relayout Boundaries & Intrinsic Size Memoization (`L-16`, `L-17`).
//!
//! This module implements a production-grade incremental layout architecture inspired by
//! CSS Containment Level 2 and modern layout-result caching engines:
//!
//! - **Relayout Boundaries (`RelayoutBoundaryDetector`, `ContainmentFlags`, `BoundaryEligibility`)**:
//!   Classifies nodes that isolate layout dirtiness — including CSS `contain: layout | size |
//!   strict | content` and fixed-size `overflow: hidden | scroll | auto | clip` containers — so
//!   mutations inside an isolated subtree never trigger document-root relayout.
//! - **Dirty-Flag Propagation (`LayoutDirtyFlags`, `LayoutDirtyTree`, `DirtyPropagationResult`)**:
//!   Tracks fine-grained dirtiness (`NeedsSelfLayout`, `NeedsChildLayout`, `NeedsPositionedLayout`,
//!   `NeedsIntrinsicRecalc`, `NeedsSimplifiedLayout`, `NeedsOverflowRecalc`, `NeedsSubtreeLayout`)
//!   and propagates upward iteratively (stack-safe on 50,000+ deep trees) until hitting a relayout
//!   boundary or document root.
//! - **Intrinsic Size Memoization (`IntrinsicSizeCache`, `MinMaxSizes`, `IntrinsicConstraintKey`)**:
//!   Memoizes `min-content` and `max-content` inline/block sizes keyed by
//!   `(node_id, writing_mode, available_block_size, font_epoch)` with `O(1)` targeted node
//!   invalidation and size-containment-aware ancestor invalidation.
//! - **Layout Fragment Result Cache (`LayoutFragmentCache`, `ConstraintSpace`, `CachedLayoutResult`)**:
//!   Memoizes computed box geometry and child offsets keyed by
//!   `(node_id, available_inline_q4, available_block_q4, percentage_base_q4, floats_signature)`
//!   with multi-slot per-node storage (supporting two-pass measure + layout) so unchanged subtrees
//!   skip layout in `O(1)`.
//! - **Incremental Layout Engine (`IncrementalLayoutEngine`, `IncrementalLayoutReport`)**:
//!   Schedules minimal relayout passes from detected boundaries, supports fast-path positioned-only
//!   movement (`NeedsPositionedLayout`), simplified overflow-only updates, boundary escalation
//!   guards, and detailed telemetry on 10,000+ box trees.

use crate::box_type::{BoxType, LayoutBox};
use crate::dimensions::{Dimensions, EdgeSizes};
use crate::writing_mode::{InlineDirection, WritingMode};
use nirvana_core::geometry::Rect;
use nirvana_style::values::{ComputedValues, Display, Length, Overflow, Position};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

// ============================================================================
// Constants & Tunable Limits
// ============================================================================

/// Fixed-point quantization factor: 16 sub-pixel units per CSS pixel (Q4 / 1/16th px).
pub const Q4_SCALE: f64 = 16.0_f64;

/// Inverse of [`Q4_SCALE`] (`0.0625 px`).
pub const Q4_INV_SCALE: f64 = 1.0_f64 / 16.0_f64;

/// Maximum finite coordinate magnitude permitted in incremental layout (`1e9 px`).
pub const MAX_LAYOUT_COORD_PX: f64 = 1.0e9_f64;

/// Minimum finite coordinate magnitude permitted in incremental layout (`-1e9 px`).
pub const MIN_LAYOUT_COORD_PX: f64 = -1.0e9_f64;

/// Default maximum number of entries in [`IntrinsicSizeCache`].
pub const DEFAULT_MAX_INTRINSIC_CACHE_ENTRIES: usize = 65_536;

/// Default maximum number of total cached fragment slots across [`LayoutFragmentCache`].
pub const DEFAULT_MAX_FRAGMENT_CACHE_ENTRIES: usize = 131_072;

/// Maximum number of distinct [`ConstraintSpace`] slots retained per node in
/// [`LayoutFragmentCache`] (enables two-pass flex/grid measure + final layout hits).
pub const MAX_SLOTS_PER_NODE: usize = 4;

/// Default estimated average glyph advance ratio relative to `font_size` when no
/// shaped font metrics are attached to a text node.
pub const DEFAULT_CHAR_ADVANCE_RATIO: f32 = 0.6_f32;

/// Default line-height multiplier relative to `font_size`.
pub const DEFAULT_LINE_HEIGHT_RATIO: f32 = 1.2_f32;

/// Default font size in CSS pixels when unspecified.
pub const DEFAULT_FONT_SIZE_PX: f32 = 16.0_f32;

/// Tolerance in CSS pixels for comparing old vs. new outer box sizes during
/// boundary escalation checks.
pub const SIZE_CHANGE_EPSILON_PX: f32 = 0.0625_f32;

// ============================================================================
// Core Identifiers, Epochs & Q4 Fixed-Point Quantization
// ============================================================================

/// Compact, copyable identifier for a node inside [`IncrementalLayoutTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LayoutNodeId(pub u32);

impl LayoutNodeId {
    /// Sentinel identifier representing an absent or invalid node.
    pub const INVALID: Self = Self(u32::MAX);

    /// Conventional identifier for the document root node (index 0).
    pub const ROOT: Self = Self(0);

    /// Creates a `LayoutNodeId` from a `u32` index.
    #[inline]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Creates a `LayoutNodeId` from a `usize` index, returning `None` on overflow
    /// or collision with [`Self::INVALID`].
    #[inline]
    pub fn from_usize(idx: usize) -> Option<Self> {
        let raw = u32::try_from(idx).ok()?;
        if raw == u32::MAX {
            None
        } else {
            Some(Self(raw))
        }
    }

    /// Returns the underlying `usize` index for arena indexing.
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// Returns `true` when this identifier is not [`Self::INVALID`].
    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != u32::MAX
    }
}

impl fmt::Display for LayoutNodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_valid() {
            write!(f, "Node({})", self.0)
        } else {
            write!(f, "Node(INVALID)")
        }
    }
}

/// Monotonically increasing font-loading epoch.
///
/// Whenever a `@font-face` finishes loading or fallback fonts change, bumping the
/// `FontEpoch` automatically partitions [`IntrinsicSizeCache`] keys without requiring
/// an immediate full-cache scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FontEpoch(pub u64);

impl FontEpoch {
    /// Initial font epoch at engine startup.
    pub const INITIAL: Self = Self(1);

    /// Returns the next epoch value (wrapping safely past 0).
    #[inline]
    pub const fn next(self) -> Self {
        let bumped = self.0.wrapping_add(1);
        if bumped == 0 {
            Self(1)
        } else {
            Self(bumped)
        }
    }
}

/// Monotonically increasing layout pass generation counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LayoutGeneration(pub u64);

impl LayoutGeneration {
    /// Generation 0 indicates a node has never been laid out.
    pub const NEVER: Self = Self(0);

    /// Returns the next generation number.
    #[inline]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Fixed-point Q4 quantized CSS pixel value (1/16th CSS pixel resolution).
///
/// Using Q4 fixed-point integers in cache keys eliminates floating-point `-0.0` /
/// `NaN` hashing issues and absorbs sub-1/32px floating-point rounding jitter while
/// preserving subpixel layout accuracy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QuantizedPx(pub i64);

impl QuantizedPx {
    /// Sentinel value representing an indefinite / unconstrained dimension (`auto` / `None`).
    pub const INDEFINITE: Self = Self(i64::MIN);

    /// Exact zero CSS pixels.
    pub const ZERO: Self = Self(0);

    /// Quantizes a finite `f32` CSS pixel measurement to Q4 fixed-point.
    /// Non-finite (`NaN` / `±Inf`) inputs map to [`Self::INDEFINITE`].
    #[inline]
    pub fn from_f32(px: f32) -> Self {
        if !px.is_finite() {
            return Self::INDEFINITE;
        }
        Self::from_f64(f64::from(px))
    }

    /// Quantizes an `Option<f32>` CSS pixel measurement (`None` -> [`Self::INDEFINITE`]).
    #[inline]
    pub fn from_option_f32(px: Option<f32>) -> Self {
        match px {
            Some(v) => Self::from_f32(v),
            None => Self::INDEFINITE,
        }
    }

    /// Quantizes a finite `f64` CSS pixel measurement to Q4 fixed-point, clamped to
    /// `[MIN_LAYOUT_COORD_PX, MAX_LAYOUT_COORD_PX]`.
    #[inline]
    pub fn from_f64(px: f64) -> Self {
        if !px.is_finite() {
            return Self::INDEFINITE;
        }
        let clamped = px.clamp(MIN_LAYOUT_COORD_PX, MAX_LAYOUT_COORD_PX);
        let scaled = (clamped * Q4_SCALE).round();
        Self(scaled as i64)
    }

    /// Returns `true` if this value represents an indefinite constraint.
    #[inline]
    pub const fn is_indefinite(self) -> bool {
        self.0 == i64::MIN
    }

    /// Returns `true` if this value represents a definite finite pixel length.
    #[inline]
    pub const fn is_definite(self) -> bool {
        self.0 != i64::MIN
    }

    /// Converts back to `Option<f32>` (`None` when [`Self::INDEFINITE`]).
    #[inline]
    pub fn to_option_f32(self) -> Option<f32> {
        if self.is_indefinite() {
            None
        } else {
            Some((self.0 as f64 * Q4_INV_SCALE) as f32)
        }
    }

    /// Converts back to `f32`, returning `0.0` when [`Self::INDEFINITE`].
    #[inline]
    pub fn to_f32_or_zero(self) -> f32 {
        self.to_option_f32().unwrap_or(0.0)
    }

    /// Converts back to `f64`, returning `0.0` when [`Self::INDEFINITE`].
    #[inline]
    pub fn to_f64_or_zero(self) -> f64 {
        if self.is_indefinite() {
            0.0
        } else {
            self.0 as f64 * Q4_INV_SCALE
        }
    }

    /// Returns the absolute difference in Q4 units between two definite values,
    /// or `None` if either value is indefinite.
    #[inline]
    pub const fn abs_diff_q4(self, other: Self) -> Option<u64> {
        if self.is_indefinite() || other.is_indefinite() {
            None
        } else {
            Some(self.0.abs_diff(other.0))
        }
    }

    /// Saturating addition of two definite `QuantizedPx` values; returns `INDEFINITE`
    /// if either operand is indefinite.
    #[inline]
    pub fn saturating_add(self, other: Self) -> Self {
        if self.is_indefinite() || other.is_indefinite() {
            return Self::INDEFINITE;
        }
        let max_q4 = (MAX_LAYOUT_COORD_PX * Q4_SCALE) as i64;
        let min_q4 = (MIN_LAYOUT_COORD_PX * Q4_SCALE) as i64;
        Self(self.0.saturating_add(other.0).clamp(min_q4, max_q4))
    }

    /// Saturating subtraction (`self - other`); returns `INDEFINITE` if either is indefinite.
    #[inline]
    pub fn saturating_sub(self, other: Self) -> Self {
        if self.is_indefinite() || other.is_indefinite() {
            return Self::INDEFINITE;
        }
        let max_q4 = (MAX_LAYOUT_COORD_PX * Q4_SCALE) as i64;
        let min_q4 = (MIN_LAYOUT_COORD_PX * Q4_SCALE) as i64;
        Self(self.0.saturating_sub(other.0).clamp(min_q4, max_q4))
    }
}

impl Default for QuantizedPx {
    fn default() -> Self {
        Self::INDEFINITE
    }
}

impl fmt::Display for QuantizedPx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_indefinite() {
            write!(f, "auto")
        } else {
            write!(f, "{:.4}px", self.to_f64_or_zero())
        }
    }
}

/// Sanitizes a raw `f32` measurement into a finite, clamped CSS pixel value.
#[inline]
fn sanitize_px(v: f32) -> f32 {
    if !v.is_finite() {
        0.0
    } else {
        (f64::from(v).clamp(MIN_LAYOUT_COORD_PX, MAX_LAYOUT_COORD_PX)) as f32
    }
}

/// Sanitizes a non-negative size (`width` / `height` / `padding` / `border`).
#[inline]
fn sanitize_non_negative_px(v: f32) -> f32 {
    if !v.is_finite() || v < 0.0 {
        0.0
    } else {
        (f64::from(v).min(MAX_LAYOUT_COORD_PX)) as f32
    }
}

/// Compact, hashable representation of `(WritingMode, InlineDirection)` for cache keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct WritingModeKey {
    /// Packed writing-mode discriminant (0..=4).
    pub mode: u8,
    /// Packed inline direction (`0 = Ltr`, `1 = Rtl`).
    pub direction: u8,
}

impl WritingModeKey {
    /// Standard horizontal top-to-bottom, left-to-right writing mode.
    pub const HORIZONTAL_LTR: Self = Self {
        mode: 0,
        direction: 0,
    };

    /// Horizontal top-to-bottom, right-to-left writing mode.
    pub const HORIZONTAL_RTL: Self = Self {
        mode: 0,
        direction: 1,
    };

    /// Vertical right-to-left, top-to-bottom inline direction.
    pub const VERTICAL_RL_LTR: Self = Self {
        mode: 1,
        direction: 0,
    };

    /// Vertical left-to-right, top-to-bottom inline direction.
    pub const VERTICAL_LR_LTR: Self = Self {
        mode: 2,
        direction: 0,
    };

    /// Constructs a `WritingModeKey` from [`WritingMode`] and [`InlineDirection`].
    #[inline]
    pub const fn from_parts(wm: WritingMode, dir: InlineDirection) -> Self {
        let mode = match wm {
            WritingMode::HorizontalTb => 0,
            WritingMode::VerticalRl => 1,
            WritingMode::VerticalLr => 2,
            WritingMode::SidewaysRl => 3,
            WritingMode::SidewaysLr => 4,
        };
        let direction = match dir {
            InlineDirection::Ltr => 0,
            InlineDirection::Rtl => 1,
        };
        Self { mode, direction }
    }

    /// Converts back to [`WritingMode`].
    #[inline]
    pub const fn writing_mode(self) -> WritingMode {
        match self.mode {
            1 => WritingMode::VerticalRl,
            2 => WritingMode::VerticalLr,
            3 => WritingMode::SidewaysRl,
            4 => WritingMode::SidewaysLr,
            _ => WritingMode::HorizontalTb,
        }
    }

    /// Converts back to [`InlineDirection`].
    #[inline]
    pub const fn inline_direction(self) -> InlineDirection {
        if self.direction == 1 {
            InlineDirection::Rtl
        } else {
            InlineDirection::Ltr
        }
    }

    /// Returns `true` when this writing mode is vertical (inline axis is physical Y).
    #[inline]
    pub const fn is_vertical(self) -> bool {
        self.mode != 0
    }
}

/// Compact fingerprint of active float exclusions entering a formatting context.
///
/// Two layout passes with identical `FloatExclusionSignature` experience the exact
/// same left/right float intrusions and clearance floor, making cached layout results
/// valid for reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FloatExclusionSignature {
    /// Total intruding left-float width at the current block offset (Q4).
    pub left_intrusion_q4: QuantizedPx,
    /// Total intruding right-float width at the current block offset (Q4).
    pub right_intrusion_q4: QuantizedPx,
    /// Lowest active float block-end clearance offset relative to the box (Q4).
    pub clearance_offset_q4: QuantizedPx,
    /// Number of active overlapping floats.
    pub active_float_count: u16,
    /// FNV-1a digest of individual float rectangles when `active_float_count > 0`.
    pub shape_hash: u64,
}

impl FloatExclusionSignature {
    /// Signature representing an empty float exclusion space (no active floats).
    pub const EMPTY: Self = Self {
        left_intrusion_q4: QuantizedPx::ZERO,
        right_intrusion_q4: QuantizedPx::ZERO,
        clearance_offset_q4: QuantizedPx::ZERO,
        active_float_count: 0,
        shape_hash: 0,
    };

    /// Returns `true` when there are no active intruding floats.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.active_float_count == 0
    }

    /// Constructs a signature from a slice of `(is_left, inline_extent, block_end_offset)`
    /// active float descriptors.
    pub fn from_active_floats(floats: &[(bool, f32, f32)]) -> Self {
        if floats.is_empty() {
            return Self::EMPTY;
        }
        let mut left_max: f64 = 0.0;
        let mut right_max: f64 = 0.0;
        let mut max_clear: f64 = 0.0;
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &(is_left, inline_ext, block_end) in floats {
            let ext = f64::from(sanitize_non_negative_px(inline_ext));
            let bend = f64::from(sanitize_non_negative_px(block_end));
            if is_left {
                if ext > left_max {
                    left_max = ext;
                }
            } else if ext > right_max {
                right_max = ext;
            }
            if bend > max_clear {
                max_clear = bend;
            }
            let q_ext = QuantizedPx::from_f64(ext).0 as u64;
            let q_end = QuantizedPx::from_f64(bend).0 as u64;
            let side_tag: u64 = if is_left { 0x1 } else { 0x2 };
            hash ^= side_tag;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
            hash ^= q_ext;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
            hash ^= q_end;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        Self {
            left_intrusion_q4: QuantizedPx::from_f64(left_max),
            right_intrusion_q4: QuantizedPx::from_f64(right_max),
            clearance_offset_q4: QuantizedPx::from_f64(max_clear),
            active_float_count: floats.len().min(u16::MAX as usize) as u16,
            shape_hash: hash,
        }
    }
}

// ============================================================================
// CSS Containment Flags & Node Style Model
// ============================================================================

/// CSS Containment Level 2 (`contain`) bitflags.
///
/// Supports atomic flags (`layout`, `size`, `inline-size`, `paint`, `style`) and the
/// standard shorthands `content` (`layout | paint | style`) and `strict`
/// (`size | layout | paint | style`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ContainmentFlags(u8);

impl ContainmentFlags {
    /// No containment (`contain: none`).
    pub const NONE: Self = Self(0);
    /// `contain: layout` — internal layout is isolated from the outside.
    pub const LAYOUT: Self = Self(1 << 0);
    /// `contain: size` — element can be sized without examining descendants.
    pub const SIZE: Self = Self(1 << 1);
    /// `contain: inline-size` — inline-axis size is independent of descendants.
    pub const INLINE_SIZE: Self = Self(1 << 2);
    /// `contain: paint` — descendants do not display outside this box's bounds.
    pub const PAINT: Self = Self(1 << 3);
    /// `contain: style` — counters/quotes do not escape this subtree.
    pub const STYLE: Self = Self(1 << 4);

    /// `contain: content` shorthand (`layout | paint | style`).
    pub const CONTENT: Self = Self(Self::LAYOUT.0 | Self::PAINT.0 | Self::STYLE.0);

    /// `contain: strict` shorthand (`size | layout | paint | style`).
    pub const STRICT: Self =
        Self(Self::SIZE.0 | Self::LAYOUT.0 | Self::PAINT.0 | Self::STYLE.0);

    /// Returns the raw bitmask.
    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Returns `true` when no containment flags are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when all bits in `other` are set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` when any bit in `other` is set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Returns `true` if `contain: layout` is active (including `content` / `strict`).
    #[inline]
    pub const fn has_layout(self) -> bool {
        self.contains(Self::LAYOUT)
    }

    /// Returns `true` if full 2D `contain: size` is active (including `strict`).
    #[inline]
    pub const fn has_size(self) -> bool {
        self.contains(Self::SIZE)
    }

    /// Returns `true` if inline-axis size containment is active (`size` or `inline-size`).
    #[inline]
    pub const fn has_inline_size(self) -> bool {
        self.contains(Self::SIZE) || self.contains(Self::INLINE_SIZE)
    }

    /// Returns `true` if `contain: paint` is active.
    #[inline]
    pub const fn has_paint(self) -> bool {
        self.contains(Self::PAINT)
    }

    /// Returns `true` if `contain: style` is active.
    #[inline]
    pub const fn has_style(self) -> bool {
        self.contains(Self::STYLE)
    }

    /// Parses a CSS `contain` property value (e.g. `"strict"`, `"content"`, `"layout size"`,
    /// `"inline-size paint"`, `"none"`).
    pub fn parse_css(value: &str) -> Self {
        let trimmed = value.trim().to_ascii_lowercase();
        if trimmed.is_empty() || trimmed == "none" {
            return Self::NONE;
        }
        if trimmed == "strict" {
            return Self::STRICT;
        }
        if trimmed == "content" {
            return Self::CONTENT;
        }
        let mut flags = Self::NONE;
        for token in trimmed.split_whitespace() {
            match token {
                "layout" => flags |= Self::LAYOUT,
                "size" => flags |= Self::SIZE,
                "inline-size" => flags |= Self::INLINE_SIZE,
                "paint" => flags |= Self::PAINT,
                "style" => flags |= Self::STYLE,
                "strict" => flags |= Self::STRICT,
                "content" => flags |= Self::CONTENT,
                _ => {}
            }
        }
        flags
    }
}

impl BitOr for ContainmentFlags {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for ContainmentFlags {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for ContainmentFlags {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for ContainmentFlags {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl fmt::Display for ContainmentFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return write!(f, "none");
        }
        if *self == Self::STRICT {
            return write!(f, "strict");
        }
        if *self == Self::CONTENT {
            return write!(f, "content");
        }
        let mut first = true;
        let parts = [
            (Self::SIZE, "size"),
            (Self::INLINE_SIZE, "inline-size"),
            (Self::LAYOUT, "layout"),
            (Self::STYLE, "style"),
            (Self::PAINT, "paint"),
        ];
        for (flag, name) in parts {
            if self.contains(flag) {
                if !first {
                    write!(f, " ")?;
                }
                write!(f, "{name}")?;
                first = false;
            }
        }
        Ok(())
    }
}

/// CSS `box-sizing` model for a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BoxSizingMode {
    #[default]
    ContentBox,
    BorderBox,
}

/// CSS length specification relevant to incremental sizing and boundary detection.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SizeSpec {
    /// `auto` (content- or container-dependent).
    #[default]
    Auto,
    /// Definite pixel length (e.g., `240px`).
    Px(f32),
    /// Percentage of the containing block (e.g., `50%`).
    Percent(f32),
    /// Intrinsic `min-content` keyword.
    MinContent,
    /// Intrinsic `max-content` keyword.
    MaxContent,
}

impl SizeSpec {
    /// Converts a [`nirvana_style::values::Length`] to [`SizeSpec`].
    pub fn from_style_length(len: Length) -> Self {
        match len {
            Length::Auto => Self::Auto,
            Length::Px(px) => Self::Px(sanitize_non_negative_px(px)),
            Length::Percent(pct) => {
                if pct.is_finite() {
                    Self::Percent(pct)
                } else {
                    Self::Auto
                }
            }
            Length::Calc(calc) => {
                let is_pure_px = (0..(calc.len as usize).min(3))
                    .all(|i| calc.args[i].1.abs() < 1.0e-6);
                if is_pure_px {
                    Self::Px(sanitize_non_negative_px(calc.resolve(0.0)))
                } else {
                    Self::Percent(calc.args[0].1)
                }
            }
        }
    }

    /// Returns `true` when this length is a fixed, parent-independent pixel value.
    #[inline]
    pub const fn is_fixed_px(self) -> bool {
        matches!(self, Self::Px(_))
    }

    /// Returns `true` when this length depends on the containing block's percentage basis.
    #[inline]
    pub const fn is_percentage(self) -> bool {
        matches!(self, Self::Percent(_))
    }

    /// Resolves the length against an optional containing-block percentage basis.
    #[inline]
    pub fn resolve(self, percentage_basis: Option<f32>) -> Option<f32> {
        match self {
            Self::Px(px) => Some(sanitize_non_negative_px(px)),
            Self::Percent(pct) => {
                percentage_basis.map(|b| sanitize_non_negative_px(b * pct / 100.0))
            }
            Self::Auto | Self::MinContent | Self::MaxContent => None,
        }
    }
}

/// Out-of-flow or relative inset offsets (`top`, `right`, `bottom`, `left`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PositionedOffsets {
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub left: Option<f32>,
}

impl PositionedOffsets {
    /// Creates offsets with explicit `top` and `left` pixel coordinates.
    #[inline]
    pub const fn top_left(top: f32, left: f32) -> Self {
        Self {
            top: Some(top),
            right: None,
            bottom: None,
            left: Some(left),
        }
    }

    /// Returns `true` if any inset is specified.
    #[inline]
    pub const fn has_any(self) -> bool {
        self.top.is_some()
            || self.right.is_some()
            || self.bottom.is_some()
            || self.left.is_some()
    }
}

/// Flex direction for incremental flex layout passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FlexAxis {
    #[default]
    Row,
    Column,
}

/// Complete layout-relevant style descriptor for a node in [`IncrementalLayoutTree`].
#[derive(Debug, Clone, PartialEq)]
pub struct IncrementalNodeStyle {
    pub display: Display,
    pub position: Position,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub containment: ContainmentFlags,
    pub writing_mode: WritingModeKey,
    pub box_sizing: BoxSizingMode,
    pub width: SizeSpec,
    pub height: SizeSpec,
    pub min_width: SizeSpec,
    pub max_width: SizeSpec,
    pub min_height: SizeSpec,
    pub max_height: SizeSpec,
    pub padding: EdgeSizes,
    pub border: EdgeSizes,
    pub margin: EdgeSizes,
    pub offsets: PositionedOffsets,
    pub font_size: f32,
    pub line_height: f32,
    pub gap_inline: f32,
    pub gap_block: f32,
    pub flex_axis: FlexAxis,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub grid_columns: u16,
    pub is_float_left: bool,
    pub is_float_right: bool,
    pub clears_floats: bool,
    pub is_replaced: bool,
    pub is_text: bool,
    pub shrink_to_fit: bool,
    pub has_transform: bool,
    pub z_index: i32,
}

impl Default for IncrementalNodeStyle {
    fn default() -> Self {
        Self {
            display: Display::Block,
            position: Position::Static,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            containment: ContainmentFlags::NONE,
            writing_mode: WritingModeKey::HORIZONTAL_LTR,
            box_sizing: BoxSizingMode::ContentBox,
            width: SizeSpec::Auto,
            height: SizeSpec::Auto,
            min_width: SizeSpec::Auto,
            max_width: SizeSpec::Auto,
            min_height: SizeSpec::Auto,
            max_height: SizeSpec::Auto,
            padding: EdgeSizes::default(),
            border: EdgeSizes::default(),
            margin: EdgeSizes::default(),
            offsets: PositionedOffsets::default(),
            font_size: DEFAULT_FONT_SIZE_PX,
            line_height: DEFAULT_FONT_SIZE_PX * DEFAULT_LINE_HEIGHT_RATIO,
            gap_inline: 0.0,
            gap_block: 0.0,
            flex_axis: FlexAxis::Row,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            grid_columns: 0,
            is_float_left: false,
            is_float_right: false,
            clears_floats: false,
            is_replaced: false,
            is_text: false,
            shrink_to_fit: false,
            has_transform: false,
            z_index: 0,
        }
    }
}

impl IncrementalNodeStyle {
    /// Creates a standard block container style with `width: auto; height: auto`.
    pub fn block() -> Self {
        Self::default()
    }

    /// Creates a fixed-size block container style (`width: w px; height: h px`).
    pub fn fixed_block(width: f32, height: f32) -> Self {
        Self {
            width: SizeSpec::Px(sanitize_non_negative_px(width)),
            height: SizeSpec::Px(sanitize_non_negative_px(height)),
            ..Self::default()
        }
    }

    /// Creates a `contain: strict` container with fixed dimensions.
    pub fn strict_container(width: f32, height: f32) -> Self {
        Self {
            containment: ContainmentFlags::STRICT,
            overflow_x: Overflow::Clip,
            overflow_y: Overflow::Clip,
            ..Self::fixed_block(width, height)
        }
    }

    /// Creates a `contain: content` container with optional fixed dimensions.
    pub fn content_container(width: Option<f32>, height: Option<f32>) -> Self {
        Self {
            containment: ContainmentFlags::CONTENT,
            width: width.map_or(SizeSpec::Auto, |w| SizeSpec::Px(sanitize_non_negative_px(w))),
            height: height.map_or(SizeSpec::Auto, |h| SizeSpec::Px(sanitize_non_negative_px(h))),
            ..Self::default()
        }
    }

    /// Creates a fixed-size `overflow: hidden` container (classic relayout boundary).
    pub fn fixed_overflow_hidden(width: f32, height: f32) -> Self {
        Self {
            overflow_x: Overflow::Hidden,
            overflow_y: Overflow::Hidden,
            ..Self::fixed_block(width, height)
        }
    }

    /// Creates an absolutely positioned box with explicit `top`, `left`, `width`, `height`.
    pub fn absolute_box(top: f32, left: f32, width: f32, height: f32) -> Self {
        Self {
            position: Position::Absolute,
            offsets: PositionedOffsets::top_left(top, left),
            ..Self::fixed_block(width, height)
        }
    }

    /// Creates a text leaf node style with a given font size.
    pub fn text(font_size: f32) -> Self {
        let fs = sanitize_non_negative_px(font_size).max(1.0);
        Self {
            display: Display::Inline,
            font_size: fs,
            line_height: fs * DEFAULT_LINE_HEIGHT_RATIO,
            is_text: true,
            ..Self::default()
        }
    }

    /// Converts a [`ComputedValues`] from `nirvana_style` into an [`IncrementalNodeStyle`].
    pub fn from_computed_values(
        cv: &ComputedValues,
        wm: WritingMode,
        dir: InlineDirection,
        extra_containment: ContainmentFlags,
    ) -> Self {
        let mut containment = extra_containment;
        if cv.contain_paint {
            containment |= ContainmentFlags::PAINT;
        }
        let resolve_edge = |l: Length| match l {
            Length::Px(px) => sanitize_non_negative_px(px),
            _ => 0.0,
        };
        let resolve_margin = |l: Length| match l {
            Length::Px(px) => sanitize_px(px),
            _ => 0.0,
        };
        let fs = sanitize_non_negative_px(cv.font_size).max(1.0);
        Self {
            display: cv.display,
            position: cv.position,
            overflow_x: cv.overflow_x,
            overflow_y: cv.overflow_y,
            containment,
            writing_mode: WritingModeKey::from_parts(wm, dir),
            box_sizing: BoxSizingMode::ContentBox,
            width: SizeSpec::from_style_length(cv.width),
            height: SizeSpec::from_style_length(cv.height),
            min_width: SizeSpec::from_style_length(cv.min_width),
            max_width: SizeSpec::from_style_length(cv.max_width),
            min_height: SizeSpec::from_style_length(cv.min_height),
            max_height: SizeSpec::from_style_length(cv.max_height),
            padding: EdgeSizes::new(
                resolve_edge(cv.padding_top),
                resolve_edge(cv.padding_right),
                resolve_edge(cv.padding_bottom),
                resolve_edge(cv.padding_left),
            ),
            border: EdgeSizes::new(
                sanitize_non_negative_px(cv.border_top_width),
                sanitize_non_negative_px(cv.border_right_width),
                sanitize_non_negative_px(cv.border_bottom_width),
                sanitize_non_negative_px(cv.border_left_width),
            ),
            margin: EdgeSizes::new(
                resolve_margin(cv.margin_top),
                resolve_margin(cv.margin_right),
                resolve_margin(cv.margin_bottom),
                resolve_margin(cv.margin_left),
            ),
            offsets: PositionedOffsets {
                top: match cv.top {
                    Length::Px(v) => Some(sanitize_px(v)),
                    _ => None,
                },
                right: match cv.right {
                    Length::Px(v) => Some(sanitize_px(v)),
                    _ => None,
                },
                bottom: match cv.bottom {
                    Length::Px(v) => Some(sanitize_px(v)),
                    _ => None,
                },
                left: match cv.left {
                    Length::Px(v) => Some(sanitize_px(v)),
                    _ => None,
                },
            },
            font_size: fs,
            line_height: fs * DEFAULT_LINE_HEIGHT_RATIO,
            gap_inline: 0.0,
            gap_block: 0.0,
            flex_axis: FlexAxis::Row,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            grid_columns: 0,
            is_float_left: false,
            is_float_right: false,
            clears_floats: false,
            is_replaced: false,
            is_text: false,
            shrink_to_fit: false,
            has_transform: !cv.transform_ops.is_empty(),
            z_index: cv.z_index.unwrap_or(0),
        }
    }

    /// Returns `true` when this node is out of normal flow (`absolute` or `fixed`).
    #[inline]
    pub const fn is_out_of_flow(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed)
    }

    /// Returns `true` when this node establishes a containing block for positioned descendants.
    #[inline]
    pub const fn is_positioned_containing_block(&self) -> bool {
        !matches!(self.position, Position::Static)
            || self.containment.has_layout()
            || self.containment.has_paint()
            || self.has_transform
    }

    /// Returns `true` when this node establishes an independent Block Formatting Context.
    #[inline]
    pub const fn establishes_bfc(&self) -> bool {
        self.containment.has_layout()
            || self.containment.has_paint()
            || !matches!(self.overflow_x, Overflow::Visible)
            || !matches!(self.overflow_y, Overflow::Visible)
            || self.is_out_of_flow()
            || self.is_float_left
            || self.is_float_right
            || matches!(
                self.display,
                Display::InlineBlock
                    | Display::Flex
                    | Display::InlineFlex
                    | Display::Grid
                    | Display::InlineGrid
                    | Display::TableCell
            )
    }

    /// Returns `true` when this node is floated left or right.
    #[inline]
    pub const fn is_float(&self) -> bool {
        self.is_float_left || self.is_float_right
    }

    /// Horizontal padding + border sum.
    #[inline]
    pub fn horizontal_chrome(&self) -> f32 {
        self.padding.left + self.padding.right + self.border.left + self.border.right
    }

    /// Vertical padding + border sum.
    #[inline]
    pub fn vertical_chrome(&self) -> f32 {
        self.padding.top + self.padding.bottom + self.border.top + self.border.bottom
    }

    /// Horizontal margin sum.
    #[inline]
    pub fn horizontal_margin(&self) -> f32 {
        self.margin.left + self.margin.right
    }

    /// Vertical margin sum.
    #[inline]
    pub fn vertical_margin(&self) -> f32 {
        self.margin.top + self.margin.bottom
    }

    /// Diffs two styles to determine whether *only* out-of-flow positioned offsets
    /// changed (enabling the positioned-only fast path).
    pub fn is_positioned_offset_only_diff(&self, other: &Self) -> bool {
        if !self.is_out_of_flow() || self.position != other.position {
            return false;
        }
        if self.offsets == other.offsets {
            return false;
        }
        // Check that all non-offset layout properties are identical.
        self.display == other.display
            && self.overflow_x == other.overflow_x
            && self.overflow_y == other.overflow_y
            && self.containment == other.containment
            && self.writing_mode == other.writing_mode
            && self.box_sizing == other.box_sizing
            && self.width == other.width
            && self.height == other.height
            && self.min_width == other.min_width
            && self.max_width == other.max_width
            && self.min_height == other.min_height
            && self.max_height == other.max_height
            && self.padding == other.padding
            && self.border == other.border
            && self.margin == other.margin
            && (self.font_size - other.font_size).abs() < 1.0e-5
            && (self.line_height - other.line_height).abs() < 1.0e-5
            && (self.gap_inline - other.gap_inline).abs() < 1.0e-5
            && (self.gap_block - other.gap_block).abs() < 1.0e-5
            && self.flex_axis == other.flex_axis
            && (self.flex_grow - other.flex_grow).abs() < 1.0e-5
            && (self.flex_shrink - other.flex_shrink).abs() < 1.0e-5
            && self.grid_columns == other.grid_columns
            && self.is_float_left == other.is_float_left
            && self.is_float_right == other.is_float_right
            && self.clears_floats == other.clears_floats
            && self.is_replaced == other.is_replaced
            && self.is_text == other.is_text
            && self.shrink_to_fit == other.shrink_to_fit
    }

    /// Returns `true` if intrinsic min/max sizing could differ between `self` and `other`.
    pub fn affects_intrinsic_sizes(&self, other: &Self) -> bool {
        self.display != other.display
            || self.writing_mode != other.writing_mode
            || self.box_sizing != other.box_sizing
            || self.width != other.width
            || self.min_width != other.min_width
            || self.max_width != other.max_width
            || self.padding != other.padding
            || self.border != other.border
            || self.margin != other.margin
            || (self.font_size - other.font_size).abs() >= 1.0e-5
            || (self.gap_inline - other.gap_inline).abs() >= 1.0e-5
            || self.flex_axis != other.flex_axis
            || self.grid_columns != other.grid_columns
            || self.containment.has_size() != other.containment.has_size()
            || self.containment.has_inline_size() != other.containment.has_inline_size()
            || self.is_replaced != other.is_replaced
            || self.is_text != other.is_text
    }

    /// Returns `true` if boundary eligibility properties changed between `self` and `other`.
    pub fn affects_boundary_eligibility(&self, other: &Self) -> bool {
        self.display != other.display
            || self.position != other.position
            || self.overflow_x != other.overflow_x
            || self.overflow_y != other.overflow_y
            || self.containment != other.containment
            || self.width != other.width
            || self.height != other.height
            || self.min_width != other.min_width
            || self.max_width != other.max_width
            || self.min_height != other.min_height
            || self.max_height != other.max_height
            || self.is_float_left != other.is_float_left
            || self.is_float_right != other.is_float_right
            || self.is_text != other.is_text
    }
}

// ============================================================================
// Computed Box Geometry & Incremental Layout Tree
// ============================================================================

/// Computed box-model geometry produced for a node by a layout pass.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ComputedBoxGeometry {
    /// Content box origin X in document coordinates.
    pub content_x: f32,
    /// Content box origin Y in document coordinates.
    pub content_y: f32,
    /// Content box width in CSS pixels.
    pub content_width: f32,
    /// Content box height in CSS pixels.
    pub content_height: f32,
    /// Resolved padding edges.
    pub padding: EdgeSizes,
    /// Resolved border edges.
    pub border: EdgeSizes,
    /// Resolved margin edges.
    pub margin: EdgeSizes,
    /// Scrollable/visual overflow width beyond the padding box.
    pub overflow_width: f32,
    /// Scrollable/visual overflow height beyond the padding box.
    pub overflow_height: f32,
    /// Synthesized first baseline offset from border-box top.
    pub baseline: f32,
}

impl ComputedBoxGeometry {
    /// Converts to `nirvana_layout::Dimensions`.
    #[inline]
    pub fn to_dimensions(&self) -> Dimensions {
        Dimensions {
            content: Rect::new(
                self.content_x,
                self.content_y,
                self.content_width,
                self.content_height,
            ),
            padding: self.padding,
            border: self.border,
            margin: self.margin,
        }
    }

    /// Returns the border-box origin `(x, y)`.
    #[inline]
    pub fn border_origin(&self) -> (f32, f32) {
        (
            self.content_x - self.padding.left - self.border.left,
            self.content_y - self.padding.top - self.border.top,
        )
    }

    /// Returns the border-box `(width, height)`.
    #[inline]
    pub fn border_size(&self) -> (f32, f32) {
        (
            self.content_width
                + self.padding.left
                + self.padding.right
                + self.border.left
                + self.border.right,
            self.content_height
                + self.padding.top
                + self.padding.bottom
                + self.border.top
                + self.border.bottom,
        )
    }

    /// Returns the margin-box `(width, height)`.
    #[inline]
    pub fn margin_size(&self) -> (f32, f32) {
        let (bw, bh) = self.border_size();
        (
            bw + self.margin.left + self.margin.right,
            bh + self.margin.top + self.margin.bottom,
        )
    }

    /// Translates the box origin by `(dx, dy)` in place.
    #[inline]
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.content_x = sanitize_px(self.content_x + dx);
        self.content_y = sanitize_px(self.content_y + dy);
    }

    /// Returns `true` if all coordinate and size fields are finite.
    #[inline]
    pub fn is_all_finite(&self) -> bool {
        self.content_x.is_finite()
            && self.content_y.is_finite()
            && self.content_width.is_finite()
            && self.content_height.is_finite()
            && self.overflow_width.is_finite()
            && self.overflow_height.is_finite()
            && self.baseline.is_finite()
    }
}

/// A single node stored inside [`IncrementalLayoutTree`].
#[derive(Debug, Clone)]
pub struct IncrementalLayoutNode {
    pub id: LayoutNodeId,
    pub parent: Option<LayoutNodeId>,
    pub children: Vec<LayoutNodeId>,
    pub depth: u32,
    pub style: IncrementalNodeStyle,
    pub text_content: Option<String>,
    pub replaced_intrinsic: Option<(f32, f32)>,
    pub geometry: ComputedBoxGeometry,
    /// Total number of nodes in the subtree rooted at this node (inclusive, >= 1).
    pub subtree_size: u32,
    /// Layout generation at which this node was last laid out.
    pub last_layout_generation: LayoutGeneration,
    /// Whether this node is alive (not detached/removed).
    pub alive: bool,
}

impl IncrementalLayoutNode {
    /// Creates a new detached node with default geometry.
    pub fn new(id: LayoutNodeId, style: IncrementalNodeStyle) -> Self {
        Self {
            id,
            parent: None,
            children: Vec::new(),
            depth: 0,
            style,
            text_content: None,
            replaced_intrinsic: None,
            geometry: ComputedBoxGeometry::default(),
            subtree_size: 1,
            last_layout_generation: LayoutGeneration::NEVER,
            alive: true,
        }
    }
}

/// Arena-backed flat layout tree supporting stack-safe iterative traversal over
/// arbitrarily deep trees (50,000+ nodes).
#[derive(Debug, Clone, Default)]
pub struct IncrementalLayoutTree {
    nodes: Vec<IncrementalLayoutNode>,
    root: Option<LayoutNodeId>,
    alive_count: usize,
}

impl IncrementalLayoutTree {
    /// Creates an empty tree with no root.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a tree pre-allocated for `capacity` nodes and initializes its root node.
    pub fn with_root(root_style: IncrementalNodeStyle) -> (Self, LayoutNodeId) {
        let mut tree = Self::new();
        let root_id = tree.create_root(root_style);
        (tree, root_id)
    }

    /// Creates and sets the root node of the tree.
    pub fn create_root(&mut self, style: IncrementalNodeStyle) -> LayoutNodeId {
        let id = LayoutNodeId::new(self.nodes.len() as u32);
        let node = IncrementalLayoutNode::new(id, style);
        self.nodes.push(node);
        self.root = Some(id);
        self.alive_count += 1;
        id
    }

    /// Returns the root node identifier, if any.
    #[inline]
    pub const fn root(&self) -> Option<LayoutNodeId> {
        self.root
    }

    /// Returns total allocated slot count (including removed tombstones).
    #[inline]
    pub fn slot_count(&self) -> usize {
        self.nodes.len()
    }

    /// Returns the number of live nodes currently attached to the tree.
    #[inline]
    pub const fn len(&self) -> usize {
        self.alive_count
    }

    /// Returns `true` when there are no live nodes.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.alive_count == 0
    }

    /// Returns a shared reference to a node by ID.
    #[inline]
    pub fn get(&self, id: LayoutNodeId) -> Option<&IncrementalLayoutNode> {
        if !id.is_valid() {
            return None;
        }
        self.nodes.get(id.index()).filter(|n| n.alive)
    }

    /// Returns a mutable reference to a node by ID.
    #[inline]
    pub fn get_mut(&mut self, id: LayoutNodeId) -> Option<&mut IncrementalLayoutNode> {
        if !id.is_valid() {
            return None;
        }
        self.nodes.get_mut(id.index()).filter(|n| n.alive)
    }

    /// Appends a new child node under `parent_id`, updating ancestor `subtree_size` counts
    /// iteratively.
    pub fn append_child(
        &mut self,
        parent_id: LayoutNodeId,
        style: IncrementalNodeStyle,
        text_content: Option<String>,
    ) -> LayoutNodeId {
        let parent_depth = self
            .get(parent_id)
            .map(|p| p.depth)
            .unwrap_or(0);
        let id = LayoutNodeId::new(self.nodes.len() as u32);
        let mut node = IncrementalLayoutNode::new(id, style);
        node.parent = Some(parent_id);
        node.depth = parent_depth.saturating_add(1);
        node.text_content = text_content;
        self.nodes.push(node);
        self.alive_count += 1;

        if let Some(parent) = self.nodes.get_mut(parent_id.index()) {
            parent.children.push(id);
        }

        // Iteratively increment subtree_size along ancestor chain.
        let mut cursor = Some(parent_id);
        while let Some(anc) = cursor {
            if let Some(anc_node) = self.nodes.get_mut(anc.index()) {
                anc_node.subtree_size = anc_node.subtree_size.saturating_add(1);
                cursor = anc_node.parent;
            } else {
                break;
            }
        }
        id
    }

    /// Detaches and marks as dead the entire subtree rooted at `node_id` iteratively,
    /// returning the list of removed node IDs.
    pub fn remove_subtree(&mut self, node_id: LayoutNodeId) -> Vec<LayoutNodeId> {
        let Some(node) = self.get(node_id) else {
            return Vec::new();
        };
        let parent_opt = node.parent;
        let removed_count = node.subtree_size;

        // Unlink from parent.
        if let Some(parent_id) = parent_opt {
            if let Some(parent) = self.nodes.get_mut(parent_id.index()) {
                parent.children.retain(|&c| c != node_id);
            }
            let mut cursor = Some(parent_id);
            while let Some(anc) = cursor {
                if let Some(anc_node) = self.nodes.get_mut(anc.index()) {
                    anc_node.subtree_size = anc_node.subtree_size.saturating_sub(removed_count).max(1);
                    cursor = anc_node.parent;
                } else {
                    break;
                }
            }
        } else if self.root == Some(node_id) {
            self.root = None;
        }

        // Iteratively mark subtree dead.
        let mut removed = Vec::new();
        let mut stack = vec![node_id];
        while let Some(curr) = stack.pop() {
            if let Some(curr_node) = self.nodes.get_mut(curr.index()) {
                if !curr_node.alive {
                    continue;
                }
                curr_node.alive = false;
                curr_node.parent = None;
                self.alive_count = self.alive_count.saturating_sub(1);
                removed.push(curr);
                for &child in &curr_node.children {
                    stack.push(child);
                }
                curr_node.children.clear();
            }
        }
        removed
    }

    /// Returns all live node IDs in iterative pre-order starting from `start`.
    pub fn preorder_from(&self, start: LayoutNodeId) -> Vec<LayoutNodeId> {
        let mut result = Vec::new();
        if self.get(start).is_none() {
            return result;
        }
        let mut stack = vec![start];
        while let Some(curr) = stack.pop() {
            if let Some(node) = self.get(curr) {
                result.push(curr);
                for &child in node.children.iter().rev() {
                    stack.push(child);
                }
            }
        }
        result
    }

    /// Returns all live node IDs in iterative post-order (children before parent)
    /// starting from `start`.
    pub fn postorder_from(&self, start: LayoutNodeId) -> Vec<LayoutNodeId> {
        let mut result = Vec::new();
        if self.get(start).is_none() {
            return result;
        }
        let mut stack = vec![(start, false)];
        while let Some((curr, visited)) = stack.pop() {
            if visited {
                result.push(curr);
            } else if let Some(node) = self.get(curr) {
                stack.push((curr, true));
                for &child in node.children.iter().rev() {
                    stack.push((child, false));
                }
            }
        }
        result
    }

    /// Collects the ancestor chain from `start` up to the root (excluding `start`).
    pub fn ancestors_of(&self, start: LayoutNodeId) -> Vec<LayoutNodeId> {
        let mut out = Vec::new();
        let mut cursor = self.get(start).and_then(|n| n.parent);
        let mut guard = 0usize;
        while let Some(anc) = cursor {
            if guard > self.nodes.len() {
                break;
            }
            guard += 1;
            out.push(anc);
            cursor = self.get(anc).and_then(|n| n.parent);
        }
        out
    }

    /// Builds an [`IncrementalLayoutTree`] iteratively from a `nirvana_layout::LayoutBox` tree.
    pub fn from_layout_box(root_box: &LayoutBox) -> (Self, LayoutNodeId) {
        fn style_from_box(b: &LayoutBox) -> IncrementalNodeStyle {
            let mut style = IncrementalNodeStyle {
                display: b.display_mode,
                position: b.position_mode,
                padding: b.dimensions.padding,
                border: b.dimensions.border,
                margin: b.dimensions.margin,
                is_float_left: b.is_float,
                is_replaced: b.intrinsic_size.is_some(),
                is_text: b.text_content.is_some(),
                shrink_to_fit: b.shrink_to_fit,
                ..IncrementalNodeStyle::default()
            };
            if let Some(w) = b.forced_width {
                style.width = SizeSpec::Px(sanitize_non_negative_px(w));
            }
            if let Some(h) = b.forced_height {
                style.height = SizeSpec::Px(sanitize_non_negative_px(h));
            }
            if matches!(b.box_type, BoxType::InlineNode(_)) && b.text_content.is_some() {
                style.is_text = true;
            }
            style
        }

        let mut tree = Self::new();
        let root_id = tree.create_root(style_from_box(root_box));
        if let Some(root_node) = tree.get_mut(root_id) {
            root_node.text_content = root_box.text_content.clone();
            root_node.replaced_intrinsic = root_box.intrinsic_size.map(|s| (s.width, s.height));
        }

        // Explicit stack for iterative conversion.
        let mut stack: Vec<(LayoutNodeId, &LayoutBox)> = vec![(root_id, root_box)];
        while let Some((parent_id, parent_box)) = stack.pop() {
            // Preserve child order by appending forward, then pushing onto stack in reverse.
            let mut child_pairs = Vec::with_capacity(parent_box.children.len());
            for child_box in &parent_box.children {
                let child_id = tree.append_child(
                    parent_id,
                    style_from_box(child_box),
                    child_box.text_content.clone(),
                );
                if let Some(cn) = tree.get_mut(child_id) {
                    cn.replaced_intrinsic = child_box.intrinsic_size.map(|s| (s.width, s.height));
                }
                child_pairs.push((child_id, child_box));
            }
            for pair in child_pairs.into_iter().rev() {
                stack.push(pair);
            }
        }
        (tree, root_id)
    }

    /// Recomputes `depth` and `subtree_size` across all live nodes iteratively.
    pub fn recompute_structural_metadata(&mut self) {
        let Some(root_id) = self.root else {
            return;
        };
        // Pre-order depth pass.
        let mut pre_stack = vec![(root_id, 0u32)];
        while let Some((id, depth)) = pre_stack.pop() {
            if let Some(node) = self.nodes.get_mut(id.index()) {
                if !node.alive {
                    continue;
                }
                node.depth = depth;
                let children = node.children.clone();
                for &child in children.iter().rev() {
                    pre_stack.push((child, depth.saturating_add(1)));
                }
            }
        }
        // Post-order subtree_size pass.
        let post = self.postorder_from(root_id);
        for id in post {
            let children = self
                .nodes
                .get(id.index())
                .map(|n| n.children.clone())
                .unwrap_or_default();
            let mut sum: u32 = 1;
            for child in children {
                if let Some(c) = self.nodes.get(child.index()) {
                    if c.alive {
                        sum = sum.saturating_add(c.subtree_size);
                    }
                }
            }
            if let Some(node) = self.nodes.get_mut(id.index()) {
                node.subtree_size = sum;
            }
        }
    }
}

// ============================================================================
// L-16 Part 1: Relayout Boundary Detection
// ============================================================================

/// Specific reason why a node qualifies as a relayout boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundaryReason {
    /// CSS `contain: strict` (`size | layout | paint | style`).
    StrictContainment,
    /// Explicit CSS `contain: layout size` (both layout and 2D size containment).
    LayoutAndSizeContainment,
    /// CSS `contain: content` (`layout | paint | style`) combined with fixed non-percentage
    /// inline and block dimensions.
    ContentContainmentWithDefiniteSize,
    /// CSS `contain: layout` combined with fixed non-percentage inline and block dimensions.
    LayoutContainmentWithDefiniteSize,
    /// Fixed pixel width and height with non-visible `overflow` (`hidden | scroll | auto | clip`)
    /// on both axes, establishing an independent formatting context.
    FixedSizeClippedContainer,
    /// Out-of-flow (`position: absolute | fixed`) box with fixed width & height and
    /// clipping/scrollable overflow on both axes.
    OutOfFlowDefiniteClipped,
}

/// Specific reason why a node does *not* qualify as a relayout boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundaryRejectReason {
    /// Document root is already the top-level layout root, not an inner boundary.
    IsDocumentRoot,
    /// Node is a text leaf (no subtree to isolate).
    IsTextNode,
    /// Node has `display: none` (not participating in layout).
    DisplayNone,
    /// Inline-level non-atomic boxes (`display: inline`) cannot isolate layout.
    IsInlineBox,
    /// Internal table parts (`table-row`, `table-cell`, etc.) depend on table column/row grid.
    IsTablePart,
    /// Inline size (`width` in horizontal-tb) is `auto`, intrinsic, or unspecified.
    IndefiniteInlineSize,
    /// Block size (`height` in horizontal-tb) is `auto`, intrinsic, or unspecified.
    IndefiniteBlockSize,
    /// Width or height is a percentage that could couple to an ancestor's size.
    PercentageDependsOnParent,
    /// `overflow` is `visible` on at least one axis and CSS layout containment is absent.
    OverflowVisible,
    /// `contain: content` or `contain: layout` without `contain: size` and without fixed
    /// dimensions allows descendants to affect the box's own outer size.
    AutoSizeWithoutSizeContainment,
    /// Floated elements participate in sibling float exclusion chains and cannot isolate.
    IsFloatedElement,
    /// Heuristic overflow boundaries are disabled in [`BoundaryConfig`].
    HeuristicsDisabled,
}

/// Result of evaluating a node for relayout boundary eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundaryEligibility {
    /// Node isolates inner layout mutations from propagating to its ancestors.
    Eligible(BoundaryReason),
    /// Node cannot isolate inner layout mutations for the given reason.
    Ineligible(BoundaryRejectReason),
}

impl BoundaryEligibility {
    /// Returns `true` when this node is a valid relayout boundary.
    #[inline]
    pub const fn is_boundary(self) -> bool {
        matches!(self, Self::Eligible(_))
    }

    /// Returns the qualifying [`BoundaryReason`] if eligible.
    #[inline]
    pub const fn reason(self) -> Option<BoundaryReason> {
        match self {
            Self::Eligible(r) => Some(r),
            Self::Ineligible(_) => None,
        }
    }

    /// Returns the [`BoundaryRejectReason`] if ineligible.
    #[inline]
    pub const fn reject_reason(self) -> Option<BoundaryRejectReason> {
        match self {
            Self::Eligible(_) => None,
            Self::Ineligible(r) => Some(r),
        }
    }

    /// Returns `true` when this boundary also isolates intrinsic size propagation
    /// (`contain: size`, `contain: strict`, or definite fixed dimensions).
    #[inline]
    pub const fn isolates_intrinsic_sizes(self) -> bool {
        matches!(
            self,
            Self::Eligible(
                BoundaryReason::StrictContainment
                    | BoundaryReason::LayoutAndSizeContainment
                    | BoundaryReason::ContentContainmentWithDefiniteSize
                    | BoundaryReason::LayoutContainmentWithDefiniteSize
                    | BoundaryReason::FixedSizeClippedContainer
                    | BoundaryReason::OutOfFlowDefiniteClipped
            )
        )
    }
}

/// Configuration controlling relayout boundary detection heuristics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundaryConfig {
    /// Enable WebKit/Blink-style heuristic detection for fixed-size `overflow: hidden|scroll|auto|clip`
    /// containers even when `contain` is not explicitly declared.
    pub enable_overflow_heuristics: bool,
    /// Allow out-of-flow (`absolute` / `fixed`) definite clipped boxes to act as boundaries.
    pub enable_out_of_flow_boundaries: bool,
    /// Allow `contain: layout` + fixed non-percentage width & height to act as a boundary.
    pub enable_layout_containment_with_fixed_size: bool,
    /// Reject boxes whose `min-width`/`max-width`/`min-height`/`max-height` are percentage-based.
    pub reject_percentage_min_max: bool,
}

impl Default for BoundaryConfig {
    fn default() -> Self {
        Self {
            enable_overflow_heuristics: true,
            enable_out_of_flow_boundaries: true,
            enable_layout_containment_with_fixed_size: true,
            reject_percentage_min_max: true,
        }
    }
}

/// Stateless classifier that evaluates whether a node in [`IncrementalLayoutTree`]
/// qualifies as a relayout boundary.
#[derive(Debug, Clone, Copy, Default)]
pub struct RelayoutBoundaryDetector {
    config: BoundaryConfig,
}

impl RelayoutBoundaryDetector {
    /// Creates a detector with default production configuration.
    #[inline]
    pub const fn new() -> Self {
        Self {
            config: BoundaryConfig {
                enable_overflow_heuristics: true,
                enable_out_of_flow_boundaries: true,
                enable_layout_containment_with_fixed_size: true,
                reject_percentage_min_max: true,
            },
        }
    }

    /// Creates a detector with custom [`BoundaryConfig`].
    #[inline]
    pub const fn with_config(config: BoundaryConfig) -> Self {
        Self { config }
    }

    /// Returns the active [`BoundaryConfig`].
    #[inline]
    pub const fn config(&self) -> BoundaryConfig {
        self.config
    }

    /// Evaluates a single [`IncrementalNodeStyle`] given whether it is the document root.
    pub fn evaluate_style(
        &self,
        style: &IncrementalNodeStyle,
        is_root: bool,
    ) -> BoundaryEligibility {
        if is_root {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::IsDocumentRoot);
        }
        if style.is_text {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::IsTextNode);
        }
        if matches!(style.display, Display::None | Display::Contents) {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::DisplayNone);
        }
        if matches!(style.display, Display::Inline) {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::IsInlineBox);
        }
        if matches!(
            style.display,
            Display::TableRow | Display::TableCell | Display::TableRowGroup
        ) {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::IsTablePart);
        }
        if style.is_float() {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::IsFloatedElement);
        }

        // 1. CSS `contain: strict` (`size | layout | paint | style`).
        if style.containment.contains(ContainmentFlags::STRICT) {
            return BoundaryEligibility::Eligible(BoundaryReason::StrictContainment);
        }

        // 2. Explicit `contain: layout size` (both axes isolated regardless of `width`/`height`).
        if style.containment.has_layout() && style.containment.has_size() {
            return BoundaryEligibility::Eligible(BoundaryReason::LayoutAndSizeContainment);
        }

        // Check whether width & height are fixed pixel dimensions (not auto, not percentage).
        let width_is_pct = style.width.is_percentage()
            || (self.config.reject_percentage_min_max
                && (style.min_width.is_percentage() || style.max_width.is_percentage()));
        let height_is_pct = style.height.is_percentage()
            || (self.config.reject_percentage_min_max
                && (style.min_height.is_percentage() || style.max_height.is_percentage()));

        if width_is_pct || height_is_pct {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::PercentageDependsOnParent);
        }

        let has_fixed_width = style.width.is_fixed_px();
        let has_fixed_height = style.height.is_fixed_px();

        // 3. CSS `contain: content` (`layout | paint | style`) with definite fixed dimensions.
        if style.containment.contains(ContainmentFlags::CONTENT) {
            if has_fixed_width && has_fixed_height {
                return BoundaryEligibility::Eligible(
                    BoundaryReason::ContentContainmentWithDefiniteSize,
                );
            }
            return BoundaryEligibility::Ineligible(
                BoundaryRejectReason::AutoSizeWithoutSizeContainment,
            );
        }

        // 4. CSS `contain: layout` with definite fixed dimensions.
        if style.containment.has_layout() {
            if self.config.enable_layout_containment_with_fixed_size
                && has_fixed_width
                && has_fixed_height
            {
                return BoundaryEligibility::Eligible(
                    BoundaryReason::LayoutContainmentWithDefiniteSize,
                );
            }
            return BoundaryEligibility::Ineligible(
                BoundaryRejectReason::AutoSizeWithoutSizeContainment,
            );
        }

        // 5. Heuristic fixed-size clipped/scrollable overflow containers.
        if !has_fixed_width {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::IndefiniteInlineSize);
        }
        if !has_fixed_height {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::IndefiniteBlockSize);
        }

        let clips_x = !matches!(style.overflow_x, Overflow::Visible);
        let clips_y = !matches!(style.overflow_y, Overflow::Visible);
        if !clips_x || !clips_y {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::OverflowVisible);
        }

        if style.is_out_of_flow() {
            if self.config.enable_out_of_flow_boundaries {
                return BoundaryEligibility::Eligible(BoundaryReason::OutOfFlowDefiniteClipped);
            }
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::HeuristicsDisabled);
        }

        if self.config.enable_overflow_heuristics {
            BoundaryEligibility::Eligible(BoundaryReason::FixedSizeClippedContainer)
        } else {
            BoundaryEligibility::Ineligible(BoundaryRejectReason::HeuristicsDisabled)
        }
    }

    /// Evaluates a node directly inside an [`IncrementalLayoutTree`].
    pub fn evaluate_node(
        &self,
        tree: &IncrementalLayoutTree,
        node_id: LayoutNodeId,
    ) -> BoundaryEligibility {
        let Some(node) = tree.get(node_id) else {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::DisplayNone);
        };
        let is_root = tree.root() == Some(node_id);
        self.evaluate_style(&node.style, is_root)
    }

    /// Convenience predicate returning `true` when `node_id` is a relayout boundary.
    #[inline]
    pub fn is_relayout_boundary(
        &self,
        tree: &IncrementalLayoutTree,
        node_id: LayoutNodeId,
    ) -> bool {
        self.evaluate_node(tree, node_id).is_boundary()
    }
}

/// Summary statistics for relayout boundaries across an [`IncrementalLayoutTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RelayoutBoundaryStats {
    pub total_evaluated: u32,
    pub total_boundaries: u32,
    pub strict_containment_count: u32,
    pub layout_and_size_count: u32,
    pub content_with_size_count: u32,
    pub layout_with_size_count: u32,
    pub fixed_overflow_count: u32,
    pub out_of_flow_clipped_count: u32,
    pub max_boundary_nesting_depth: u32,
}

/// Cached per-node relayout boundary classification table for an [`IncrementalLayoutTree`].
#[derive(Debug, Clone)]
pub struct BoundaryMap {
    detector: RelayoutBoundaryDetector,
    eligibility: Vec<BoundaryEligibility>,
    /// For each node, the nearest *strict* ancestor that is a relayout boundary (if any).
    nearest_boundary_ancestor: Vec<Option<LayoutNodeId>>,
    stats: RelayoutBoundaryStats,
}

impl BoundaryMap {
    /// Creates an empty `BoundaryMap` using the given detector.
    pub fn new(detector: RelayoutBoundaryDetector) -> Self {
        Self {
            detector,
            eligibility: Vec::new(),
            nearest_boundary_ancestor: Vec::new(),
            stats: RelayoutBoundaryStats::default(),
        }
    }

    /// Returns a reference to the underlying [`RelayoutBoundaryDetector`].
    #[inline]
    pub const fn detector(&self) -> &RelayoutBoundaryDetector {
        &self.detector
    }

    /// Returns the aggregate [`RelayoutBoundaryStats`] from the last full recompute.
    #[inline]
    pub const fn stats(&self) -> RelayoutBoundaryStats {
        self.stats
    }

    /// Ensures internal storage can index `slot_count` nodes.
    fn ensure_capacity(&mut self, slot_count: usize) {
        if self.eligibility.len() < slot_count {
            self.eligibility.resize(
                slot_count,
                BoundaryEligibility::Ineligible(BoundaryRejectReason::DisplayNone),
            );
            self.nearest_boundary_ancestor.resize(slot_count, None);
        }
    }

    /// Recomputes boundary eligibility and nearest-boundary ancestors across the entire
    /// tree iteratively (stack-safe).
    pub fn recompute_all(&mut self, tree: &IncrementalLayoutTree) {
        self.ensure_capacity(tree.slot_count());
        let mut stats = RelayoutBoundaryStats::default();

        let Some(root_id) = tree.root() else {
            self.stats = stats;
            return;
        };

        // Explicit stack: (node_id, enclosing_boundary_ancestor, boundary_nesting_depth)
        let mut stack: Vec<(LayoutNodeId, Option<LayoutNodeId>, u32)> =
            vec![(root_id, None, 0)];

        while let Some((node_id, enclosing_boundary, nesting)) = stack.pop() {
            let Some(node) = tree.get(node_id) else {
                continue;
            };
            let is_root = node_id == root_id;
            let elig = self.detector.evaluate_style(&node.style, is_root);
            self.eligibility[node_id.index()] = elig;
            self.nearest_boundary_ancestor[node_id.index()] = enclosing_boundary;

            stats.total_evaluated += 1;
            let (child_boundary, child_nesting) = match elig {
                BoundaryEligibility::Eligible(reason) => {
                    stats.total_boundaries += 1;
                    match reason {
                        BoundaryReason::StrictContainment => {
                            stats.strict_containment_count += 1;
                        }
                        BoundaryReason::LayoutAndSizeContainment => {
                            stats.layout_and_size_count += 1;
                        }
                        BoundaryReason::ContentContainmentWithDefiniteSize => {
                            stats.content_with_size_count += 1;
                        }
                        BoundaryReason::LayoutContainmentWithDefiniteSize => {
                            stats.layout_with_size_count += 1;
                        }
                        BoundaryReason::FixedSizeClippedContainer => {
                            stats.fixed_overflow_count += 1;
                        }
                        BoundaryReason::OutOfFlowDefiniteClipped => {
                            stats.out_of_flow_clipped_count += 1;
                        }
                    }
                    let next_nesting = nesting.saturating_add(1);
                    if next_nesting > stats.max_boundary_nesting_depth {
                        stats.max_boundary_nesting_depth = next_nesting;
                    }
                    (Some(node_id), next_nesting)
                }
                BoundaryEligibility::Ineligible(_) => (enclosing_boundary, nesting),
            };

            for &child in node.children.iter().rev() {
                stack.push((child, child_boundary, child_nesting));
            }
        }
        self.stats = stats;
    }

    /// Recomputes boundary status for `node_id` and updates `nearest_boundary_ancestor`
    /// for its descendants iteratively (stopping at nested boundaries).
    pub fn recompute_subtree(
        &mut self,
        tree: &IncrementalLayoutTree,
        node_id: LayoutNodeId,
    ) -> BoundaryEligibility {
        self.ensure_capacity(tree.slot_count());
        let Some(node) = tree.get(node_id) else {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::DisplayNone);
        };
        let is_root = tree.root() == Some(node_id);
        let parent_enclosing = node.parent.and_then(|p| {
            if self.is_boundary(p) {
                Some(p)
            } else {
                self.nearest_boundary_ancestor
                    .get(p.index())
                    .copied()
                    .flatten()
            }
        });
        let new_elig = self.detector.evaluate_style(&node.style, is_root);
        let old_was_boundary = self.is_boundary(node_id);
        self.eligibility[node_id.index()] = new_elig;
        self.nearest_boundary_ancestor[node_id.index()] = parent_enclosing;

        let new_is_boundary = new_elig.is_boundary();
        if old_was_boundary != new_is_boundary {
            let child_enclosing = if new_is_boundary {
                Some(node_id)
            } else {
                parent_enclosing
            };
            let mut stack: Vec<LayoutNodeId> = node.children.clone();
            while let Some(curr) = stack.pop() {
                let Some(cn) = tree.get(curr) else {
                    continue;
                };
                self.nearest_boundary_ancestor[curr.index()] = child_enclosing;
                // Do not overwrite descendants beneath a nested boundary.
                if !self.is_boundary(curr) {
                    for &ch in &cn.children {
                        stack.push(ch);
                    }
                }
            }
        }
        new_elig
    }

    /// Registers a newly inserted node without scanning the full tree.
    pub fn register_inserted_node(
        &mut self,
        tree: &IncrementalLayoutTree,
        node_id: LayoutNodeId,
    ) -> BoundaryEligibility {
        self.ensure_capacity(tree.slot_count());
        self.recompute_subtree(tree, node_id)
    }

    /// Returns the cached [`BoundaryEligibility`] for `node_id`.
    #[inline]
    pub fn eligibility(&self, node_id: LayoutNodeId) -> BoundaryEligibility {
        if !node_id.is_valid() {
            return BoundaryEligibility::Ineligible(BoundaryRejectReason::DisplayNone);
        }
        self.eligibility
            .get(node_id.index())
            .copied()
            .unwrap_or(BoundaryEligibility::Ineligible(
                BoundaryRejectReason::DisplayNone,
            ))
    }

    /// Returns `true` if `node_id` is currently classified as a relayout boundary.
    #[inline]
    pub fn is_boundary(&self, node_id: LayoutNodeId) -> bool {
        self.eligibility(node_id).is_boundary()
    }

    /// Returns the nearest strict ancestor of `node_id` that is a relayout boundary, if any.
    #[inline]
    pub fn nearest_boundary_ancestor(&self, node_id: LayoutNodeId) -> Option<LayoutNodeId> {
        if !node_id.is_valid() {
            return None;
        }
        self.nearest_boundary_ancestor
            .get(node_id.index())
            .copied()
            .flatten()
    }

    /// Lists all node IDs currently classified as relayout boundaries in the tree.
    pub fn list_boundaries(&self, tree: &IncrementalLayoutTree) -> Vec<LayoutNodeId> {
        let mut out = Vec::new();
        for (idx, &elig) in self.eligibility.iter().enumerate() {
            if elig.is_boundary() {
                let id = LayoutNodeId::new(idx as u32);
                if tree.get(id).is_some() {
                    out.push(id);
                }
            }
        }
        out
    }
}

// ============================================================================
// L-16 Part 2: Fine-Grained Dirty Flags & Iterative Propagation
// ============================================================================

/// Bitflags representing fine-grained layout dirtiness on a single node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LayoutDirtyFlags(u8);

impl LayoutDirtyFlags {
    /// Node and its subtree are completely clean.
    pub const NONE: Self = Self(0);
    /// Node's own box model, content, or sizing must be re-laid out.
    pub const NEEDS_SELF_LAYOUT: Self = Self(1 << 0);
    /// At least one descendant needs layout (ancestor propagation marker).
    pub const NEEDS_CHILD_LAYOUT: Self = Self(1 << 1);
    /// An out-of-flow (`absolute`/`fixed`) box or descendant needs positioned layout only.
    pub const NEEDS_POSITIONED_LAYOUT: Self = Self(1 << 2);
    /// Cached `min-content` / `max-content` intrinsic sizes must be recomputed.
    pub const NEEDS_INTRINSIC_RECALC: Self = Self(1 << 3);
    /// Only overflow/clip/offset geometry needs a simplified update (no full flow pass).
    pub const NEEDS_SIMPLIFIED_LAYOUT: Self = Self(1 << 4);
    /// Scrollable/visual overflow rectangles need recomputation.
    pub const NEEDS_OVERFLOW_RECALC: Self = Self(1 << 5);
    /// Entire subtree beneath this node must bypass the fragment cache and relayout.
    pub const NEEDS_SUBTREE_LAYOUT: Self = Self(1 << 6);

    /// Returns raw bitmask.
    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Returns `true` if no dirty bits are set.
    #[inline]
    pub const fn is_clean(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if all bits in `other` are set.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any bit in `other` is set.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Returns `true` if any layout work (full, child, positioned, or simplified) is pending.
    #[inline]
    pub const fn needs_any_layout(self) -> bool {
        self.0 != 0
    }

    /// Returns `true` when *only* positioned layout work is pending (eligible for fast path).
    #[inline]
    pub const fn is_positioned_only(self) -> bool {
        self.contains(Self::NEEDS_POSITIONED_LAYOUT)
            && !self.intersects(
                Self(
                    Self::NEEDS_SELF_LAYOUT.0
                        | Self::NEEDS_CHILD_LAYOUT.0
                        | Self::NEEDS_INTRINSIC_RECALC.0
                        | Self::NEEDS_SUBTREE_LAYOUT.0,
                ),
            )
    }

    /// Returns `true` when *only* simplified / overflow layout is pending.
    #[inline]
    pub const fn is_simplified_only(self) -> bool {
        self.intersects(Self(Self::NEEDS_SIMPLIFIED_LAYOUT.0 | Self::NEEDS_OVERFLOW_RECALC.0))
            && !self.intersects(
                Self(
                    Self::NEEDS_SELF_LAYOUT.0
                        | Self::NEEDS_CHILD_LAYOUT.0
                        | Self::NEEDS_POSITIONED_LAYOUT.0
                        | Self::NEEDS_INTRINSIC_RECALC.0
                        | Self::NEEDS_SUBTREE_LAYOUT.0,
                ),
            )
    }

    /// Returns `true` when full self or subtree layout is required.
    #[inline]
    pub const fn needs_full_self_layout(self) -> bool {
        self.intersects(Self(Self::NEEDS_SELF_LAYOUT.0 | Self::NEEDS_SUBTREE_LAYOUT.0))
    }

    /// Inserts bits from `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clears bits in `other`.
    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

impl BitOr for LayoutDirtyFlags {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for LayoutDirtyFlags {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for LayoutDirtyFlags {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for LayoutDirtyFlags {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl fmt::Display for LayoutDirtyFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_clean() {
            return write!(f, "CLEAN");
        }
        let mut first = true;
        let entries = [
            (Self::NEEDS_SELF_LAYOUT, "SELF"),
            (Self::NEEDS_CHILD_LAYOUT, "CHILD"),
            (Self::NEEDS_POSITIONED_LAYOUT, "POSITIONED"),
            (Self::NEEDS_INTRINSIC_RECALC, "INTRINSIC"),
            (Self::NEEDS_SIMPLIFIED_LAYOUT, "SIMPLIFIED"),
            (Self::NEEDS_OVERFLOW_RECALC, "OVERFLOW"),
            (Self::NEEDS_SUBTREE_LAYOUT, "SUBTREE"),
        ];
        for (flag, label) in entries {
            if self.contains(flag) {
                if !first {
                    write!(f, "|")?;
                }
                write!(f, "{label}")?;
                first = false;
            }
        }
        Ok(())
    }
}

/// High-level DOM or style mutation classification driving targeted dirty propagation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MutationKind {
    /// Text content of a text node changed (invalidates self + intrinsic sizes).
    TextChanged,
    /// Padding, border, or margin changed on a node.
    BoxModelChanged,
    /// Explicit `width`, `height`, `min-*`, or `max-*` changed on a node.
    SizeChanged,
    /// Only `top`/`right`/`bottom`/`left` changed on an `absolute` or `fixed` node.
    PositionedOffsetChanged,
    /// A child was inserted under this container.
    ChildInserted,
    /// A child was removed from this container.
    ChildRemoved,
    /// `display` mode changed (e.g., `block` <-> `flex` / `none`).
    DisplayChanged,
    /// Font size, family, or loaded webfont changed.
    FontChanged,
    /// `contain` or `overflow` changed (may change relayout boundary status).
    ContainmentOrOverflowChanged,
    /// `writing-mode` or `direction` changed (invalidates subtree constraint spaces).
    WritingModeChanged,
    /// Float or clear property changed.
    FloatChanged,
    /// Only overflow clipping/scroll offset changed (simplified layout eligible).
    OverflowOnlyChanged,
}

/// Telemetry returned by a single dirty-flag propagation operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyPropagationResult {
    /// The node where the mutation originated.
    pub origin: LayoutNodeId,
    /// The relayout boundary where upward propagation stopped, if any.
    pub stopped_at_boundary: Option<LayoutNodeId>,
    /// `true` if dirtiness propagated all the way to the document root.
    pub reached_root: bool,
    /// Total number of nodes whose dirty flags were modified.
    pub nodes_marked: u32,
    /// Number of ancestor hops performed iteratively.
    pub ancestors_traversed: u32,
    /// Number of ancestors marked with `NEEDS_INTRINSIC_RECALC`.
    pub intrinsic_ancestors_marked: u32,
    /// `true` if upward traversal terminated early because an ancestor already had the flags.
    pub early_terminated: bool,
    /// The top-most relayout root scheduled by this propagation (boundary or document root).
    pub scheduled_root: LayoutNodeId,
}

/// A minimal relayout root scheduled for execution by [`IncrementalLayoutEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduledRelayoutRoot {
    /// Root node of the subtree to lay out.
    pub root_id: LayoutNodeId,
    /// Tree depth of `root_id` (used to order outer roots before inner roots).
    pub depth: u32,
    /// `true` if this root is a relayout boundary (not the document root).
    pub is_boundary: bool,
    /// `true` if this root can run the positioned-only fast path.
    pub positioned_only: bool,
    /// `true` if this root can run the simplified overflow-only fast path.
    pub simplified_only: bool,
}

/// Per-node dirty-flag store and stack-safe iterative dirty-propagation manager.
#[derive(Debug, Clone, Default)]
pub struct LayoutDirtyTree {
    flags: Vec<LayoutDirtyFlags>,
    /// Candidate relayout roots accumulated since the last layout pass.
    scheduled_roots: Vec<LayoutNodeId>,
    /// Membership set for `O(1)` deduplication of `scheduled_roots`.
    scheduled_root_set: HashSet<LayoutNodeId>,
    /// Count of nodes currently having non-zero dirty flags.
    dirty_count: usize,
}

impl LayoutDirtyTree {
    /// Creates an empty `LayoutDirtyTree`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a `LayoutDirtyTree` pre-sized for `slot_count` nodes.
    pub fn with_capacity(slot_count: usize) -> Self {
        Self {
            flags: vec![LayoutDirtyFlags::NONE; slot_count],
            scheduled_roots: Vec::new(),
            scheduled_root_set: HashSet::new(),
            dirty_count: 0,
        }
    }

    /// Ensures the internal flag vector covers `slot_count` nodes.
    #[inline]
    pub fn ensure_capacity(&mut self, slot_count: usize) {
        if self.flags.len() < slot_count {
            self.flags.resize(slot_count, LayoutDirtyFlags::NONE);
        }
    }

    /// Returns the dirty flags currently set on `node_id`.
    #[inline]
    pub fn flags(&self, node_id: LayoutNodeId) -> LayoutDirtyFlags {
        if !node_id.is_valid() {
            return LayoutDirtyFlags::NONE;
        }
        self.flags
            .get(node_id.index())
            .copied()
            .unwrap_or(LayoutDirtyFlags::NONE)
    }

    /// Returns `true` if no nodes anywhere in the tree are dirty.
    #[inline]
    pub const fn is_clean(&self) -> bool {
        self.dirty_count == 0
    }

    /// Returns the number of nodes currently carrying at least one dirty flag.
    #[inline]
    pub const fn dirty_node_count(&self) -> usize {
        self.dirty_count
    }

    /// Returns the raw list of currently scheduled relayout roots (before pruning).
    #[inline]
    pub fn scheduled_roots_raw(&self) -> &[LayoutNodeId] {
        &self.scheduled_roots
    }

    /// Sets flags on a single node without propagating, updating `dirty_count`.
    /// Returns `true` if any *new* bit was added.
    #[inline]
    fn add_node_flags(&mut self, node_id: LayoutNodeId, added: LayoutDirtyFlags) -> bool {
        if !node_id.is_valid() || added.is_clean() {
            return false;
        }
        if node_id.index() >= self.flags.len() {
            self.flags.resize(node_id.index() + 1, LayoutDirtyFlags::NONE);
        }
        let slot = &mut self.flags[node_id.index()];
        let prev = *slot;
        slot.insert(added);
        if prev.is_clean() && !slot.is_clean() {
            self.dirty_count += 1;
        }
        *slot != prev
    }

    /// Records a candidate relayout root if not already scheduled.
    #[inline]
    fn record_scheduled_root(&mut self, root_id: LayoutNodeId) {
        if root_id.is_valid() && self.scheduled_root_set.insert(root_id) {
            self.scheduled_roots.push(root_id);
        }
    }

    /// Propagates dirty flags iteratively upward from `origin` until hitting a relayout
    /// boundary or the document root.
    ///
    /// Semantics:
    /// - `self_flags` are applied to `origin`.
    /// - `ancestor_flags` are applied to ancestors of `origin`.
    /// - If `propagate_past_origin_boundary` is `false` (default for internal mutations
    ///   such as child insertion or text change inside a boundary), and `origin` itself is
    ///   a relayout boundary, propagation stops immediately at `origin`.
    /// - If `propagate_past_origin_boundary` is `true` (e.g., `origin`'s own outer `width`,
    ///   `height`, or `margin` changed), propagation crosses `origin` and continues up to
    ///   the *next* enclosing relayout boundary or the document root.
    pub fn propagate_dirty(
        &mut self,
        tree: &IncrementalLayoutTree,
        boundary_map: &BoundaryMap,
        origin: LayoutNodeId,
        self_flags: LayoutDirtyFlags,
        ancestor_flags: LayoutDirtyFlags,
        propagate_past_origin_boundary: bool,
    ) -> DirtyPropagationResult {
        self.ensure_capacity(tree.slot_count());

        let Some(origin_node) = tree.get(origin) else {
            return DirtyPropagationResult {
                origin,
                stopped_at_boundary: None,
                reached_root: false,
                nodes_marked: 0,
                ancestors_traversed: 0,
                intrinsic_ancestors_marked: 0,
                early_terminated: false,
                scheduled_root: LayoutNodeId::INVALID,
            };
        };

        let mut nodes_marked: u32 = 0;
        let mut ancestors_traversed: u32 = 0;
        let mut intrinsic_ancestors_marked: u32 = 0;
        let mut early_terminated = false;

        if self.add_node_flags(origin, self_flags) {
            nodes_marked += 1;
        }

        let root_id = tree.root().unwrap_or(origin);

        // If origin itself is a relayout boundary and its outer box is unaffected, stop here!
        if !propagate_past_origin_boundary && boundary_map.is_boundary(origin) {
            self.record_scheduled_root(origin);
            return DirtyPropagationResult {
                origin,
                stopped_at_boundary: Some(origin),
                reached_root: origin == root_id,
                nodes_marked,
                ancestors_traversed: 0,
                intrinsic_ancestors_marked: 0,
                early_terminated: false,
                scheduled_root: origin,
            };
        }

        // If origin is already the root, schedule root and finish.
        if origin == root_id || origin_node.parent.is_none() {
            self.record_scheduled_root(origin);
            return DirtyPropagationResult {
                origin,
                stopped_at_boundary: None,
                reached_root: true,
                nodes_marked,
                ancestors_traversed: 0,
                intrinsic_ancestors_marked: 0,
                early_terminated: false,
                scheduled_root: origin,
            };
        }

        let mut cursor = origin_node.parent;
        let mut stopped_at_boundary: Option<LayoutNodeId> = None;
        let mut reached_root = false;
        let mut scheduled_root = root_id;
        let mut propagate_intrinsic = ancestor_flags.contains(LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC);
        let max_hops = tree.slot_count().saturating_add(1);

        while let Some(anc) = cursor {
            if ancestors_traversed as usize >= max_hops {
                break;
            }
            ancestors_traversed += 1;

            let Some(anc_node) = tree.get(anc) else {
                break;
            };

            let mut step_flags = ancestor_flags;
            if !propagate_intrinsic {
                step_flags.remove(LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC);
            }

            let is_boundary = boundary_map.is_boundary(anc);
            let already_had_all = self.flags(anc).contains(step_flags);
            let added_any = self.add_node_flags(anc, step_flags);
            if added_any {
                nodes_marked += 1;
                if step_flags.contains(LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC) {
                    intrinsic_ancestors_marked += 1;
                }
            }

            // If this ancestor is a relayout boundary, stop propagation here!
            if is_boundary {
                stopped_at_boundary = Some(anc);
                scheduled_root = anc;
                self.record_scheduled_root(anc);
                break;
            }

            // Size containment stops intrinsic-size dirty propagation even if not a full boundary.
            if anc_node.style.containment.has_size() {
                propagate_intrinsic = false;
            }

            if anc == root_id || anc_node.parent.is_none() {
                reached_root = true;
                scheduled_root = anc;
                self.record_scheduled_root(anc);
                break;
            }

            // If the ancestor already had all propagated flags and a scheduled root above it exists,
            // we can terminate early in O(depth_to_dirty_ancestor).
            if already_had_all && !self.scheduled_roots.is_empty() {
                early_terminated = true;
                // Identify the nearest boundary or root for reporting.
                scheduled_root = boundary_map
                    .nearest_boundary_ancestor(anc)
                    .unwrap_or(root_id);
                stopped_at_boundary = boundary_map.nearest_boundary_ancestor(anc);
                reached_root = stopped_at_boundary.is_none();
                self.record_scheduled_root(scheduled_root);
                break;
            }

            cursor = anc_node.parent;
        }

        DirtyPropagationResult {
            origin,
            stopped_at_boundary,
            reached_root,
            nodes_marked,
            ancestors_traversed,
            intrinsic_ancestors_marked,
            early_terminated,
            scheduled_root,
        }
    }

    /// Marks a node dirty according to a high-level [`MutationKind`], automatically
    /// selecting the exact self/ancestor flags and boundary-crossing rules.
    pub fn mark_mutation(
        &mut self,
        tree: &IncrementalLayoutTree,
        boundary_map: &BoundaryMap,
        node_id: LayoutNodeId,
        kind: MutationKind,
    ) -> DirtyPropagationResult {
        match kind {
            MutationKind::TextChanged => self.propagate_dirty(
                tree,
                boundary_map,
                node_id,
                LayoutDirtyFlags::NEEDS_SELF_LAYOUT | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                LayoutDirtyFlags::NEEDS_CHILD_LAYOUT | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                false,
            ),
            MutationKind::BoxModelChanged => self.propagate_dirty(
                tree,
                boundary_map,
                node_id,
                LayoutDirtyFlags::NEEDS_SELF_LAYOUT | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                LayoutDirtyFlags::NEEDS_CHILD_LAYOUT | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                true,
            ),
            MutationKind::SizeChanged => self.propagate_dirty(
                tree,
                boundary_map,
                node_id,
                LayoutDirtyFlags::NEEDS_SELF_LAYOUT | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                LayoutDirtyFlags::NEEDS_CHILD_LAYOUT | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                true,
            ),
            MutationKind::PositionedOffsetChanged => self.propagate_dirty(
                tree,
                boundary_map,
                node_id,
                LayoutDirtyFlags::NEEDS_POSITIONED_LAYOUT,
                LayoutDirtyFlags::NEEDS_POSITIONED_LAYOUT,
                false,
            ),
            MutationKind::ChildInserted | MutationKind::ChildRemoved => self.propagate_dirty(
                tree,
                boundary_map,
                node_id,
                LayoutDirtyFlags::NEEDS_SELF_LAYOUT
                    | LayoutDirtyFlags::NEEDS_CHILD_LAYOUT
                    | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                LayoutDirtyFlags::NEEDS_CHILD_LAYOUT | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                false,
            ),
            MutationKind::DisplayChanged | MutationKind::FloatChanged => self.propagate_dirty(
                tree,
                boundary_map,
                node_id,
                LayoutDirtyFlags::NEEDS_SELF_LAYOUT
                    | LayoutDirtyFlags::NEEDS_SUBTREE_LAYOUT
                    | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                LayoutDirtyFlags::NEEDS_CHILD_LAYOUT | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                true,
            ),
            MutationKind::FontChanged => self.propagate_dirty(
                tree,
                boundary_map,
                node_id,
                LayoutDirtyFlags::NEEDS_SELF_LAYOUT
                    | LayoutDirtyFlags::NEEDS_SUBTREE_LAYOUT
                    | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                LayoutDirtyFlags::NEEDS_CHILD_LAYOUT | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                false,
            ),
            MutationKind::ContainmentOrOverflowChanged => self.propagate_dirty(
                tree,
                boundary_map,
                node_id,
                LayoutDirtyFlags::NEEDS_SELF_LAYOUT | LayoutDirtyFlags::NEEDS_OVERFLOW_RECALC,
                LayoutDirtyFlags::NEEDS_CHILD_LAYOUT,
                true,
            ),
            MutationKind::WritingModeChanged => self.propagate_dirty(
                tree,
                boundary_map,
                node_id,
                LayoutDirtyFlags::NEEDS_SELF_LAYOUT
                    | LayoutDirtyFlags::NEEDS_SUBTREE_LAYOUT
                    | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                LayoutDirtyFlags::NEEDS_CHILD_LAYOUT | LayoutDirtyFlags::NEEDS_INTRINSIC_RECALC,
                true,
            ),
            MutationKind::OverflowOnlyChanged => self.propagate_dirty(
                tree,
                boundary_map,
                node_id,
                LayoutDirtyFlags::NEEDS_SIMPLIFIED_LAYOUT | LayoutDirtyFlags::NEEDS_OVERFLOW_RECALC,
                LayoutDirtyFlags::NEEDS_SIMPLIFIED_LAYOUT,
                false,
            ),
        }
    }

    /// Marks the entire subtree rooted at `root_id` with `NEEDS_SELF_LAYOUT | NEEDS_SUBTREE_LAYOUT`
    /// iteratively (used for initial full layout or viewport resize).
    pub fn mark_subtree_dirty(&mut self, tree: &IncrementalLayoutTree, root_id: LayoutNodeId) {
        self.ensure_capacity(tree.slot_count());
        let mut stack = vec![root_id];
        while let Some(curr) = stack.pop() {
            let Some(node) = tree.get(curr) else {
                continue;
            };
            self.add_node_flags(
                curr,
                LayoutDirtyFlags::NEEDS_SELF_LAYOUT | LayoutDirtyFlags::NEEDS_SUBTREE_LAYOUT,
            );
            for &ch in &node.children {
                stack.push(ch);
            }
        }
        self.record_scheduled_root(root_id);
    }

    /// Collects, deduplicates, prunes, and orders the minimal set of [`ScheduledRelayoutRoot`]s
    /// for the next incremental layout pass.
    ///
    /// Pruning guarantees that if an outer root `A` is scheduled for full/child layout and
    /// an inner boundary `B` is a descendant of `A`, `B` is still laid out during `A`'s pass
    /// only if `A` reaches it; if `A` is *not* dirty or `A` is positioned-only while `B` needs
    /// full layout, both are preserved in top-down depth order.
    pub fn collect_relayout_roots(
        &self,
        tree: &IncrementalLayoutTree,
        boundary_map: &BoundaryMap,
    ) -> Vec<ScheduledRelayoutRoot> {
        if self.scheduled_roots.is_empty() {
            return Vec::new();
        }

        // First collect all live, actually-dirty candidate roots.
        let mut candidates: Vec<ScheduledRelayoutRoot> = Vec::with_capacity(self.scheduled_roots.len());
        for &id in &self.scheduled_roots {
            let Some(node) = tree.get(id) else {
                continue;
            };
            let f = self.flags(id);
            if f.is_clean() {
                continue;
            }
            candidates.push(ScheduledRelayoutRoot {
                root_id: id,
                depth: node.depth,
                is_boundary: boundary_map.is_boundary(id),
                positioned_only: f.is_positioned_only(),
                simplified_only: f.is_simplified_only(),
            });
        }

        // Sort top-down by depth (shallowest first), breaking ties by node ID for determinism.
        candidates.sort_by_key(|r| (r.depth, r.root_id));

        // Prune nested roots whose ancestor is already scheduled for a full/subtree pass
        // that will visit them (unless the ancestor is a boundary that stops before them or
        // the ancestor is positioned-only while the child needs full layout).
        let mut full_roots: HashSet<LayoutNodeId> = HashSet::new();
        let mut result = Vec::with_capacity(candidates.len());

        for cand in candidates {
            let mut shadowed = false;
            if !full_roots.is_empty() {
                let mut cursor = tree.get(cand.root_id).and_then(|n| n.parent);
                let mut hops = 0usize;
                while let Some(anc) = cursor {
                    if hops > tree.slot_count() {
                        break;
                    }
                    hops += 1;
                    if full_roots.contains(&anc) {
                        // Ancestor is scheduled for full/child layout and will traverse down
                        // to cand if cand's path has dirty flags.
                        if self.flags(anc).contains(LayoutDirtyFlags::NEEDS_SUBTREE_LAYOUT) {
                            shadowed = true;
                            break;
                        }
                    }
                    // Stop walking if we cross a clean boundary.
                    if boundary_map.is_boundary(anc) && self.flags(anc).is_clean() {
                        break;
                    }
                    cursor = tree.get(anc).and_then(|n| n.parent);
                }
            }
            if !shadowed {
                if !cand.positioned_only && !cand.simplified_only {
                    full_roots.insert(cand.root_id);
                }
                result.push(cand);
            }
        }
        result
    }

    /// Clears all dirty flags on a single node.
    #[inline]
    pub fn clear_node(&mut self, node_id: LayoutNodeId) {
        if !node_id.is_valid() {
            return;
        }
        if let Some(slot) = self.flags.get_mut(node_id.index()) {
            if !slot.is_clean() {
                *slot = LayoutDirtyFlags::NONE;
                self.dirty_count = self.dirty_count.saturating_sub(1);
            }
        }
    }

    /// Clears dirty flags across an entire subtree iteratively.
    pub fn clear_subtree(&mut self, tree: &IncrementalLayoutTree, root_id: LayoutNodeId) {
        let mut stack = vec![root_id];
        while let Some(curr) = stack.pop() {
            self.clear_node(curr);
            if let Some(node) = tree.get(curr) {
                for &ch in &node.children {
                    stack.push(ch);
                }
            }
        }
    }

    /// Clears the scheduled root queue (called after a layout pass completes).
    pub fn clear_scheduled_roots(&mut self) {
        self.scheduled_roots.clear();
        self.scheduled_root_set.clear();
    }

    /// Resets all dirty flags and scheduled roots.
    pub fn clear_all(&mut self) {
        for f in &mut self.flags {
            *f = LayoutDirtyFlags::NONE;
        }
        self.dirty_count = 0;
        self.scheduled_roots.clear();
        self.scheduled_root_set.clear();
    }
}

// ============================================================================
// L-17 Part 1: Intrinsic Size Memoization (`IntrinsicSizeCache`)
// ============================================================================

/// Computed intrinsic `min-content` and `max-content` sizes along both axes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MinMaxSizes {
    /// Narrowest inline size without overflowing (e.g., longest unbreakable word).
    pub min_content_inline: f32,
    /// Preferred inline size with no soft line wraps (ideal single-line width).
    pub max_content_inline: f32,
    /// Minimum intrinsic block size.
    pub min_content_block: f32,
    /// Preferred intrinsic block size.
    pub max_content_block: f32,
    /// `true` if computing these sizes depended on `available_block_size` (e.g., aspect-ratio
    /// or orthogonal writing mode).
    pub depends_on_block_constraint: bool,
    /// `true` if percentage padding/width could change these sizes under a new basis.
    pub depends_on_percentage_basis: bool,
}

impl MinMaxSizes {
    /// Zero intrinsic sizes.
    pub const ZERO: Self = Self {
        min_content_inline: 0.0,
        max_content_inline: 0.0,
        min_content_block: 0.0,
        max_content_block: 0.0,
        depends_on_block_constraint: false,
        depends_on_percentage_basis: false,
    };

    /// Creates a `MinMaxSizes` with explicit inline min/max and block min/max,
    /// enforcing `min <= max` and sanitizing non-finite values.
    #[inline]
    pub fn new(min_inline: f32, max_inline: f32, min_block: f32, max_block: f32) -> Self {
        let mi = sanitize_non_negative_px(min_inline);
        let xi = sanitize_non_negative_px(max_inline).max(mi);
        let mb = sanitize_non_negative_px(min_block);
        let xb = sanitize_non_negative_px(max_block).max(mb);
        Self {
            min_content_inline: mi,
            max_content_inline: xi,
            min_content_block: mb,
            max_content_block: xb,
            depends_on_block_constraint: false,
            depends_on_percentage_basis: false,
        }
    }

    /// Creates fixed intrinsic sizes where `min == max` on both axes.
    #[inline]
    pub fn fixed(inline_size: f32, block_size: f32) -> Self {
        Self::new(inline_size, inline_size, block_size, block_size)
    }

    /// Computes CSS shrink-to-fit inline size:
    /// `min(max_content_inline, max(min_content_inline, available_inline))`.
    #[inline]
    pub fn shrink_to_fit(self, available_inline: f32) -> f32 {
        let avail = sanitize_non_negative_px(available_inline);
        self.max_content_inline
            .min(self.min_content_inline.max(avail))
    }

    /// Expands intrinsic sizes by box chrome (padding + border + margin).
    #[inline]
    pub fn add_outer_edges(mut self, inline_edges: f32, block_edges: f32) -> Self {
        let ie = sanitize_non_negative_px(inline_edges);
        let be = sanitize_non_negative_px(block_edges);
        self.min_content_inline = sanitize_non_negative_px(self.min_content_inline + ie);
        self.max_content_inline = sanitize_non_negative_px(self.max_content_inline + ie);
        self.min_content_block = sanitize_non_negative_px(self.min_content_block + be);
        self.max_content_block = sanitize_non_negative_px(self.max_content_block + be);
        self
    }

    /// Encompasses a block-stacked child (takes max inline, sums block).
    #[inline]
    pub fn encompass_block_child(&mut self, child: Self, block_gap: f32) {
        self.min_content_inline = self.min_content_inline.max(child.min_content_inline);
        self.max_content_inline = self.max_content_inline.max(child.max_content_inline);
        let gap = if self.max_content_block > 0.0 {
            sanitize_non_negative_px(block_gap)
        } else {
            0.0
        };
        self.min_content_block =
            sanitize_non_negative_px(self.min_content_block + gap + child.min_content_block);
        self.max_content_block =
            sanitize_non_negative_px(self.max_content_block + gap + child.max_content_block);
        self.depends_on_block_constraint |= child.depends_on_block_constraint;
        self.depends_on_percentage_basis |= child.depends_on_percentage_basis;
    }

    /// Encompasses an inline/row-laid-out child (max min-content inline, sums max-content inline).
    #[inline]
    pub fn encompass_inline_child(&mut self, child: Self, inline_gap: f32, allow_wrap: bool) {
        let gap = if self.max_content_inline > 0.0 {
            sanitize_non_negative_px(inline_gap)
        } else {
            0.0
        };
        if allow_wrap {
            self.min_content_inline = self.min_content_inline.max(child.min_content_inline);
        } else {
            self.min_content_inline =
                sanitize_non_negative_px(self.min_content_inline + gap + child.min_content_inline);
        }
        self.max_content_inline =
            sanitize_non_negative_px(self.max_content_inline + gap + child.max_content_inline);
        self.min_content_block = self.min_content_block.max(child.min_content_block);
        self.max_content_block = self.max_content_block.max(child.max_content_block);
        self.depends_on_block_constraint |= child.depends_on_block_constraint;
        self.depends_on_percentage_basis |= child.depends_on_percentage_basis;
    }

    /// Clamps inline sizes to explicit `min_width` / `max_width` pixel bounds when present.
    #[inline]
    pub fn clamp_inline(mut self, min_px: Option<f32>, max_px: Option<f32>) -> Self {
        if let Some(max_w) = max_px {
            let mw = sanitize_non_negative_px(max_w);
            self.min_content_inline = self.min_content_inline.min(mw);
            self.max_content_inline = self.max_content_inline.min(mw);
        }
        if let Some(min_w) = min_px {
            let mw = sanitize_non_negative_px(min_w);
            self.min_content_inline = self.min_content_inline.max(mw);
            self.max_content_inline = self.max_content_inline.max(mw);
        }
        self
    }
}

/// Cache lookup key for [`IntrinsicSizeCache`].
///
/// Uniquely identifies an intrinsic size query by:
/// `(node_id, writing_mode, available_block_size, font_epoch)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IntrinsicConstraintKey {
    pub node_id: LayoutNodeId,
    pub writing_mode: WritingModeKey,
    pub available_block_size: QuantizedPx,
    pub font_epoch: FontEpoch,
}

impl IntrinsicConstraintKey {
    /// Creates a new `IntrinsicConstraintKey`.
    #[inline]
    pub fn new(
        node_id: LayoutNodeId,
        writing_mode: WritingModeKey,
        available_block_size: Option<f32>,
        font_epoch: FontEpoch,
    ) -> Self {
        Self {
            node_id,
            writing_mode,
            available_block_size: QuantizedPx::from_option_f32(available_block_size),
            font_epoch,
        }
    }

    /// Creates a key with indefinite available block size.
    #[inline]
    pub const fn indefinite_block(
        node_id: LayoutNodeId,
        writing_mode: WritingModeKey,
        font_epoch: FontEpoch,
    ) -> Self {
        Self {
            node_id,
            writing_mode,
            available_block_size: QuantizedPx::INDEFINITE,
            font_epoch,
        }
    }
}

/// Stored entry in [`IntrinsicSizeCache`].
#[derive(Debug, Clone, Copy, PartialEq)]
struct IntrinsicCacheEntry {
    sizes: MinMaxSizes,
    generation: LayoutGeneration,
    last_access_tick: u64,
}

/// Telemetry statistics for [`IntrinsicSizeCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IntrinsicCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub insertions: u64,
    pub targeted_invalidations: u64,
    pub evictions: u64,
    pub font_epoch_bumps: u64,
}

impl IntrinsicCacheStats {
    /// Returns the cache hit rate in `[0.0, 1.0]`, or `0.0` if no lookups occurred.
    #[inline]
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits.saturating_add(self.misses);
        if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        }
    }
}

/// Memoization cache for CSS `min-content` and `max-content` intrinsic sizes.
///
/// Features:
/// - `O(1)` lookup by [`IntrinsicConstraintKey`].
/// - Secondary per-node key index for `O(k)` (`k` = keys per node, typically 1-2)
///   targeted invalidation on text or box-model mutations without scanning the cache.
/// - Containment-aware ancestor invalidation (stops at `contain: size` / `contain: strict`
///   or fixed-size boundaries).
/// - Deterministic capacity-bounded eviction.
#[derive(Debug, Clone)]
pub struct IntrinsicSizeCache {
    entries: HashMap<IntrinsicConstraintKey, IntrinsicCacheEntry>,
    node_keys: HashMap<LayoutNodeId, Vec<IntrinsicConstraintKey>>,
    font_epoch: FontEpoch,
    max_entries: usize,
    access_clock: u64,
    stats: IntrinsicCacheStats,
}

impl Default for IntrinsicSizeCache {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_INTRINSIC_CACHE_ENTRIES)
    }
}

impl IntrinsicSizeCache {
    /// Creates a new `IntrinsicSizeCache` with a maximum capacity.
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            node_keys: HashMap::new(),
            font_epoch: FontEpoch::INITIAL,
            max_entries: max_entries.max(64),
            access_clock: 0,
            stats: IntrinsicCacheStats::default(),
        }
    }

    /// Returns the current [`FontEpoch`].
    #[inline]
    pub const fn font_epoch(&self) -> FontEpoch {
        self.font_epoch
    }

    /// Returns the number of cached entries.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the cache is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns cumulative [`IntrinsicCacheStats`].
    #[inline]
    pub const fn stats(&self) -> IntrinsicCacheStats {
        self.stats
    }

    /// Resets telemetry counters without clearing cached entries.
    #[inline]
    pub fn reset_stats(&mut self) {
        self.stats = IntrinsicCacheStats::default();
    }

    /// Looks up a cached [`MinMaxSizes`] by [`IntrinsicConstraintKey`].
    pub fn get(&mut self, key: IntrinsicConstraintKey) -> Option<MinMaxSizes> {
        self.access_clock = self.access_clock.wrapping_add(1);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_access_tick = self.access_clock;
            self.stats.hits += 1;
            return Some(entry.sizes);
        }
        // Fallback: if querying with a definite block size, check if an indefinite-block
        // entry exists that does NOT depend on block constraints.
        if key.available_block_size.is_definite() {
            let relaxed_key = IntrinsicConstraintKey {
                available_block_size: QuantizedPx::INDEFINITE,
                ..key
            };
            if let Some(entry) = self.entries.get_mut(&relaxed_key) {
                if !entry.sizes.depends_on_block_constraint {
                    entry.last_access_tick = self.access_clock;
                    self.stats.hits += 1;
                    return Some(entry.sizes);
                }
            }
        }
        self.stats.misses += 1;
        None
    }

    /// Inserts or updates a [`MinMaxSizes`] entry for `key`.
    pub fn insert(
        &mut self,
        key: IntrinsicConstraintKey,
        sizes: MinMaxSizes,
        generation: LayoutGeneration,
    ) {
        if self.entries.len() >= self.max_entries && !self.entries.contains_key(&key) {
            self.evict_quarter();
        }
        self.access_clock = self.access_clock.wrapping_add(1);
        let is_new = self
            .entries
            .insert(
                key,
                IntrinsicCacheEntry {
                    sizes,
                    generation,
                    last_access_tick: self.access_clock,
                },
            )
            .is_none();
        if is_new {
            self.node_keys.entry(key.node_id).or_default().push(key);
        }
        self.stats.insertions += 1;
    }

    /// Invalidates all cached intrinsic size entries for a single `node_id` in `O(k)`.
    pub fn invalidate_node(&mut self, node_id: LayoutNodeId) -> usize {
        let Some(keys) = self.node_keys.remove(&node_id) else {
            return 0;
        };
        let mut removed = 0usize;
        for key in keys {
            if self.entries.remove(&key).is_some() {
                removed += 1;
            }
        }
        self.stats.targeted_invalidations += removed as u64;
        removed
    }

    /// Invalidates `start_node` and iteratively walks ancestors, stopping at any ancestor
    /// whose intrinsic sizes are isolated (`contain: size`, `contain: strict`, or a
    /// relayout boundary that isolates intrinsic sizes).
    pub fn invalidate_node_and_ancestors(
        &mut self,
        tree: &IncrementalLayoutTree,
        boundary_map: &BoundaryMap,
        start_node: LayoutNodeId,
        invalidate_past_start_if_boundary: bool,
    ) -> usize {
        let mut total_removed = self.invalidate_node(start_node);
        if !invalidate_past_start_if_boundary
            && boundary_map.eligibility(start_node).isolates_intrinsic_sizes()
        {
            return total_removed;
        }
        let mut cursor = tree.get(start_node).and_then(|n| n.parent);
        let mut hops = 0usize;
        let max_hops = tree.slot_count().saturating_add(1);
        while let Some(anc) = cursor {
            if hops >= max_hops {
                break;
            }
            hops += 1;
            let Some(anc_node) = tree.get(anc) else {
                break;
            };
            // If ancestor has size containment or fixed width & height, its own intrinsic
            // sizes do not depend on descendants, so stop before invalidating it.
            if anc_node.style.containment.has_size()
                || boundary_map.eligibility(anc).isolates_intrinsic_sizes()
            {
                break;
            }
            total_removed += self.invalidate_node(anc);
            cursor = anc_node.parent;
        }
        total_removed
    }

    /// Iteratively invalidates all cached intrinsic sizes in the subtree rooted at `root_id`.
    pub fn invalidate_subtree(&mut self, tree: &IncrementalLayoutTree, root_id: LayoutNodeId) -> usize {
        let mut total = 0usize;
        let mut stack = vec![root_id];
        while let Some(curr) = stack.pop() {
            total += self.invalidate_node(curr);
            if let Some(node) = tree.get(curr) {
                for &ch in &node.children {
                    stack.push(ch);
                }
            }
        }
        total
    }

    /// Bumps the [`FontEpoch`] (e.g., after `@font-face` loads) and prunes stale-epoch entries.
    pub fn bump_font_epoch(&mut self) -> FontEpoch {
        self.font_epoch = self.font_epoch.next();
        self.stats.font_epoch_bumps += 1;
        let active_epoch = self.font_epoch;
        let stale_keys: Vec<IntrinsicConstraintKey> = self
            .entries
            .keys()
            .copied()
            .filter(|k| k.font_epoch != active_epoch)
            .collect();
        for key in stale_keys {
            if self.entries.remove(&key).is_some() {
                self.stats.targeted_invalidations += 1;
            }
            if let Some(list) = self.node_keys.get_mut(&key.node_id) {
                list.retain(|k| *k != key);
                if list.is_empty() {
                    self.node_keys.remove(&key.node_id);
                }
            }
        }
        self.font_epoch
    }

    /// Clears all cached entries.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.node_keys.clear();
    }

    /// Evicts the least-recently-used 25% of entries when at capacity.
    fn evict_quarter(&mut self) {
        let target_evict = (self.entries.len() / 4).max(1);
        let mut items: Vec<(u64, IntrinsicConstraintKey)> = self
            .entries
            .iter()
            .map(|(&k, v)| (v.last_access_tick, k))
            .collect();
        items.sort_unstable_by_key(|&(tick, _)| tick);
        for &(_, key) in items.iter().take(target_evict) {
            if self.entries.remove(&key).is_some() {
                self.stats.evictions += 1;
            }
            if let Some(list) = self.node_keys.get_mut(&key.node_id) {
                list.retain(|k| *k != key);
                if list.is_empty() {
                    self.node_keys.remove(&key.node_id);
                }
            }
        }
    }

    /// Computes or retrieves [`MinMaxSizes`] for `root_id` using an iterative post-order
    /// traversal (stack-safe on 50,000+ deep trees), memoizing every visited node.
    pub fn compute_or_get_iterative(
        &mut self,
        tree: &IncrementalLayoutTree,
        root_id: LayoutNodeId,
        available_block_size: Option<f32>,
        generation: LayoutGeneration,
    ) -> MinMaxSizes {
        let Some(root_node) = tree.get(root_id) else {
            return MinMaxSizes::ZERO;
        };
        let root_key = IntrinsicConstraintKey::new(
            root_id,
            root_node.style.writing_mode,
            available_block_size,
            self.font_epoch,
        );
        if let Some(cached) = self.get(root_key) {
            return cached;
        }

        // Iterative post-order stack: (node_id, children_processed).
        let mut stack: Vec<(LayoutNodeId, bool)> = vec![(root_id, false)];
        let mut local_results: HashMap<LayoutNodeId, MinMaxSizes> = HashMap::new();

        while let Some((node_id, expanded)) = stack.pop() {
            let Some(node) = tree.get(node_id) else {
                continue;
            };
            let key = IntrinsicConstraintKey::new(
                node_id,
                node.style.writing_mode,
                available_block_size,
                self.font_epoch,
            );

            if !expanded {
                // Check cache before descending into children.
                if let Some(cached) = self.get(key) {
                    local_results.insert(node_id, cached);
                    continue;
                }
                // Size-contained, display:none, text, or replaced leaves do not need children.
                if matches!(node.style.display, Display::None)
                    || node.style.is_text
                    || node.style.is_replaced
                    || node.style.containment.has_size()
                    || node.children.is_empty()
                {
                    let computed = compute_leaf_or_contained_intrinsic(node);
                    self.insert(key, computed, generation);
                    local_results.insert(node_id, computed);
                    continue;
                }
                stack.push((node_id, true));
                for &child_id in node.children.iter().rev() {
                    if let Some(child_node) = tree.get(child_id) {
                        if !child_node.style.is_out_of_flow()
                            && !matches!(child_node.style.display, Display::None)
                        {
                            stack.push((child_id, false));
                        }
                    }
                }
            } else {
                // Assemble container intrinsic sizes from children.
                let mut acc = MinMaxSizes::ZERO;
                let is_row_flex = matches!(
                    node.style.display,
                    Display::Flex | Display::InlineFlex
                ) && matches!(node.style.flex_axis, FlexAxis::Row);
                let is_inline_container = matches!(node.style.display, Display::Inline);

                for &child_id in &node.children {
                    let Some(child_node) = tree.get(child_id) else {
                        continue;
                    };
                    if child_node.style.is_out_of_flow()
                        || matches!(child_node.style.display, Display::None)
                    {
                        continue;
                    }
                    let child_sizes = local_results
                        .get(&child_id)
                        .copied()
                        .unwrap_or(MinMaxSizes::ZERO);

                    if is_row_flex {
                        acc.encompass_inline_child(child_sizes, node.style.gap_inline, false);
                    } else if is_inline_container || child_node.style.is_text {
                        acc.encompass_inline_child(child_sizes, 0.0, true);
                    } else {
                        acc.encompass_block_child(child_sizes, node.style.gap_block);
                    }
                }

                let final_sizes = apply_style_constraints_to_intrinsic(node, acc);
                self.insert(key, final_sizes, generation);
                local_results.insert(node_id, final_sizes);
            }
        }

        local_results.get(&root_id).copied().unwrap_or(MinMaxSizes::ZERO)
    }
}

/// Computes intrinsic sizes for a leaf node (text, replaced, empty, or `contain: size`).
fn compute_leaf_or_contained_intrinsic(node: &IncrementalLayoutNode) -> MinMaxSizes {
    if matches!(node.style.display, Display::None) {
        return MinMaxSizes::ZERO;
    }

    let content_sizes = if node.style.containment.has_size() {
        // CSS Containment 2 §3.2: size-contained elements size as if empty.
        MinMaxSizes::ZERO
    } else if node.style.is_text {
        measure_text_intrinsic(
            node.text_content.as_deref().unwrap_or(""),
            node.style.font_size,
            node.style.line_height,
        )
    } else if node.style.is_replaced {
        let (w, h) = node.replaced_intrinsic.unwrap_or((300.0, 150.0));
        MinMaxSizes::fixed(w, h)
    } else {
        MinMaxSizes::ZERO
    };

    apply_style_constraints_to_intrinsic(node, content_sizes)
}

/// Estimates `min-content` (longest word) and `max-content` (full unwrapped line)
/// intrinsic dimensions for a text run.
pub fn measure_text_intrinsic(text: &str, font_size: f32, line_height: f32) -> MinMaxSizes {
    let fs = sanitize_non_negative_px(font_size).max(1.0);
    let lh = sanitize_non_negative_px(line_height).max(fs);
    let char_adv = fs * DEFAULT_CHAR_ADVANCE_RATIO;

    if text.is_empty() {
        return MinMaxSizes::ZERO;
    }

    let mut longest_word_chars: usize = 0;
    let mut current_word_chars: usize = 0;
    let mut max_line_chars: usize = 0;
    let mut current_line_chars: usize = 0;
    let mut explicit_lines: usize = 1;

    for ch in text.chars() {
        if ch == '\n' {
            explicit_lines += 1;
            if current_word_chars > longest_word_chars {
                longest_word_chars = current_word_chars;
            }
            if current_line_chars > max_line_chars {
                max_line_chars = current_line_chars;
            }
            current_word_chars = 0;
            current_line_chars = 0;
        } else if ch.is_whitespace() {
            if current_word_chars > longest_word_chars {
                longest_word_chars = current_word_chars;
            }
            current_word_chars = 0;
            current_line_chars += 1;
        } else {
            current_word_chars += 1;
            current_line_chars += 1;
        }
    }
    if current_word_chars > longest_word_chars {
        longest_word_chars = current_word_chars;
    }
    if current_line_chars > max_line_chars {
        max_line_chars = current_line_chars;
    }

    let min_inline = longest_word_chars as f32 * char_adv;
    let max_inline = max_line_chars as f32 * char_adv;
    let block = explicit_lines as f32 * lh;
    MinMaxSizes::new(min_inline, max_inline, block, block)
}

/// Applies explicit CSS `width`/`height`/`min-*`/`max-*` and outer box chrome to
/// content-derived [`MinMaxSizes`].
fn apply_style_constraints_to_intrinsic(
    node: &IncrementalLayoutNode,
    mut content: MinMaxSizes,
) -> MinMaxSizes {
    let style = &node.style;
    let h_chrome = style.horizontal_chrome();
    let v_chrome = style.vertical_chrome();
    let h_margin = style.horizontal_margin().max(0.0);
    let v_margin = style.vertical_margin().max(0.0);

    if style.width.is_percentage()
        || style.min_width.is_percentage()
        || style.max_width.is_percentage()
    {
        content.depends_on_percentage_basis = true;
    }

    if let SizeSpec::Px(w) = style.width {
        let content_w = match style.box_sizing {
            BoxSizingMode::BorderBox => (w - h_chrome).max(0.0),
            BoxSizingMode::ContentBox => w,
        };
        content.min_content_inline = content_w;
        content.max_content_inline = content_w;
    }

    if let SizeSpec::Px(h) = style.height {
        let content_h = match style.box_sizing {
            BoxSizingMode::BorderBox => (h - v_chrome).max(0.0),
            BoxSizingMode::ContentBox => h,
        };
        content.min_content_block = content_h;
        content.max_content_block = content_h;
    }

    let min_w = match style.min_width {
        SizeSpec::Px(px) => Some(match style.box_sizing {
            BoxSizingMode::BorderBox => (px - h_chrome).max(0.0),
            BoxSizingMode::ContentBox => px,
        }),
        _ => None,
    };
    let max_w = match style.max_width {
        SizeSpec::Px(px) => Some(match style.box_sizing {
            BoxSizingMode::BorderBox => (px - h_chrome).max(0.0),
            BoxSizingMode::ContentBox => px,
        }),
        _ => None,
    };
    content = content.clamp_inline(min_w, max_w);
    content.add_outer_edges(h_chrome + h_margin, v_chrome + v_margin)
}

// ============================================================================
// L-17 Part 2: Layout Fragment Result Cache (`LayoutFragmentCache`)
// ============================================================================

/// Layout input constraints passed from a parent container to a child box.
///
/// Keyed in Q4 fixed-point so identical constraints hit [`LayoutFragmentCache`]
/// in `O(1)` and skip re-laying out the child's entire subtree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConstraintSpace {
    /// Available inline size from the containing block (Q4 fixed-point).
    pub available_inline_q4: QuantizedPx,
    /// Available block size from the containing block (Q4 fixed-point; `INDEFINITE` when `auto`).
    pub available_block_q4: QuantizedPx,
    /// Percentage resolution base for inline `%` lengths (Q4 fixed-point).
    pub percentage_base_inline_q4: QuantizedPx,
    /// Percentage resolution base for block `%` lengths (Q4 fixed-point; `INDEFINITE` when `auto`).
    pub percentage_base_block_q4: QuantizedPx,
    /// Active writing mode and inline direction.
    pub writing_mode: WritingModeKey,
    /// Compact fingerprint of active float intrusions entering this box.
    pub floats_signature: FloatExclusionSignature,
    /// `true` when the parent forces a fixed inline size (e.g., stretched flex item / grid track).
    pub is_fixed_inline_size: bool,
    /// `true` when the parent forces a fixed block size.
    pub is_fixed_block_size: bool,
    /// `true` when this box should use CSS shrink-to-fit inline sizing.
    pub is_shrink_to_fit: bool,
}

impl Default for ConstraintSpace {
    fn default() -> Self {
        Self::indefinite_block(0.0)
    }
}

impl ConstraintSpace {
    /// Creates a constraint space with definite inline and block sizes (e.g., viewport root).
    pub fn definite(inline_px: f32, block_px: f32) -> Self {
        let iq = QuantizedPx::from_f32(inline_px);
        let bq = QuantizedPx::from_f32(block_px);
        Self {
            available_inline_q4: iq,
            available_block_q4: bq,
            percentage_base_inline_q4: iq,
            percentage_base_block_q4: bq,
            writing_mode: WritingModeKey::HORIZONTAL_LTR,
            floats_signature: FloatExclusionSignature::EMPTY,
            is_fixed_inline_size: false,
            is_fixed_block_size: false,
            is_shrink_to_fit: false,
        }
    }

    /// Creates a constraint space with definite inline size and indefinite (`auto`) block size.
    pub fn indefinite_block(inline_px: f32) -> Self {
        let iq = QuantizedPx::from_f32(inline_px);
        Self {
            available_inline_q4: iq,
            available_block_q4: QuantizedPx::INDEFINITE,
            percentage_base_inline_q4: iq,
            percentage_base_block_q4: QuantizedPx::INDEFINITE,
            writing_mode: WritingModeKey::HORIZONTAL_LTR,
            floats_signature: FloatExclusionSignature::EMPTY,
            is_fixed_inline_size: false,
            is_fixed_block_size: false,
            is_shrink_to_fit: false,
        }
    }

    /// Returns a copy with explicit percentage resolution bases.
    #[inline]
    pub fn with_percentage_base(mut self, inline_px: Option<f32>, block_px: Option<f32>) -> Self {
        self.percentage_base_inline_q4 = QuantizedPx::from_option_f32(inline_px);
        self.percentage_base_block_q4 = QuantizedPx::from_option_f32(block_px);
        self
    }

    /// Returns a copy with an explicit [`FloatExclusionSignature`].
    #[inline]
    pub const fn with_floats(mut self, floats_signature: FloatExclusionSignature) -> Self {
        self.floats_signature = floats_signature;
        self
    }

    /// Returns a copy with an explicit [`WritingModeKey`].
    #[inline]
    pub const fn with_writing_mode(mut self, writing_mode: WritingModeKey) -> Self {
        self.writing_mode = writing_mode;
        self
    }

    /// Returns a copy with forced inline/block flags (e.g., flex/grid item sizing).
    #[inline]
    pub const fn with_fixed_axes(mut self, fixed_inline: bool, fixed_block: bool) -> Self {
        self.is_fixed_inline_size = fixed_inline;
        self.is_fixed_block_size = fixed_block;
        self
    }

    /// Builds a [`FragmentCacheKey`] binding this constraint space to `node_id`.
    #[inline]
    pub const fn cache_key(self, node_id: LayoutNodeId) -> FragmentCacheKey {
        FragmentCacheKey {
            node_id,
            available_inline_q4: self.available_inline_q4,
            available_block_q4: self.available_block_q4,
            percentage_base_inline_q4: self.percentage_base_inline_q4,
            percentage_base_block_q4: self.percentage_base_block_q4,
            floats_signature: self.floats_signature,
            writing_mode: self.writing_mode,
            flags: (self.is_fixed_inline_size as u8)
                | ((self.is_fixed_block_size as u8) << 1)
                | ((self.is_shrink_to_fit as u8) << 2),
        }
    }

    /// Checks whether `self` is compatible with a `cached` constraint space under relaxed
    /// matching (when the cached layout result did *not* depend on block percentage height
    /// or available block size).
    #[inline]
    pub fn matches_relaxed(self, cached: Self, depends_on_block_axis: bool) -> bool {
        if self.available_inline_q4 != cached.available_inline_q4
            || self.percentage_base_inline_q4 != cached.percentage_base_inline_q4
            || self.floats_signature != cached.floats_signature
            || self.writing_mode != cached.writing_mode
            || self.is_fixed_inline_size != cached.is_fixed_inline_size
            || self.is_fixed_block_size != cached.is_fixed_block_size
            || self.is_shrink_to_fit != cached.is_shrink_to_fit
        {
            return false;
        }
        if depends_on_block_axis {
            self.available_block_q4 == cached.available_block_q4
                && self.percentage_base_block_q4 == cached.percentage_base_block_q4
        } else {
            true
        }
    }
}

/// Exact lookup key for [`LayoutFragmentCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FragmentCacheKey {
    pub node_id: LayoutNodeId,
    pub available_inline_q4: QuantizedPx,
    pub available_block_q4: QuantizedPx,
    pub percentage_base_inline_q4: QuantizedPx,
    pub percentage_base_block_q4: QuantizedPx,
    pub floats_signature: FloatExclusionSignature,
    pub writing_mode: WritingModeKey,
    pub flags: u8,
}

/// Recorded relative placement of a direct child inside a cached parent fragment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChildFragmentOffset {
    pub child_id: LayoutNodeId,
    /// Offset of the child's content-box origin relative to the parent's content-box origin.
    pub offset_x: f32,
    pub offset_y: f32,
    /// Child's border-box width at the time of caching.
    pub border_width: f32,
    /// Child's border-box height at the time of caching.
    pub border_height: f32,
    /// Whether this child was laid out as out-of-flow (`absolute` / `fixed`).
    pub is_out_of_flow: bool,
}

/// Memoized layout output for a node under a specific [`ConstraintSpace`].
#[derive(Debug, Clone, PartialEq)]
pub struct CachedLayoutResult {
    /// The constraint space that produced this result.
    pub constraint_space: ConstraintSpace,
    /// Computed box geometry (origin at the time of caching; translated on reuse if moved).
    pub geometry: ComputedBoxGeometry,
    /// Intrinsic block size produced by flow children.
    pub intrinsic_block_size: f32,
    /// Direct children's relative offsets within this fragment.
    pub child_offsets: Vec<ChildFragmentOffset>,
    /// `true` if any descendant inside this fragment depended on the block-axis constraint
    /// (e.g., percentage height or flex/grid definite height stretch).
    pub depends_on_block_axis: bool,
    /// `true` if this fragment contains out-of-flow positioned descendants.
    pub has_positioned_descendants: bool,
    /// Number of nodes covered by this cached subtree (for accurate skip telemetry).
    pub subtree_node_count: u32,
    /// Layout generation when this result was computed.
    pub generation: LayoutGeneration,
}

/// Match quality returned by [`LayoutFragmentCache::lookup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FragmentCacheHitKind {
    /// Exact key match on all constraint fields.
    Exact,
    /// Relaxed match: inline, floats, and writing mode matched and the cached result
    /// does not depend on the differing block-axis constraint.
    RelaxedBlockIndependent,
}

/// Telemetry counters for [`LayoutFragmentCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FragmentCacheStats {
    pub exact_hits: u64,
    pub relaxed_hits: u64,
    pub misses: u64,
    pub stores: u64,
    pub invalidations: u64,
    pub evictions: u64,
    pub nodes_skipped_via_cache: u64,
}

impl FragmentCacheStats {
    /// Total cache hits (exact + relaxed).
    #[inline]
    pub const fn total_hits(&self) -> u64 {
        self.exact_hits.saturating_add(self.relaxed_hits)
    }

    /// Hit rate in `[0.0, 1.0]`, or `0.0` if no lookups occurred.
    #[inline]
    pub fn hit_rate(&self) -> f64 {
        let total = self.total_hits().saturating_add(self.misses);
        if total == 0 {
            0.0
        } else {
            self.total_hits() as f64 / total as f64
        }
    }
}

/// Per-node multi-slot storage inside [`LayoutFragmentCache`].
#[derive(Debug, Clone, Default)]
struct NodeFragmentSlots {
    slots: Vec<(CachedLayoutResult, u64)>,
}

/// Multi-slot layout fragment memoization cache keyed by [`ConstraintSpace`].
///
/// Retains up to [`MAX_SLOTS_PER_NODE`] recent constraint-space results per node so
/// two-pass layout algorithms (e.g., Flexbox/Grid measure pass followed by final layout
/// pass) both achieve `O(1)` cache hits without thrashing each other.
#[derive(Debug, Clone)]
pub struct LayoutFragmentCache {
    per_node: HashMap<LayoutNodeId, NodeFragmentSlots>,
    total_slots: usize,
    max_total_slots: usize,
    access_clock: u64,
    stats: FragmentCacheStats,
}

impl Default for LayoutFragmentCache {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_FRAGMENT_CACHE_ENTRIES)
    }
}

impl LayoutFragmentCache {
    /// Creates a new `LayoutFragmentCache` with a total slot capacity cap.
    pub fn new(max_total_slots: usize) -> Self {
        Self {
            per_node: HashMap::new(),
            total_slots: 0,
            max_total_slots: max_total_slots.max(64),
            access_clock: 0,
            stats: FragmentCacheStats::default(),
        }
    }

    /// Returns total cached fragment slots across all nodes.
    #[inline]
    pub const fn len(&self) -> usize {
        self.total_slots
    }

    /// Returns `true` when no fragments are cached.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.total_slots == 0
    }

    /// Returns cumulative [`FragmentCacheStats`].
    #[inline]
    pub const fn stats(&self) -> FragmentCacheStats {
        self.stats
    }

    /// Resets telemetry counters without clearing cached fragments.
    #[inline]
    pub fn reset_stats(&mut self) {
        self.stats = FragmentCacheStats::default();
    }

    /// Looks up a cached layout result for `(node_id, space)`.
    ///
    /// First checks for an exact [`FragmentCacheKey`] match, then falls back to a relaxed
    /// match when the cached fragment does not depend on the block-axis constraint.
    pub fn lookup(
        &mut self,
        node_id: LayoutNodeId,
        space: ConstraintSpace,
    ) -> Option<(&CachedLayoutResult, FragmentCacheHitKind)> {
        self.access_clock = self.access_clock.wrapping_add(1);
        let tick = self.access_clock;

        let node_slots = match self.per_node.get_mut(&node_id) {
            Some(ns) => ns,
            None => {
                self.stats.misses += 1;
                return None;
            }
        };

        let target_key = space.cache_key(node_id);

        // Pass 1: exact key match.
        if let Some(pos) = node_slots
            .slots
            .iter()
            .position(|(res, _)| res.constraint_space.cache_key(node_id) == target_key)
        {
            node_slots.slots[pos].1 = tick;
            self.stats.exact_hits += 1;
            self.stats.nodes_skipped_via_cache +=
                u64::from(node_slots.slots[pos].0.subtree_node_count);
            return Some((&node_slots.slots[pos].0, FragmentCacheHitKind::Exact));
        }

        // Pass 2: relaxed match for block-axis-independent fragments.
        if let Some(pos) = node_slots.slots.iter().position(|(res, _)| {
            !res.depends_on_block_axis
                && space.matches_relaxed(res.constraint_space, res.depends_on_block_axis)
        }) {
            node_slots.slots[pos].1 = tick;
            self.stats.relaxed_hits += 1;
            self.stats.nodes_skipped_via_cache +=
                u64::from(node_slots.slots[pos].0.subtree_node_count);
            return Some((
                &node_slots.slots[pos].0,
                FragmentCacheHitKind::RelaxedBlockIndependent,
            ));
        }

        self.stats.misses += 1;
        None
    }

    /// Returns the most recently stored [`CachedLayoutResult`] for `node_id`, regardless
    /// of constraint space (useful for positioned-only fast paths and boundary size checks).
    pub fn latest_for_node(&self, node_id: LayoutNodeId) -> Option<&CachedLayoutResult> {
        let node_slots = self.per_node.get(&node_id)?;
        node_slots
            .slots
            .iter()
            .max_by_key(|(_, tick)| *tick)
            .map(|(res, _)| res)
    }

    /// Stores a [`CachedLayoutResult`] for `node_id`, replacing an existing slot with the
    /// same key or evicting the oldest slot on that node if [`MAX_SLOTS_PER_NODE`] is reached.
    pub fn store(&mut self, node_id: LayoutNodeId, result: CachedLayoutResult) {
        if self.total_slots >= self.max_total_slots {
            self.evict_quarter();
        }
        self.access_clock = self.access_clock.wrapping_add(1);
        let tick = self.access_clock;
        let new_key = result.constraint_space.cache_key(node_id);

        let entry = self.per_node.entry(node_id).or_default();
        if let Some(pos) = entry
            .slots
            .iter()
            .position(|(r, _)| r.constraint_space.cache_key(node_id) == new_key)
        {
            entry.slots[pos] = (result, tick);
        } else if entry.slots.len() >= MAX_SLOTS_PER_NODE {
            // Evict least-recently-used slot for this node.
            if let Some((oldest_idx, _)) = entry
                .slots
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, t))| *t)
            {
                entry.slots[oldest_idx] = (result, tick);
                self.stats.evictions += 1;
            }
        } else {
            entry.slots.push((result, tick));
            self.total_slots += 1;
        }
        self.stats.stores += 1;
    }

    /// Invalidates all cached fragments for `node_id` in `O(1)`.
    pub fn invalidate_node(&mut self, node_id: LayoutNodeId) -> usize {
        if let Some(removed) = self.per_node.remove(&node_id) {
            let count = removed.slots.len();
            self.total_slots = self.total_slots.saturating_sub(count);
            self.stats.invalidations += count as u64;
            count
        } else {
            0
        }
    }

    /// Invalidates `start_node` and iteratively invalidates ancestors up to (and including)
    /// the nearest relayout boundary or document root.
    pub fn invalidate_ancestors_to_boundary(
        &mut self,
        tree: &IncrementalLayoutTree,
        boundary_map: &BoundaryMap,
        start_node: LayoutNodeId,
        cross_start_if_boundary: bool,
    ) -> usize {
        let mut removed = self.invalidate_node(start_node);
        if !cross_start_if_boundary && boundary_map.is_boundary(start_node) {
            return removed;
        }
        let mut cursor = tree.get(start_node).and_then(|n| n.parent);
        let mut hops = 0usize;
        let max_hops = tree.slot_count().saturating_add(1);
        while let Some(anc) = cursor {
            if hops >= max_hops {
                break;
            }
            hops += 1;
            removed += self.invalidate_node(anc);
            if boundary_map.is_boundary(anc) {
                break;
            }
            cursor = tree.get(anc).and_then(|n| n.parent);
        }
        removed
    }

    /// Iteratively invalidates all cached fragments in the subtree rooted at `root_id`.
    pub fn invalidate_subtree(&mut self, tree: &IncrementalLayoutTree, root_id: LayoutNodeId) -> usize {
        let mut removed = 0usize;
        let mut stack = vec![root_id];
        while let Some(curr) = stack.pop() {
            removed += self.invalidate_node(curr);
            if let Some(node) = tree.get(curr) {
                for &ch in &node.children {
                    stack.push(ch);
                }
            }
        }
        removed
    }

    /// Clears the entire fragment cache.
    pub fn clear(&mut self) {
        self.per_node.clear();
        self.total_slots = 0;
    }

    /// Evicts the least-recently-used 25% of cached nodes when the global cap is exceeded.
    fn evict_quarter(&mut self) {
        let target_nodes = (self.per_node.len() / 4).max(1);
        let mut candidates: Vec<(u64, LayoutNodeId)> = self
            .per_node
            .iter()
            .map(|(&id, ns)| {
                let newest = ns.slots.iter().map(|(_, t)| *t).max().unwrap_or(0);
                (newest, id)
            })
            .collect();
        candidates.sort_unstable_by_key(|&(tick, _)| tick);
        for &(_, id) in candidates.iter().take(target_nodes) {
            if let Some(removed) = self.per_node.remove(&id) {
                let count = removed.slots.len();
                self.total_slots = self.total_slots.saturating_sub(count);
                self.stats.evictions += count as u64;
            }
        }
    }
}

// ============================================================================
// L-16 + L-17: Incremental Layout Engine, Fast Paths & Telemetry
// ============================================================================

/// Configuration options for [`IncrementalLayoutEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IncrementalLayoutConfig {
    /// Enable relayout boundary isolation (`contain` & fixed-size overflow heuristics).
    pub enable_relayout_boundaries: bool,
    /// Enable [`IntrinsicSizeCache`] memoization.
    pub enable_intrinsic_cache: bool,
    /// Enable [`LayoutFragmentCache`] subtree skipping.
    pub enable_fragment_cache: bool,
    /// Enable fast-path positioned-only updates (`NeedsPositionedLayout`).
    pub enable_positioned_fast_path: bool,
    /// Enable simplified overflow-only updates (`NeedsSimplifiedLayout`).
    pub enable_simplified_layout: bool,
    /// Relayout boundary classifier settings.
    pub boundary_config: BoundaryConfig,
    /// Maximum cached entries in [`IntrinsicSizeCache`].
    pub max_intrinsic_cache_entries: usize,
    /// Maximum cached fragment slots in [`LayoutFragmentCache`].
    pub max_fragment_cache_entries: usize,
}

impl Default for IncrementalLayoutConfig {
    fn default() -> Self {
        Self {
            enable_relayout_boundaries: true,
            enable_intrinsic_cache: true,
            enable_fragment_cache: true,
            enable_positioned_fast_path: true,
            enable_simplified_layout: true,
            boundary_config: BoundaryConfig::default(),
            max_intrinsic_cache_entries: DEFAULT_MAX_INTRINSIC_CACHE_ENTRIES,
            max_fragment_cache_entries: DEFAULT_MAX_FRAGMENT_CACHE_ENTRIES,
        }
    }
}

/// Classification of the dominant strategy executed by a layout pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayoutPassKind {
    /// Tree was already clean; zero nodes laid out.
    NoOpClean,
    /// Only out-of-flow positioned boxes moved via the positioned-only fast path.
    PositionedOnlyFastPath,
    /// Only overflow/clip metrics were refreshed via the simplified layout path.
    SimplifiedLayout,
    /// One or more isolated relayout boundary subtrees were laid out without touching root.
    BoundarySubtree,
    /// Layout started from the document root (with fragment-cache skipping for clean subtrees).
    RootIncremental,
    /// Full uncached initial layout across the entire document tree.
    FullInitial,
}

/// Per-root execution report inside an [`IncrementalLayoutReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayoutRootReport {
    pub root_id: LayoutNodeId,
    pub pass_kind: LayoutPassKind,
    pub is_boundary: bool,
    pub nodes_laid_out: u32,
    pub nodes_skipped: u32,
    pub positioned_fast_path_nodes: u32,
    pub simplified_nodes: u32,
    pub fragment_cache_hits: u64,
    pub fragment_cache_misses: u64,
    pub outer_size_changed: bool,
    pub escalated_to_parent: bool,
}

/// Comprehensive telemetry report returned by [`IncrementalLayoutEngine::layout_incremental`]
/// and [`IncrementalLayoutEngine::layout_full`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncrementalLayoutReport {
    pub generation: LayoutGeneration,
    pub pass_kind: LayoutPassKind,
    pub total_tree_nodes: u32,
    pub nodes_laid_out: u32,
    pub nodes_skipped: u32,
    pub positioned_fast_path_nodes: u32,
    pub simplified_layout_nodes: u32,
    pub fragment_cache_hits: u64,
    pub fragment_cache_misses: u64,
    pub intrinsic_cache_hits: u64,
    pub intrinsic_cache_misses: u64,
    pub relayout_roots_processed: Vec<RelayoutRootReport>,
    /// `true` when the document root itself was not re-laid out during this pass.
    pub root_relayout_avoided: bool,
    /// Number of times a boundary's outer size changed and escalated to its parent.
    pub boundary_escalations: u32,
}

impl IncrementalLayoutReport {
    /// Fraction of tree nodes skipped during this pass (`0.0..=1.0`).
    #[inline]
    pub fn skip_ratio(&self) -> f64 {
        if self.total_tree_nodes == 0 {
            0.0
        } else {
            f64::from(self.nodes_skipped) / f64::from(self.total_tree_nodes)
        }
    }

    /// Fragment cache hit rate during this pass (`0.0..=1.0`).
    #[inline]
    pub fn fragment_hit_rate(&self) -> f64 {
        let total = self
            .fragment_cache_hits
            .saturating_add(self.fragment_cache_misses);
        if total == 0 {
            0.0
        } else {
            self.fragment_cache_hits as f64 / total as f64
        }
    }

    /// Intrinsic size cache hit rate during this pass (`0.0..=1.0`).
    #[inline]
    pub fn intrinsic_hit_rate(&self) -> f64 {
        let total = self
            .intrinsic_cache_hits
            .saturating_add(self.intrinsic_cache_misses);
        if total == 0 {
            0.0
        } else {
            self.intrinsic_cache_hits as f64 / total as f64
        }
    }
}

/// Cumulative statistics across the lifetime of an [`IncrementalLayoutEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CumulativeEngineStats {
    pub total_passes: u64,
    pub noop_passes: u64,
    pub boundary_isolated_passes: u64,
    pub positioned_fast_passes: u64,
    pub simplified_passes: u64,
    pub root_passes: u64,
    pub total_nodes_laid_out: u64,
    pub total_nodes_skipped: u64,
    pub total_boundary_escalations: u64,
}

/// Internal per-node working state during an iterative subtree layout pass.
#[derive(Debug, Clone)]
struct NodeLayoutFrame {
    node_id: LayoutNodeId,
    space: ConstraintSpace,
    origin_x: f32,
    origin_y: f32,
    resolved_content_width: f32,
    definite_content_height: Option<f32>,
    depends_on_block_axis: bool,
    children_dispatched: bool,
    /// Pre-resolved child target widths for flex/grid containers (indexed by child position).
    child_forced_widths: Vec<Option<f32>>,
    /// Pre-resolved child target heights for flex/grid containers.
    child_forced_heights: Vec<Option<f32>>,
}

/// End-to-end incremental layout engine coordinating:
/// - [`IncrementalLayoutTree`] (arena-backed DOM/layout mirror)
/// - [`BoundaryMap`] (CSS Containment + overflow relayout boundaries)
/// - [`LayoutDirtyTree`] (fine-grained iterative dirty-flag propagation)
/// - [`IntrinsicSizeCache`] (`min-content` / `max-content` memoization)
/// - [`LayoutFragmentCache`] (`ConstraintSpace`-keyed fragment memoization)
#[derive(Debug, Clone)]
pub struct IncrementalLayoutEngine {
    tree: IncrementalLayoutTree,
    boundary_map: BoundaryMap,
    dirty_tree: LayoutDirtyTree,
    intrinsic_cache: IntrinsicSizeCache,
    fragment_cache: LayoutFragmentCache,
    config: IncrementalLayoutConfig,
    generation: LayoutGeneration,
    viewport_width: f32,
    viewport_height: f32,
    cumulative_stats: CumulativeEngineStats,
}

impl IncrementalLayoutEngine {
    /// Creates a new incremental layout engine for `tree` and viewport `(width, height)`.
    pub fn new(
        tree: IncrementalLayoutTree,
        viewport_width: f32,
        viewport_height: f32,
        config: IncrementalLayoutConfig,
    ) -> Self {
        let detector = RelayoutBoundaryDetector::with_config(config.boundary_config);
        let mut boundary_map = BoundaryMap::new(detector);
        if config.enable_relayout_boundaries {
            boundary_map.recompute_all(&tree);
        }
        let mut dirty_tree = LayoutDirtyTree::with_capacity(tree.slot_count());
        if let Some(root_id) = tree.root() {
            dirty_tree.mark_subtree_dirty(&tree, root_id);
        }
        Self {
            tree,
            boundary_map,
            dirty_tree,
            intrinsic_cache: IntrinsicSizeCache::new(config.max_intrinsic_cache_entries),
            fragment_cache: LayoutFragmentCache::new(config.max_fragment_cache_entries),
            config,
            generation: LayoutGeneration::NEVER,
            viewport_width: sanitize_non_negative_px(viewport_width),
            viewport_height: sanitize_non_negative_px(viewport_height),
            cumulative_stats: CumulativeEngineStats::default(),
        }
    }

    /// Creates an engine with default configuration.
    pub fn with_defaults(
        tree: IncrementalLayoutTree,
        viewport_width: f32,
        viewport_height: f32,
    ) -> Self {
        Self::new(
            tree,
            viewport_width,
            viewport_height,
            IncrementalLayoutConfig::default(),
        )
    }

    /// Returns a shared reference to the underlying [`IncrementalLayoutTree`].
    #[inline]
    pub const fn tree(&self) -> &IncrementalLayoutTree {
        &self.tree
    }

    /// Returns a shared reference to the [`BoundaryMap`].
    #[inline]
    pub const fn boundary_map(&self) -> &BoundaryMap {
        &self.boundary_map
    }

    /// Returns a shared reference to the [`LayoutDirtyTree`].
    #[inline]
    pub const fn dirty_tree(&self) -> &LayoutDirtyTree {
        &self.dirty_tree
    }

    /// Returns a shared reference to the [`IntrinsicSizeCache`].
    #[inline]
    pub const fn intrinsic_cache(&self) -> &IntrinsicSizeCache {
        &self.intrinsic_cache
    }

    /// Returns a mutable reference to the [`IntrinsicSizeCache`].
    #[inline]
    pub fn intrinsic_cache_mut(&mut self) -> &mut IntrinsicSizeCache {
        &mut self.intrinsic_cache
    }

    /// Returns a shared reference to the [`LayoutFragmentCache`].
    #[inline]
    pub const fn fragment_cache(&self) -> &LayoutFragmentCache {
        &self.fragment_cache
    }

    /// Returns cumulative engine statistics.
    #[inline]
    pub const fn cumulative_stats(&self) -> CumulativeEngineStats {
        self.cumulative_stats
    }

    /// Returns the current [`LayoutGeneration`].
    #[inline]
    pub const fn generation(&self) -> LayoutGeneration {
        self.generation
    }

    /// Returns the current viewport dimensions `(width, height)`.
    #[inline]
    pub const fn viewport(&self) -> (f32, f32) {
        (self.viewport_width, self.viewport_height)
    }

    /// Returns the computed geometry for `node_id`, if it exists.
    #[inline]
    pub fn geometry(&self, node_id: LayoutNodeId) -> Option<ComputedBoxGeometry> {
        self.tree.get(node_id).map(|n| n.geometry)
    }

    /// Computes or retrieves memoized [`MinMaxSizes`] for `node_id`.
    pub fn measure_intrinsic(
        &mut self,
        node_id: LayoutNodeId,
        available_block_size: Option<f32>,
    ) -> MinMaxSizes {
        if !self.config.enable_intrinsic_cache {
            let mut temp_cache = IntrinsicSizeCache::new(self.tree.len().max(64));
            return temp_cache.compute_or_get_iterative(
                &self.tree,
                node_id,
                available_block_size,
                self.generation,
            );
        }
        self.intrinsic_cache.compute_or_get_iterative(
            &self.tree,
            node_id,
            available_block_size,
            self.generation,
        )
    }

    // ------------------------------------------------------------------------
    // Mutation API (marks minimal dirty flags & targeted cache invalidations)
    // ------------------------------------------------------------------------

    /// Mutates the text content of `node_id`, invalidating intrinsic sizes and
    /// fragment caches only up to the nearest relayout boundary.
    pub fn mutate_text(
        &mut self,
        node_id: LayoutNodeId,
        new_text: impl Into<String>,
    ) -> DirtyPropagationResult {
        let text = new_text.into();
        if let Some(node) = self.tree.get_mut(node_id) {
            node.text_content = Some(text);
        }
        self.intrinsic_cache.invalidate_node_and_ancestors(
            &self.tree,
            &self.boundary_map,
            node_id,
            false,
        );
        self.fragment_cache.invalidate_ancestors_to_boundary(
            &self.tree,
            &self.boundary_map,
            node_id,
            false,
        );
        self.dirty_tree.mark_mutation(
            &self.tree,
            &self.boundary_map,
            node_id,
            MutationKind::TextChanged,
        )
    }

    /// Mutates out-of-flow positioned offsets (`top`/`right`/`bottom`/`left`) on `node_id`,
    /// scheduling the positioned-only fast path (`NeedsPositionedLayout`).
    pub fn mutate_positioned_offsets(
        &mut self,
        node_id: LayoutNodeId,
        offsets: PositionedOffsets,
    ) -> DirtyPropagationResult {
        let is_oof = self
            .tree
            .get(node_id)
            .map(|n| n.style.is_out_of_flow())
            .unwrap_or(false);
        if let Some(node) = self.tree.get_mut(node_id) {
            node.style.offsets = offsets;
        }
        if is_oof {
            // Note: we do NOT invalidate intrinsic_cache or flow sibling fragments!
            self.dirty_tree.mark_mutation(
                &self.tree,
                &self.boundary_map,
                node_id,
                MutationKind::PositionedOffsetChanged,
            )
        } else {
            self.fragment_cache.invalidate_ancestors_to_boundary(
                &self.tree,
                &self.boundary_map,
                node_id,
                true,
            );
            self.dirty_tree.mark_mutation(
                &self.tree,
                &self.boundary_map,
                node_id,
                MutationKind::BoxModelChanged,
            )
        }
    }

    /// Replaces the style of `node_id`, automatically diffing old vs. new styles to
    /// pick the narrowest possible invalidation and dirty-propagation path.
    pub fn mutate_style(
        &mut self,
        node_id: LayoutNodeId,
        new_style: IncrementalNodeStyle,
    ) -> DirtyPropagationResult {
        let Some(old_style) = self.tree.get(node_id).map(|n| n.style.clone()) else {
            return DirtyPropagationResult {
                origin: node_id,
                stopped_at_boundary: None,
                reached_root: false,
                nodes_marked: 0,
                ancestors_traversed: 0,
                intrinsic_ancestors_marked: 0,
                early_terminated: false,
                scheduled_root: LayoutNodeId::INVALID,
            };
        };

        if old_style == new_style {
            return DirtyPropagationResult {
                origin: node_id,
                stopped_at_boundary: None,
                reached_root: false,
                nodes_marked: 0,
                ancestors_traversed: 0,
                intrinsic_ancestors_marked: 0,
                early_terminated: true,
                scheduled_root: LayoutNodeId::INVALID,
            };
        }

        // Fast path: only out-of-flow offsets changed.
        if old_style.is_positioned_offset_only_diff(&new_style) {
            return self.mutate_positioned_offsets(node_id, new_style.offsets);
        }

        let boundary_changed = old_style.affects_boundary_eligibility(&new_style);
        let intrinsic_changed = old_style.affects_intrinsic_sizes(&new_style);
        let writing_mode_changed = old_style.writing_mode != new_style.writing_mode;
        let display_changed = old_style.display != new_style.display;
        let size_changed = old_style.width != new_style.width
            || old_style.height != new_style.height
            || old_style.min_width != new_style.min_width
            || old_style.max_width != new_style.max_width
            || old_style.min_height != new_style.min_height
            || old_style.max_height != new_style.max_height;

        if let Some(node) = self.tree.get_mut(node_id) {
            node.style = new_style;
        }

        if boundary_changed && self.config.enable_relayout_boundaries {
            self.boundary_map.recompute_subtree(&self.tree, node_id);
        }

        if writing_mode_changed {
            self.intrinsic_cache.invalidate_subtree(&self.tree, node_id);
            self.intrinsic_cache.invalidate_node_and_ancestors(
                &self.tree,
                &self.boundary_map,
                node_id,
                true,
            );
            self.fragment_cache.invalidate_subtree(&self.tree, node_id);
            self.fragment_cache.invalidate_ancestors_to_boundary(
                &self.tree,
                &self.boundary_map,
                node_id,
                true,
            );
            return self.dirty_tree.mark_mutation(
                &self.tree,
                &self.boundary_map,
                node_id,
                MutationKind::WritingModeChanged,
            );
        }

        if intrinsic_changed {
            self.intrinsic_cache.invalidate_node_and_ancestors(
                &self.tree,
                &self.boundary_map,
                node_id,
                size_changed || display_changed,
            );
        }

        self.fragment_cache.invalidate_ancestors_to_boundary(
            &self.tree,
            &self.boundary_map,
            node_id,
            size_changed || display_changed || boundary_changed,
        );

        let kind = if display_changed {
            MutationKind::DisplayChanged
        } else if size_changed {
            MutationKind::SizeChanged
        } else if boundary_changed {
            MutationKind::ContainmentOrOverflowChanged
        } else {
            MutationKind::BoxModelChanged
        };

        self.dirty_tree
            .mark_mutation(&self.tree, &self.boundary_map, node_id, kind)
    }

    /// Marks `node_id` as needing only a simplified overflow/clip update.
    pub fn mark_overflow_only_dirty(&mut self, node_id: LayoutNodeId) -> DirtyPropagationResult {
        self.dirty_tree.mark_mutation(
            &self.tree,
            &self.boundary_map,
            node_id,
            MutationKind::OverflowOnlyChanged,
        )
    }

    /// Inserts a new child under `parent_id`, registers its boundary status, invalidates
    /// affected caches up to the nearest boundary, and marks `parent_id` dirty.
    pub fn insert_child(
        &mut self,
        parent_id: LayoutNodeId,
        style: IncrementalNodeStyle,
        text_content: Option<String>,
    ) -> (LayoutNodeId, DirtyPropagationResult) {
        let child_id = self.tree.append_child(parent_id, style, text_content);
        self.dirty_tree.ensure_capacity(self.tree.slot_count());
        if self.config.enable_relayout_boundaries {
            self.boundary_map
                .register_inserted_node(&self.tree, child_id);
        }
        self.intrinsic_cache.invalidate_node_and_ancestors(
            &self.tree,
            &self.boundary_map,
            parent_id,
            false,
        );
        self.fragment_cache.invalidate_ancestors_to_boundary(
            &self.tree,
            &self.boundary_map,
            parent_id,
            false,
        );
        let prop = self.dirty_tree.mark_mutation(
            &self.tree,
            &self.boundary_map,
            parent_id,
            MutationKind::ChildInserted,
        );
        // Mark the newly inserted child itself as needing layout.
        self.dirty_tree
            .mark_subtree_dirty(&self.tree, child_id);
        (child_id, prop)
    }

    /// Removes the subtree rooted at `node_id`, cleaning up caches and marking its parent dirty.
    pub fn remove_subtree(&mut self, node_id: LayoutNodeId) -> Option<DirtyPropagationResult> {
        let parent_id = self.tree.get(node_id)?.parent;
        let removed = self.tree.remove_subtree(node_id);
        for id in removed {
            self.intrinsic_cache.invalidate_node(id);
            self.fragment_cache.invalidate_node(id);
            self.dirty_tree.clear_node(id);
        }
        if let Some(pid) = parent_id {
            self.intrinsic_cache.invalidate_node_and_ancestors(
                &self.tree,
                &self.boundary_map,
                pid,
                false,
            );
            self.fragment_cache.invalidate_ancestors_to_boundary(
                &self.tree,
                &self.boundary_map,
                pid,
                false,
            );
            Some(self.dirty_tree.mark_mutation(
                &self.tree,
                &self.boundary_map,
                pid,
                MutationKind::ChildRemoved,
            ))
        } else {
            None
        }
    }

    /// Updates the viewport dimensions; if changed, marks the document root dirty.
    pub fn resize_viewport(&mut self, width: f32, height: f32) -> bool {
        let w = sanitize_non_negative_px(width);
        let h = sanitize_non_negative_px(height);
        if (self.viewport_width - w).abs() < SIZE_CHANGE_EPSILON_PX
            && (self.viewport_height - h).abs() < SIZE_CHANGE_EPSILON_PX
        {
            return false;
        }
        self.viewport_width = w;
        self.viewport_height = h;
        if let Some(root_id) = self.tree.root() {
            self.fragment_cache.invalidate_node(root_id);
            self.dirty_tree.propagate_dirty(
                &self.tree,
                &self.boundary_map,
                root_id,
                LayoutDirtyFlags::NEEDS_SELF_LAYOUT | LayoutDirtyFlags::NEEDS_CHILD_LAYOUT,
                LayoutDirtyFlags::NONE,
                true,
            );
        }
        true
    }

    /// Notifies the engine that webfonts have loaded/changed, bumping [`FontEpoch`]
    /// and marking text-bearing branches dirty.
    pub fn notify_fonts_loaded(&mut self) -> FontEpoch {
        let epoch = self.intrinsic_cache.bump_font_epoch();
        let Some(root_id) = self.tree.root() else {
            return epoch;
        };
        let nodes = self.tree.preorder_from(root_id);
        for id in nodes {
            if let Some(node) = self.tree.get(id) {
                if node.style.is_text {
                    self.fragment_cache.invalidate_ancestors_to_boundary(
                        &self.tree,
                        &self.boundary_map,
                        id,
                        false,
                    );
                    self.dirty_tree.mark_mutation(
                        &self.tree,
                        &self.boundary_map,
                        id,
                        MutationKind::FontChanged,
                    );
                }
            }
        }
        epoch
    }

    // ------------------------------------------------------------------------
    // Layout Execution Passes (Full & Incremental)
    // ------------------------------------------------------------------------

    /// Forces a complete uncached layout from the document root, populating all
    /// intrinsic and fragment caches.
    pub fn layout_full(&mut self) -> IncrementalLayoutReport {
        self.fragment_cache.clear();
        self.intrinsic_cache.clear();
        if self.config.enable_relayout_boundaries {
            self.boundary_map.recompute_all(&self.tree);
        }
        if let Some(root_id) = self.tree.root() {
            self.dirty_tree.clear_all();
            self.dirty_tree.mark_subtree_dirty(&self.tree, root_id);
        }
        let mut report = self.layout_incremental();
        report.pass_kind = LayoutPassKind::FullInitial;
        report.root_relayout_avoided = false;
        report
    }

    /// Runs a minimal incremental layout pass over only the scheduled dirty roots.
    pub fn layout_incremental(&mut self) -> IncrementalLayoutReport {
        let total_tree_nodes = self.tree.len() as u32;
        let Some(doc_root) = self.tree.root() else {
            return IncrementalLayoutReport {
                generation: self.generation,
                pass_kind: LayoutPassKind::NoOpClean,
                total_tree_nodes: 0,
                nodes_laid_out: 0,
                nodes_skipped: 0,
                positioned_fast_path_nodes: 0,
                simplified_layout_nodes: 0,
                fragment_cache_hits: 0,
                fragment_cache_misses: 0,
                intrinsic_cache_hits: 0,
                intrinsic_cache_misses: 0,
                relayout_roots_processed: Vec::new(),
                root_relayout_avoided: true,
                boundary_escalations: 0,
            };
        };

        if self.dirty_tree.is_clean() {
            self.cumulative_stats.total_passes += 1;
            self.cumulative_stats.noop_passes += 1;
            self.cumulative_stats.total_nodes_skipped += u64::from(total_tree_nodes);
            return IncrementalLayoutReport {
                generation: self.generation,
                pass_kind: LayoutPassKind::NoOpClean,
                total_tree_nodes,
                nodes_laid_out: 0,
                nodes_skipped: total_tree_nodes,
                positioned_fast_path_nodes: 0,
                simplified_layout_nodes: 0,
                fragment_cache_hits: 0,
                fragment_cache_misses: 0,
                intrinsic_cache_hits: 0,
                intrinsic_cache_misses: 0,
                relayout_roots_processed: Vec::new(),
                root_relayout_avoided: true,
                boundary_escalations: 0,
            };
        }

        self.generation = self.generation.next();
        let frag_before = self.fragment_cache.stats();
        let intr_before = self.intrinsic_cache.stats();

        let scheduled = if self.config.enable_relayout_boundaries {
            self.dirty_tree
                .collect_relayout_roots(&self.tree, &self.boundary_map)
        } else {
            // Boundaries disabled: always start from document root.
            let root_flags = self.dirty_tree.flags(doc_root);
            vec![ScheduledRelayoutRoot {
                root_id: doc_root,
                depth: 0,
                is_boundary: false,
                positioned_only: root_flags.is_positioned_only(),
                simplified_only: root_flags.is_simplified_only(),
            }]
        };

        let mut root_reports = Vec::with_capacity(scheduled.len());
        let mut total_laid_out: u32 = 0;
        let mut total_positioned_fast: u32 = 0;
        let mut total_simplified: u32 = 0;
        let mut boundary_escalations: u32 = 0;
        let mut root_was_laid_out = false;

        // Pending roots queue (supports boundary escalation if a boundary's outer size changes).
        let mut queue: Vec<ScheduledRelayoutRoot> = scheduled;
        let mut processed_set: HashSet<LayoutNodeId> = HashSet::new();

        let mut q_idx = 0usize;
        while q_idx < queue.len() {
            let sched = queue[q_idx];
            q_idx += 1;

            if !processed_set.insert(sched.root_id) {
                continue;
            }
            if self.tree.get(sched.root_id).is_none() {
                continue;
            }
            // Re-check current flags (an earlier outer root may have already cleaned this root).
            let current_flags = self.dirty_tree.flags(sched.root_id);
            if current_flags.is_clean() {
                continue;
            }

            let root_report = if self.config.enable_positioned_fast_path
                && current_flags.is_positioned_only()
            {
                self.run_positioned_fast_path(sched.root_id, sched.is_boundary)
            } else if self.config.enable_simplified_layout && current_flags.is_simplified_only() {
                self.run_simplified_layout_path(sched.root_id, sched.is_boundary)
            } else {
                if sched.root_id == doc_root {
                    root_was_laid_out = true;
                }
                let mut rep = self.run_subtree_layout_iterative(sched.root_id, sched.is_boundary);

                // Boundary escalation check: if a relayout boundary's outer border-box size
                // changed (e.g., due to a mutation on the boundary itself), escalate to parent!
                if rep.is_boundary && rep.outer_size_changed {
                    if let Some(parent_id) = self.tree.get(sched.root_id).and_then(|n| n.parent) {
                        rep.escalated_to_parent = true;
                        boundary_escalations += 1;
                        self.fragment_cache.invalidate_ancestors_to_boundary(
                            &self.tree,
                            &self.boundary_map,
                            parent_id,
                            false,
                        );
                        let prop = self.dirty_tree.propagate_dirty(
                            &self.tree,
                            &self.boundary_map,
                            parent_id,
                            LayoutDirtyFlags::NEEDS_SELF_LAYOUT
                                | LayoutDirtyFlags::NEEDS_CHILD_LAYOUT,
                            LayoutDirtyFlags::NEEDS_CHILD_LAYOUT,
                            false,
                        );
                        if prop.scheduled_root.is_valid() {
                            let esc_depth = self
                                .tree
                                .get(prop.scheduled_root)
                                .map(|n| n.depth)
                                .unwrap_or(0);
                            queue.push(ScheduledRelayoutRoot {
                                root_id: prop.scheduled_root,
                                depth: esc_depth,
                                is_boundary: self.boundary_map.is_boundary(prop.scheduled_root),
                                positioned_only: false,
                                simplified_only: false,
                            });
                        }
                    }
                }
                rep
            };

            total_laid_out = total_laid_out.saturating_add(root_report.nodes_laid_out);
            total_positioned_fast =
                total_positioned_fast.saturating_add(root_report.positioned_fast_path_nodes);
            total_simplified = total_simplified.saturating_add(root_report.simplified_nodes);
            root_reports.push(root_report);
        }

        self.dirty_tree.clear_scheduled_roots();

        let frag_after = self.fragment_cache.stats();
        let intr_after = self.intrinsic_cache.stats();
        let frag_hits = frag_after
            .total_hits()
            .saturating_sub(frag_before.total_hits());
        let frag_misses = frag_after.misses.saturating_sub(frag_before.misses);
        let intr_hits = intr_after.hits.saturating_sub(intr_before.hits);
        let intr_misses = intr_after.misses.saturating_sub(intr_before.misses);

        let total_touched = total_laid_out
            .saturating_add(total_positioned_fast)
            .saturating_add(total_simplified)
            .min(total_tree_nodes);
        let nodes_skipped = total_tree_nodes.saturating_sub(total_touched);

        let pass_kind = if total_laid_out == 0 && total_positioned_fast > 0 {
            LayoutPassKind::PositionedOnlyFastPath
        } else if total_laid_out == 0 && total_simplified > 0 {
            LayoutPassKind::SimplifiedLayout
        } else if !root_was_laid_out {
            LayoutPassKind::BoundarySubtree
        } else {
            LayoutPassKind::RootIncremental
        };

        self.cumulative_stats.total_passes += 1;
        match pass_kind {
            LayoutPassKind::NoOpClean => self.cumulative_stats.noop_passes += 1,
            LayoutPassKind::PositionedOnlyFastPath => {
                self.cumulative_stats.positioned_fast_passes += 1;
            }
            LayoutPassKind::SimplifiedLayout => self.cumulative_stats.simplified_passes += 1,
            LayoutPassKind::BoundarySubtree => {
                self.cumulative_stats.boundary_isolated_passes += 1;
            }
            LayoutPassKind::RootIncremental | LayoutPassKind::FullInitial => {
                self.cumulative_stats.root_passes += 1;
            }
        }
        self.cumulative_stats.total_nodes_laid_out += u64::from(total_laid_out);
        self.cumulative_stats.total_nodes_skipped += u64::from(nodes_skipped);
        self.cumulative_stats.total_boundary_escalations += u64::from(boundary_escalations);

        IncrementalLayoutReport {
            generation: self.generation,
            pass_kind,
            total_tree_nodes,
            nodes_laid_out: total_laid_out,
            nodes_skipped,
            positioned_fast_path_nodes: total_positioned_fast,
            simplified_layout_nodes: total_simplified,
            fragment_cache_hits: frag_hits,
            fragment_cache_misses: frag_misses,
            intrinsic_cache_hits: intr_hits,
            intrinsic_cache_misses: intr_misses,
            relayout_roots_processed: root_reports,
            root_relayout_avoided: !root_was_laid_out,
            boundary_escalations,
        }
    }

    /// Fast path for `NeedsPositionedLayout`: walks only positioned-dirty branches
    /// iteratively, recomputing out-of-flow box coordinates against their containing
    /// block and translating their descendants without touching any flow siblings.
    fn run_positioned_fast_path(
        &mut self,
        root_id: LayoutNodeId,
        is_boundary: bool,
    ) -> RelayoutRootReport {
        let mut moved_count: u32 = 0;
        let mut skipped_count: u32 = 0;

        // Explicit stack of (node_id, containing_block_rect)
        let root_cb = self.find_containing_block_rect(root_id);
        let mut stack: Vec<(LayoutNodeId, Rect)> = vec![(root_id, root_cb)];

        while let Some((curr_id, cb_rect)) = stack.pop() {
            let flags = self.dirty_tree.flags(curr_id);
            if !flags.contains(LayoutDirtyFlags::NEEDS_POSITIONED_LAYOUT) {
                if let Some(node) = self.tree.get(curr_id) {
                    skipped_count = skipped_count.saturating_add(node.subtree_size);
                }
                continue;
            }

            let Some(node_snapshot) = self.tree.get(curr_id).cloned() else {
                continue;
            };

            if node_snapshot.style.is_out_of_flow() {
                let effective_cb = if matches!(node_snapshot.style.position, Position::Fixed) {
                    Rect::new(0.0, 0.0, self.viewport_width, self.viewport_height)
                } else {
                    cb_rect
                };

                let old_x = node_snapshot.geometry.content_x;
                let old_y = node_snapshot.geometry.content_y;
                let (new_x, new_y) = compute_positioned_origin(
                    &node_snapshot.style,
                    node_snapshot.geometry,
                    effective_cb,
                );
                let dx = new_x - old_x;
                let dy = new_y - old_y;

                if dx.abs() > 1.0e-5 || dy.abs() > 1.0e-5 {
                    self.translate_subtree_iterative(curr_id, dx, dy);
                }
                if let Some(n) = self.tree.get_mut(curr_id) {
                    n.last_layout_generation = self.generation;
                }
                moved_count = moved_count.saturating_add(1);
                self.dirty_tree.clear_node(curr_id);

                // Continue checking nested positioned-dirty descendants inside this box.
                let next_cb = self
                    .tree
                    .get(curr_id)
                    .map(|n| {
                        Rect::new(
                            n.geometry.content_x - n.geometry.padding.left,
                            n.geometry.content_y - n.geometry.padding.top,
                            n.geometry.content_width
                                + n.geometry.padding.left
                                + n.geometry.padding.right,
                            n.geometry.content_height
                                + n.geometry.padding.top
                                + n.geometry.padding.bottom,
                        )
                    })
                    .unwrap_or(effective_cb);

                for &ch in node_snapshot.children.iter().rev() {
                    if self
                        .dirty_tree
                        .flags(ch)
                        .contains(LayoutDirtyFlags::NEEDS_POSITIONED_LAYOUT)
                    {
                        stack.push((ch, next_cb));
                    } else if let Some(cn) = self.tree.get(ch) {
                        skipped_count = skipped_count.saturating_add(cn.subtree_size);
                    }
                }
            } else {
                // Container along the positioned-dirty path: do not re-layout its flow!
                self.dirty_tree.clear_node(curr_id);
                let next_cb = if node_snapshot.style.is_positioned_containing_block() {
                    Rect::new(
                        node_snapshot.geometry.content_x - node_snapshot.geometry.padding.left,
                        node_snapshot.geometry.content_y - node_snapshot.geometry.padding.top,
                        node_snapshot.geometry.content_width
                            + node_snapshot.geometry.padding.left
                            + node_snapshot.geometry.padding.right,
                        node_snapshot.geometry.content_height
                            + node_snapshot.geometry.padding.top
                            + node_snapshot.geometry.padding.bottom,
                    )
                } else {
                    cb_rect
                };

                for &ch in node_snapshot.children.iter().rev() {
                    if self
                        .dirty_tree
                        .flags(ch)
                        .contains(LayoutDirtyFlags::NEEDS_POSITIONED_LAYOUT)
                    {
                        stack.push((ch, next_cb));
                    } else if let Some(cn) = self.tree.get(ch) {
                        skipped_count = skipped_count.saturating_add(cn.subtree_size);
                    }
                }
            }
        }

        RelayoutRootReport {
            root_id,
            pass_kind: LayoutPassKind::PositionedOnlyFastPath,
            is_boundary,
            nodes_laid_out: 0,
            nodes_skipped: skipped_count,
            positioned_fast_path_nodes: moved_count,
            simplified_nodes: 0,
            fragment_cache_hits: 0,
            fragment_cache_misses: 0,
            outer_size_changed: false,
            escalated_to_parent: false,
        }
    }

    /// Simplified layout pass for `NeedsSimplifiedLayout` / `NeedsOverflowRecalc`:
    /// recomputes overflow extents bottom-up along dirty branches without full flow layout.
    fn run_simplified_layout_path(
        &mut self,
        root_id: LayoutNodeId,
        is_boundary: bool,
    ) -> RelayoutRootReport {
        let mut simplified_nodes: u32 = 0;
        let mut skipped_nodes: u32 = 0;
        let mut stack: Vec<(LayoutNodeId, bool)> = vec![(root_id, false)];

        while let Some((curr_id, expanded)) = stack.pop() {
            let flags = self.dirty_tree.flags(curr_id);
            if !expanded {
                if flags.is_clean() {
                    if let Some(n) = self.tree.get(curr_id) {
                        skipped_nodes = skipped_nodes.saturating_add(n.subtree_size);
                    }
                    continue;
                }
                stack.push((curr_id, true));
                if let Some(node) = self.tree.get(curr_id) {
                    for &ch in node.children.iter().rev() {
                        if !self.dirty_tree.flags(ch).is_clean() {
                            stack.push((ch, false));
                        } else if let Some(cn) = self.tree.get(ch) {
                            skipped_nodes = skipped_nodes.saturating_add(cn.subtree_size);
                        }
                    }
                }
            } else {
                let (max_ov_w, max_ov_h) = self.compute_overflow_extents(curr_id);
                if let Some(node) = self.tree.get_mut(curr_id) {
                    node.geometry.overflow_width = max_ov_w;
                    node.geometry.overflow_height = max_ov_h;
                    node.last_layout_generation = self.generation;
                }
                self.dirty_tree.clear_node(curr_id);
                simplified_nodes = simplified_nodes.saturating_add(1);
            }
        }

        RelayoutRootReport {
            root_id,
            pass_kind: LayoutPassKind::SimplifiedLayout,
            is_boundary,
            nodes_laid_out: 0,
            nodes_skipped: skipped_nodes,
            positioned_fast_path_nodes: 0,
            simplified_nodes,
            fragment_cache_hits: 0,
            fragment_cache_misses: 0,
            outer_size_changed: false,
            escalated_to_parent: false,
        }
    }

    /// Iterative two-phase subtree layout engine starting at `root_id`.
    ///
    /// Uses an explicit stack (`Vec<NodeLayoutFrame>`) with zero recursion so arbitrarily
    /// deep trees never overflow the call stack. Clean children whose [`ConstraintSpace`]
    /// hits [`LayoutFragmentCache`] skip their entire subtree in `O(1)`.
    fn run_subtree_layout_iterative(
        &mut self,
        root_id: LayoutNodeId,
        is_boundary: bool,
    ) -> RelayoutRootReport {
        let frag_before = self.fragment_cache.stats();
        let old_border_size = self
            .tree
            .get(root_id)
            .map(|n| n.geometry.border_size())
            .unwrap_or((0.0, 0.0));

        let (root_space, root_origin_x, root_origin_y) = self.build_root_constraint_space(root_id);

        let mut nodes_laid_out: u32 = 0;
        let mut nodes_skipped: u32 = 0;

        let initial_frame = self.prepare_node_frame(root_id, root_space, root_origin_x, root_origin_y);
        let mut stack: Vec<NodeLayoutFrame> = vec![initial_frame];

        while let Some(mut frame) = stack.pop() {
            let node_id = frame.node_id;
            let Some(node_snapshot) = self.tree.get(node_id).cloned() else {
                continue;
            };

            if !frame.children_dispatched {
                // Check if this non-root node is clean and hits the fragment cache!
                let node_flags = self.dirty_tree.flags(node_id);
                let cache_eligible = self.config.enable_fragment_cache
                    && node_id != root_id
                    && node_flags.is_clean();

                if cache_eligible {
                    if let Some((cached, _hit_kind)) =
                        self.fragment_cache.lookup(node_id, frame.space)
                    {
                        let cached_geom = cached.geometry;
                        let subtree_count = cached.subtree_node_count;
                        let dx = frame.origin_x - cached_geom.content_x;
                        let dy = frame.origin_y - cached_geom.content_y;

                        if dx.abs() > 1.0e-5 || dy.abs() > 1.0e-5 {
                            self.translate_subtree_iterative(node_id, dx, dy);
                        }
                        nodes_skipped = nodes_skipped.saturating_add(subtree_count);
                        continue;
                    }
                }

                // Display: none collapses to zero geometry and skips descendants.
                if matches!(node_snapshot.style.display, Display::None) {
                    if let Some(n) = self.tree.get_mut(node_id) {
                        n.geometry = ComputedBoxGeometry::default();
                        n.last_layout_generation = self.generation;
                    }
                    self.dirty_tree.clear_subtree(&self.tree, node_id);
                    nodes_laid_out = nodes_laid_out.saturating_add(1);
                    continue;
                }

                // Push post-order assembly frame.
                frame.children_dispatched = true;
                let content_w = frame.resolved_content_width;
                let def_h = frame.definite_content_height;
                let child_count = node_snapshot.children.len();

                // Pre-compute flex/grid item track sizes if applicable.
                let (forced_ws, forced_hs) =
                    self.compute_container_child_tracks(&node_snapshot, content_w, def_h);
                frame.child_forced_widths = forced_ws;
                frame.child_forced_heights = forced_hs;

                // Clone forced arrays before pushing frame.
                let child_fw = frame.child_forced_widths.clone();
                let child_fh = frame.child_forced_heights.clone();
                let parent_origin_x = frame.origin_x;
                let parent_origin_y = frame.origin_y;
                let parent_wm = node_snapshot.style.writing_mode;
                let parent_bfc = node_snapshot.style.establishes_bfc();
                let parent_floats = if parent_bfc {
                    FloatExclusionSignature::EMPTY
                } else {
                    frame.space.floats_signature
                };

                stack.push(frame);

                // Dispatch children in reverse so they pop in document order.
                if child_count > 0 {
                    let mut child_frames = Vec::with_capacity(child_count);
                    for (idx, &child_id) in node_snapshot.children.iter().enumerate() {
                        let Some(child_node) = self.tree.get(child_id) else {
                            continue;
                        };
                        let fw = child_fw.get(idx).copied().flatten();
                        let fh = child_fh.get(idx).copied().flatten();

                        let mut child_space = ConstraintSpace {
                            available_inline_q4: QuantizedPx::from_f32(fw.unwrap_or(content_w)),
                            available_block_q4: QuantizedPx::from_option_f32(fh.or(def_h)),
                            percentage_base_inline_q4: QuantizedPx::from_f32(content_w),
                            percentage_base_block_q4: QuantizedPx::from_option_f32(def_h),
                            writing_mode: child_node.style.writing_mode,
                            floats_signature: if child_node.style.is_out_of_flow()
                                || child_node.style.establishes_bfc()
                            {
                                FloatExclusionSignature::EMPTY
                            } else {
                                parent_floats
                            },
                            is_fixed_inline_size: fw.is_some(),
                            is_fixed_block_size: fh.is_some(),
                            is_shrink_to_fit: child_node.style.shrink_to_fit,
                        };
                        if child_node.style.writing_mode != parent_wm {
                            // Orthogonal writing mode: swap available axes.
                            child_space.available_inline_q4 =
                                QuantizedPx::from_option_f32(def_h.or(Some(content_w)));
                        }

                        // Tentative origin (refined during parent's post-order assembly).
                        let c_origin_x = parent_origin_x
                            + child_node.style.margin.left
                            + child_node.style.border.left
                            + child_node.style.padding.left;
                        let c_origin_y = parent_origin_y
                            + child_node.style.margin.top
                            + child_node.style.border.top
                            + child_node.style.padding.top;

                        child_frames.push(self.prepare_node_frame(
                            child_id,
                            child_space,
                            c_origin_x,
                            c_origin_y,
                        ));
                    }
                    for cf in child_frames.into_iter().rev() {
                        stack.push(cf);
                    }
                }
            } else {
                // Post-order assembly: position children, finalize height, store in fragment cache.
                let assembled = self.assemble_node_geometry(&node_snapshot, &frame);
                nodes_laid_out = nodes_laid_out.saturating_add(1);

                if let Some(n) = self.tree.get_mut(node_id) {
                    n.geometry = assembled.geometry;
                    n.last_layout_generation = self.generation;
                }
                self.dirty_tree.clear_node(node_id);

                if self.config.enable_fragment_cache {
                    self.fragment_cache.store(node_id, assembled);
                }
            }
        }

        let new_border_size = self
            .tree
            .get(root_id)
            .map(|n| n.geometry.border_size())
            .unwrap_or((0.0, 0.0));
        let outer_size_changed = (new_border_size.0 - old_border_size.0).abs()
            > SIZE_CHANGE_EPSILON_PX
            || (new_border_size.1 - old_border_size.1).abs() > SIZE_CHANGE_EPSILON_PX;

        let frag_after = self.fragment_cache.stats();
        let hits = frag_after
            .total_hits()
            .saturating_sub(frag_before.total_hits());
        let misses = frag_after.misses.saturating_sub(frag_before.misses);

        RelayoutRootReport {
            root_id,
            pass_kind: if is_boundary {
                LayoutPassKind::BoundarySubtree
            } else {
                LayoutPassKind::RootIncremental
            },
            is_boundary,
            nodes_laid_out,
            nodes_skipped,
            positioned_fast_path_nodes: 0,
            simplified_nodes: 0,
            fragment_cache_hits: hits,
            fragment_cache_misses: misses,
            outer_size_changed,
            escalated_to_parent: false,
        }
    }

    /// Computes the [`ConstraintSpace`] and content origin for a scheduled relayout root.
    fn build_root_constraint_space(&self, root_id: LayoutNodeId) -> (ConstraintSpace, f32, f32) {
        if self.tree.root() == Some(root_id) {
            let style = self
                .tree
                .get(root_id)
                .map(|n| &n.style)
                .cloned()
                .unwrap_or_default();
            let space = ConstraintSpace::definite(self.viewport_width, self.viewport_height)
                .with_writing_mode(style.writing_mode);
            let ox = style.margin.left + style.border.left + style.padding.left;
            let oy = style.margin.top + style.border.top + style.padding.top;
            return (space, ox, oy);
        }

        // For an inner relayout boundary, reuse its cached constraint space and current origin.
        if let Some(latest) = self.fragment_cache.latest_for_node(root_id) {
            let geom = self
                .tree
                .get(root_id)
                .map(|n| n.geometry)
                .unwrap_or(latest.geometry);
            return (latest.constraint_space, geom.content_x, geom.content_y);
        }

        // Fallback: derive constraint space from parent's computed geometry.
        let node = self.tree.get(root_id);
        let parent_geom = node
            .and_then(|n| n.parent)
            .and_then(|p| self.tree.get(p))
            .map(|p| p.geometry);
        let (avail_w, avail_h) = match parent_geom {
            Some(pg) => (pg.content_width, Some(pg.content_height)),
            None => (self.viewport_width, Some(self.viewport_height)),
        };
        let space = ConstraintSpace {
            available_inline_q4: QuantizedPx::from_f32(avail_w),
            available_block_q4: QuantizedPx::from_option_f32(avail_h),
            percentage_base_inline_q4: QuantizedPx::from_f32(avail_w),
            percentage_base_block_q4: QuantizedPx::from_option_f32(avail_h),
            writing_mode: node
                .map(|n| n.style.writing_mode)
                .unwrap_or(WritingModeKey::HORIZONTAL_LTR),
            floats_signature: FloatExclusionSignature::EMPTY,
            is_fixed_inline_size: false,
            is_fixed_block_size: false,
            is_shrink_to_fit: false,
        };
        let geom = node.map(|n| n.geometry).unwrap_or_default();
        (space, geom.content_x, geom.content_y)
    }

    /// Prepares the pre-order [`NodeLayoutFrame`] by resolving inline width and definite height.
    fn prepare_node_frame(
        &mut self,
        node_id: LayoutNodeId,
        space: ConstraintSpace,
        origin_x: f32,
        origin_y: f32,
    ) -> NodeLayoutFrame {
        let Some(node) = self.tree.get(node_id).cloned() else {
            return NodeLayoutFrame {
                node_id,
                space,
                origin_x,
                origin_y,
                resolved_content_width: 0.0,
                definite_content_height: None,
                depends_on_block_axis: false,
                children_dispatched: false,
                child_forced_widths: Vec::new(),
                child_forced_heights: Vec::new(),
            };
        };

        let avail_w = space.available_inline_q4.to_f32_or_zero();
        let pct_w = space.percentage_base_inline_q4.to_option_f32();
        let pct_h = space.percentage_base_block_q4.to_option_f32();
        let h_chrome = node.style.horizontal_chrome();
        let v_chrome = node.style.vertical_chrome();
        let h_margin = node.style.horizontal_margin();

        let mut depends_on_block_axis =
            node.style.height.is_percentage() || node.style.min_height.is_percentage() || node.style.max_height.is_percentage();

        let resolved_w = if space.is_fixed_inline_size {
            (avail_w - h_chrome).max(0.0)
        } else if let Some(spec_w) = node.style.width.resolve(pct_w) {
            match node.style.box_sizing {
                BoxSizingMode::BorderBox => (spec_w - h_chrome).max(0.0),
                BoxSizingMode::ContentBox => spec_w,
            }
        } else if node.style.is_text {
            let mm = self.measure_intrinsic(node_id, space.available_block_q4.to_option_f32());
            mm.max_content_inline.min(avail_w.max(mm.min_content_inline))
        } else if node.style.is_replaced {
            node.replaced_intrinsic.map(|(w, _)| w).unwrap_or(300.0)
        } else if space.is_shrink_to_fit
            || node.style.shrink_to_fit
            || matches!(
                node.style.display,
                Display::InlineBlock | Display::InlineFlex | Display::InlineGrid
            )
        {
            let mm = self.measure_intrinsic(node_id, space.available_block_q4.to_option_f32());
            (mm.shrink_to_fit(avail_w) - h_chrome - h_margin.max(0.0)).max(0.0)
        } else if node.style.containment.has_size() {
            0.0
        } else {
            (avail_w - h_chrome - h_margin).max(0.0)
        };

        let mut clamped_w = resolved_w;
        if let Some(max_w) = node.style.max_width.resolve(pct_w) {
            let cw = match node.style.box_sizing {
                BoxSizingMode::BorderBox => (max_w - h_chrome).max(0.0),
                BoxSizingMode::ContentBox => max_w,
            };
            clamped_w = clamped_w.min(cw);
        }
        if let Some(min_w) = node.style.min_width.resolve(pct_w) {
            let cw = match node.style.box_sizing {
                BoxSizingMode::BorderBox => (min_w - h_chrome).max(0.0),
                BoxSizingMode::ContentBox => min_w,
            };
            clamped_w = clamped_w.max(cw);
        }

        let definite_h = if space.is_fixed_block_size && space.available_block_q4.is_definite() {
            depends_on_block_axis = true;
            Some((space.available_block_q4.to_f32_or_zero() - v_chrome).max(0.0))
        } else if let Some(spec_h) = node.style.height.resolve(pct_h) {
            Some(match node.style.box_sizing {
                BoxSizingMode::BorderBox => (spec_h - v_chrome).max(0.0),
                BoxSizingMode::ContentBox => spec_h,
            })
        } else {
            None
        };

        NodeLayoutFrame {
            node_id,
            space,
            origin_x: sanitize_px(origin_x),
            origin_y: sanitize_px(origin_y),
            resolved_content_width: sanitize_non_negative_px(clamped_w),
            definite_content_height: definite_h.map(sanitize_non_negative_px),
            depends_on_block_axis,
            children_dispatched: false,
            child_forced_widths: Vec::new(),
            child_forced_heights: Vec::new(),
        }
    }

    /// Computes pre-allocated child track sizes for Flex and Grid containers using
    /// memoized [`IntrinsicSizeCache`] queries.
    fn compute_container_child_tracks(
        &mut self,
        parent: &IncrementalLayoutNode,
        content_width: f32,
        definite_height: Option<f32>,
    ) -> (Vec<Option<f32>>, Vec<Option<f32>>) {
        let count = parent.children.len();
        if count == 0 {
            return (Vec::new(), Vec::new());
        }

        // Grid container: divide content_width evenly across `grid_columns`.
        if matches!(parent.style.display, Display::Grid | Display::InlineGrid) {
            let cols = parent.style.grid_columns.max(1) as usize;
            let total_gap = parent.style.gap_inline * (cols.saturating_sub(1) as f32);
            let col_w = ((content_width - total_gap).max(0.0)) / (cols as f32);
            let mut ws = vec![None; count];
            let hs = vec![None; count];
            for (idx, &cid) in parent.children.iter().enumerate() {
                if let Some(cn) = self.tree.get(cid) {
                    if !cn.style.is_out_of_flow() && !matches!(cn.style.display, Display::None) {
                        ws[idx] = Some(col_w);
                    }
                }
            }
            return (ws, hs);
        }

        // Row Flex container: distribute free space by `flex_grow` / `flex_shrink` using intrinsic bases.
        if matches!(parent.style.display, Display::Flex | Display::InlineFlex)
            && matches!(parent.style.flex_axis, FlexAxis::Row)
        {
            let mut ws = vec![None; count];
            let hs = vec![definite_height; count];
            let mut flow_indices = Vec::new();
            let mut base_sizes = Vec::new();
            let mut total_base: f32 = 0.0;
            let mut total_grow: f32 = 0.0;
            let mut total_shrink: f32 = 0.0;

            for (idx, &cid) in parent.children.iter().enumerate() {
                let Some(cn) = self.tree.get(cid).cloned() else {
                    continue;
                };
                if cn.style.is_out_of_flow() || matches!(cn.style.display, Display::None) {
                    continue;
                }
                let base = if let Some(w) = cn.style.width.resolve(Some(content_width)) {
                    w + cn.style.horizontal_chrome()
                } else {
                    self.measure_intrinsic(cid, definite_height).max_content_inline
                };
                flow_indices.push(idx);
                base_sizes.push((base, cn.style.flex_grow.max(0.0), cn.style.flex_shrink.max(0.0)));
                total_base += base;
                total_grow += cn.style.flex_grow.max(0.0);
                total_shrink += cn.style.flex_shrink.max(0.0);
            }

            let gap_total = parent.style.gap_inline * (flow_indices.len().saturating_sub(1) as f32);
            let free_space = content_width - total_base - gap_total;

            for (i, &child_idx) in flow_indices.iter().enumerate() {
                let (base, grow, shrink) = base_sizes[i];
                let target = if free_space > 0.0 && total_grow > 0.0 {
                    base + free_space * (grow / total_grow)
                } else if free_space < 0.0 && total_shrink > 0.0 {
                    (base + free_space * (shrink / total_shrink)).max(0.0)
                } else {
                    base
                };
                ws[child_idx] = Some(sanitize_non_negative_px(target));
            }
            return (ws, hs);
        }

        (Vec::new(), Vec::new())
    }

    /// Post-order geometry assembly for `node`: places flow children, places out-of-flow
    /// positioned children, computes final height & overflow, and builds [`CachedLayoutResult`].
    fn assemble_node_geometry(
        &mut self,
        node: &IncrementalLayoutNode,
        frame: &NodeLayoutFrame,
    ) -> CachedLayoutResult {
        let mut child_offsets = Vec::with_capacity(node.children.len());
        let mut cursor_x = frame.origin_x;
        let mut cursor_y = frame.origin_y;
        let mut max_child_right = frame.origin_x + frame.resolved_content_width;
        let mut max_child_bottom = frame.origin_y;
        let mut flow_block_end: f32 = 0.0;
        let mut has_positioned_descendants = false;
        let mut depends_on_block_axis = frame.depends_on_block_axis;

        let is_row_flex = matches!(node.style.display, Display::Flex | Display::InlineFlex)
            && matches!(node.style.flex_axis, FlexAxis::Row);
        let is_grid = matches!(node.style.display, Display::Grid | Display::InlineGrid);
        let grid_cols = node.style.grid_columns.max(1) as usize;
        let mut grid_col_idx: usize = 0;
        let mut grid_row_max_h: f32 = 0.0;
        let mut flow_child_seen = false;

        // First pass: position in-flow children.
        let mut oof_children = Vec::new();
        for &child_id in &node.children {
            let Some(child_node) = self.tree.get(child_id).cloned() else {
                continue;
            };
            if matches!(child_node.style.display, Display::None) {
                continue;
            }
            if child_node.style.is_out_of_flow() {
                has_positioned_descendants = true;
                oof_children.push(child_id);
                continue;
            }
            if let Some(child_cached) = self.fragment_cache.latest_for_node(child_id) {
                depends_on_block_axis |= child_cached.depends_on_block_axis;
                has_positioned_descendants |= child_cached.has_positioned_descendants;
            }

            let (cb_w, cb_h) = child_node.geometry.border_size();
            let (cm_w, cm_h) = child_node.geometry.margin_size();

            let (target_content_x, target_content_y) = if is_row_flex {
                if flow_child_seen {
                    cursor_x += node.style.gap_inline;
                }
                let tx = cursor_x
                    + child_node.style.margin.left
                    + child_node.style.border.left
                    + child_node.style.padding.left;
                let ty = frame.origin_y
                    + child_node.style.margin.top
                    + child_node.style.border.top
                    + child_node.style.padding.top;
                cursor_x += cm_w;
                flow_block_end = flow_block_end.max(cm_h);
                (tx, ty)
            } else if is_grid {
                if grid_col_idx >= grid_cols {
                    grid_col_idx = 0;
                    cursor_x = frame.origin_x;
                    cursor_y += grid_row_max_h + node.style.gap_block;
                    grid_row_max_h = 0.0;
                } else if grid_col_idx > 0 {
                    cursor_x += node.style.gap_inline;
                }
                let tx = cursor_x
                    + child_node.style.margin.left
                    + child_node.style.border.left
                    + child_node.style.padding.left;
                let ty = cursor_y
                    + child_node.style.margin.top
                    + child_node.style.border.top
                    + child_node.style.padding.top;
                cursor_x += cm_w;
                grid_row_max_h = grid_row_max_h.max(cm_h);
                grid_col_idx += 1;
                flow_block_end = (cursor_y - frame.origin_y) + grid_row_max_h;
                (tx, ty)
            } else {
                // Standard block flow stacking.
                if flow_child_seen {
                    cursor_y += node.style.gap_block;
                }
                let tx = frame.origin_x
                    + child_node.style.margin.left
                    + child_node.style.border.left
                    + child_node.style.padding.left;
                let ty = cursor_y
                    + child_node.style.margin.top
                    + child_node.style.border.top
                    + child_node.style.padding.top;
                cursor_y += cm_h;
                flow_block_end = cursor_y - frame.origin_y;
                (tx, ty)
            };

            flow_child_seen = true;

            let dx = target_content_x - child_node.geometry.content_x;
            let dy = target_content_y - child_node.geometry.content_y;
            if dx.abs() > 1.0e-5 || dy.abs() > 1.0e-5 {
                self.translate_subtree_iterative(child_id, dx, dy);
            }

            let child_right = target_content_x - child_node.style.padding.left
                - child_node.style.border.left
                + cb_w;
            let child_bottom = target_content_y - child_node.style.padding.top
                - child_node.style.border.top
                + cb_h;
            max_child_right = max_child_right.max(child_right);
            max_child_bottom = max_child_bottom.max(child_bottom);

            child_offsets.push(ChildFragmentOffset {
                child_id,
                offset_x: target_content_x - frame.origin_x,
                offset_y: target_content_y - frame.origin_y,
                border_width: cb_w,
                border_height: cb_h,
                is_out_of_flow: false,
            });
        }

        // Compute intrinsic content height for leaf / text / replaced / contained nodes.
        let intrinsic_content_h = if node.style.containment.has_size() {
            0.0
        } else if node.style.is_text {
            let mm = self.measure_intrinsic(node.id, frame.space.available_block_q4.to_option_f32());
            let avail = frame.resolved_content_width.max(1.0);
            let lines = if mm.max_content_inline <= avail {
                1.0
            } else {
                (mm.max_content_inline / avail).ceil().max(1.0)
            };
            lines * node.style.line_height.max(node.style.font_size)
        } else if node.style.is_replaced {
            node.replaced_intrinsic.map(|(_, h)| h).unwrap_or(150.0)
        } else {
            flow_block_end
        };

        let mut content_h = frame.definite_content_height.unwrap_or(intrinsic_content_h);
        let pct_h = frame.space.percentage_base_block_q4.to_option_f32();
        let v_chrome = node.style.vertical_chrome();
        if let Some(max_h) = node.style.max_height.resolve(pct_h) {
            let ch = match node.style.box_sizing {
                BoxSizingMode::BorderBox => (max_h - v_chrome).max(0.0),
                BoxSizingMode::ContentBox => max_h,
            };
            content_h = content_h.min(ch);
        }
        if let Some(min_h) = node.style.min_height.resolve(pct_h) {
            let ch = match node.style.box_sizing {
                BoxSizingMode::BorderBox => (min_h - v_chrome).max(0.0),
                BoxSizingMode::ContentBox => min_h,
            };
            content_h = content_h.max(ch);
        }
        content_h = sanitize_non_negative_px(content_h);

        let padding_box = Rect::new(
            frame.origin_x - node.style.padding.left,
            frame.origin_y - node.style.padding.top,
            frame.resolved_content_width + node.style.padding.left + node.style.padding.right,
            content_h + node.style.padding.top + node.style.padding.bottom,
        );

        // Second pass: position out-of-flow children relative to this padding box (or viewport).
        for child_id in oof_children {
            let Some(child_node) = self.tree.get(child_id).cloned() else {
                continue;
            };
            let cb = if matches!(child_node.style.position, Position::Fixed) {
                Rect::new(0.0, 0.0, self.viewport_width, self.viewport_height)
            } else {
                padding_box
            };
            let (new_x, new_y) = compute_positioned_origin(&child_node.style, child_node.geometry, cb);
            let dx = new_x - child_node.geometry.content_x;
            let dy = new_y - child_node.geometry.content_y;
            if dx.abs() > 1.0e-5 || dy.abs() > 1.0e-5 {
                self.translate_subtree_iterative(child_id, dx, dy);
            }
            let (cb_w, cb_h) = child_node.geometry.border_size();
            child_offsets.push(ChildFragmentOffset {
                child_id,
                offset_x: new_x - frame.origin_x,
                offset_y: new_y - frame.origin_y,
                border_width: cb_w,
                border_height: cb_h,
                is_out_of_flow: true,
            });
        }

        let overflow_w = (max_child_right - frame.origin_x).max(frame.resolved_content_width);
        let overflow_h = (max_child_bottom - frame.origin_y).max(content_h);
        let baseline = node.style.border.top + node.style.padding.top + content_h;

        let geometry = ComputedBoxGeometry {
            content_x: frame.origin_x,
            content_y: frame.origin_y,
            content_width: frame.resolved_content_width,
            content_height: content_h,
            padding: node.style.padding,
            border: node.style.border,
            margin: node.style.margin,
            overflow_width: sanitize_non_negative_px(overflow_w),
            overflow_height: sanitize_non_negative_px(overflow_h),
            baseline: sanitize_non_negative_px(baseline),
        };

        CachedLayoutResult {
            constraint_space: frame.space,
            geometry,
            intrinsic_block_size: sanitize_non_negative_px(intrinsic_content_h),
            child_offsets,
            depends_on_block_axis,
            has_positioned_descendants,
            subtree_node_count: node.subtree_size,
            generation: self.generation,
        }
    }

    /// Translates `root_id` and all of its descendants by `(dx, dy)` iteratively.
    fn translate_subtree_iterative(&mut self, root_id: LayoutNodeId, dx: f32, dy: f32) {
        let mut stack = vec![root_id];
        while let Some(curr) = stack.pop() {
            if let Some(node) = self.tree.get_mut(curr) {
                node.geometry.translate(dx, dy);
                for &ch in &node.children {
                    stack.push(ch);
                }
            }
        }
    }

    /// Finds the containing block rectangle for `node_id` iteratively.
    fn find_containing_block_rect(&self, node_id: LayoutNodeId) -> Rect {
        let mut cursor = self.tree.get(node_id).and_then(|n| n.parent);
        let mut hops = 0usize;
        while let Some(anc) = cursor {
            if hops > self.tree.slot_count() {
                break;
            }
            hops += 1;
            if let Some(anc_node) = self.tree.get(anc) {
                if anc_node.style.is_positioned_containing_block() {
                    return Rect::new(
                        anc_node.geometry.content_x - anc_node.geometry.padding.left,
                        anc_node.geometry.content_y - anc_node.geometry.padding.top,
                        anc_node.geometry.content_width
                            + anc_node.geometry.padding.left
                            + anc_node.geometry.padding.right,
                        anc_node.geometry.content_height
                            + anc_node.geometry.padding.top
                            + anc_node.geometry.padding.bottom,
                    );
                }
                cursor = anc_node.parent;
            } else {
                break;
            }
        }
        Rect::new(0.0, 0.0, self.viewport_width, self.viewport_height)
    }

    /// Computes scrollable overflow `(width, height)` for `node_id` from its direct children.
    fn compute_overflow_extents(&self, node_id: LayoutNodeId) -> (f32, f32) {
        let Some(node) = self.tree.get(node_id) else {
            return (0.0, 0.0);
        };
        let mut max_w = node.geometry.content_width;
        let mut max_h = node.geometry.content_height;
        for &ch in &node.children {
            if let Some(cn) = self.tree.get(ch) {
                let (bx, by) = cn.geometry.border_origin();
                let (bw, bh) = cn.geometry.border_size();
                let rel_r = (bx + bw) - node.geometry.content_x;
                let rel_b = (by + bh) - node.geometry.content_y;
                if rel_r > max_w {
                    max_w = rel_r;
                }
                if rel_b > max_h {
                    max_h = rel_b;
                }
            }
        }
        (
            sanitize_non_negative_px(max_w),
            sanitize_non_negative_px(max_h),
        )
    }

    /// Copies computed geometries from this engine back into a `nirvana_layout::LayoutBox`
    /// tree iteratively (assumes matching pre-order structure).
    pub fn sync_to_layout_box(&self, root_box: &mut LayoutBox) -> usize {
        let Some(root_id) = self.tree.root() else {
            return 0;
        };
        let mut updated = 0usize;
        let mut stack: Vec<(LayoutNodeId, &mut LayoutBox)> = vec![(root_id, root_box)];
        while let Some((node_id, lbox)) = stack.pop() {
            if let Some(node) = self.tree.get(node_id) {
                lbox.dimensions = node.geometry.to_dimensions();
                updated += 1;
                let pair_count = node.children.len().min(lbox.children.len());
                let mut pairs: Vec<(LayoutNodeId, &mut LayoutBox)> = node.children[..pair_count]
                    .iter()
                    .copied()
                    .zip(lbox.children[..pair_count].iter_mut())
                    .collect();
                for pair in pairs.drain(..).rev() {
                    stack.push(pair);
                }
            }
        }
        updated
    }

    /// Verifies post-layout invariants across the entire tree iteratively.
    ///
    /// Returns `Ok(())` if all invariants hold, or `Err(violations)` detailing any issues.
    pub fn verify_invariants(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        let Some(root_id) = self.tree.root() else {
            return Ok(());
        };
        if !self.dirty_tree.is_clean() {
            errors.push(format!(
                "dirty tree is not clean after layout: {} dirty nodes remain",
                self.dirty_tree.dirty_node_count()
            ));
        }
        let nodes = self.tree.preorder_from(root_id);
        for id in nodes {
            if let Some(node) = self.tree.get(id) {
                if !node.geometry.is_all_finite() {
                    errors.push(format!("node {id} has non-finite geometry"));
                }
                if node.geometry.content_width < 0.0 || node.geometry.content_height < 0.0 {
                    errors.push(format!(
                        "node {id} has negative content size ({}, {})",
                        node.geometry.content_width, node.geometry.content_height
                    ));
                }
                if !self.dirty_tree.flags(id).is_clean() {
                    errors.push(format!(
                        "node {id} still has dirty flags: {}",
                        self.dirty_tree.flags(id)
                    ));
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Computes the content-box `(x, y)` origin of an out-of-flow positioned box inside
/// its containing block `cb`.
fn compute_positioned_origin(
    style: &IncrementalNodeStyle,
    geom: ComputedBoxGeometry,
    cb: Rect,
) -> (f32, f32) {
    let (bw, bh) = geom.border_size();
    let x = if let Some(left) = style.offsets.left {
        cb.x() + left + style.margin.left + style.border.left + style.padding.left
    } else if let Some(right) = style.offsets.right {
        cb.x() + cb.width() - right - style.margin.right - bw + style.border.left + style.padding.left
    } else {
        geom.content_x
    };

    let y = if let Some(top) = style.offsets.top {
        cb.y() + top + style.margin.top + style.border.top + style.padding.top
    } else if let Some(bottom) = style.offsets.bottom {
        cb.y() + cb.height() - bottom - style.margin.bottom - bh + style.border.top + style.padding.top
    } else {
        geom.content_y
    };

    (sanitize_px(x), sanitize_px(y))
}
