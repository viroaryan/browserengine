//! W3C CSS Writing Modes Level 4 (`horizontal-tb`, `vertical-rl`, `vertical-lr`,
//! `sideways-rl`, `sideways-lr`) & Flow-Relative Logical Geometry Mapping.
#![forbid(unsafe_code)]

use crate::dimensions::EdgeSizes;

/// CSS `writing-mode` property (CSS Writing Modes Level 4 §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WritingMode {
    #[default]
    HorizontalTb,
    VerticalRl,
    VerticalLr,
    SidewaysRl,
    SidewaysLr,
}

/// Inline base direction (`direction: ltr | rtl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InlineDirection {
    #[default]
    Ltr,
    Rtl,
}

impl WritingMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "vertical-rl" => Self::VerticalRl,
            "vertical-lr" => Self::VerticalLr,
            "sideways-rl" => Self::SidewaysRl,
            "sideways-lr" => Self::SidewaysLr,
            _ => Self::HorizontalTb,
        }
    }

    pub fn is_vertical(self) -> bool {
        !matches!(self, Self::HorizontalTb)
    }

    /// True if block progression runs right-to-left (`vertical-rl`, `sideways-rl`).
    pub fn is_block_rtl(self) -> bool {
        matches!(self, Self::VerticalRl | Self::SidewaysRl)
    }

    /// True if inline progression runs bottom-to-top (`sideways-lr` with `ltr`).
    pub fn is_inline_inverted(self, dir: InlineDirection) -> bool {
        match self {
            Self::HorizontalTb => dir == InlineDirection::Rtl,
            Self::VerticalRl | Self::VerticalLr | Self::SidewaysRl => dir == InlineDirection::Rtl,
            Self::SidewaysLr => dir == InlineDirection::Ltr,
        }
    }
}

/// Flow-relative logical edges (`block-start`, `block-end`, `inline-start`, `inline-end`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LogicalEdges {
    pub block_start: f32,
    pub block_end: f32,
    pub inline_start: f32,
    pub inline_end: f32,
}

/// Flow-relative rectangle inside a containing block of physical `(cb_width, cb_height)`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LogicalRect {
    pub inline_start: f32,
    pub block_start: f32,
    pub inline_size: f32,
    pub block_size: f32,
}

/// Physical axis-aligned rectangle `(x, y, width, height)`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PhysicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Converts logical edges `(block_start, block_end, inline_start, inline_end)` into physical
/// `(top, right, bottom, left)` edges per CSS Logical Properties §2.
pub fn logical_to_physical_edges(
    wm: WritingMode,
    dir: InlineDirection,
    l: LogicalEdges,
) -> EdgeSizes {
    match (wm, dir) {
        (WritingMode::HorizontalTb, InlineDirection::Ltr) => EdgeSizes {
            top: l.block_start,
            bottom: l.block_end,
            left: l.inline_start,
            right: l.inline_end,
        },
        (WritingMode::HorizontalTb, InlineDirection::Rtl) => EdgeSizes {
            top: l.block_start,
            bottom: l.block_end,
            right: l.inline_start,
            left: l.inline_end,
        },
        (WritingMode::VerticalRl | WritingMode::SidewaysRl, InlineDirection::Ltr) => EdgeSizes {
            right: l.block_start,
            left: l.block_end,
            top: l.inline_start,
            bottom: l.inline_end,
        },
        (WritingMode::VerticalRl | WritingMode::SidewaysRl, InlineDirection::Rtl) => EdgeSizes {
            right: l.block_start,
            left: l.block_end,
            bottom: l.inline_start,
            top: l.inline_end,
        },
        (WritingMode::VerticalLr, InlineDirection::Ltr) => EdgeSizes {
            left: l.block_start,
            right: l.block_end,
            top: l.inline_start,
            bottom: l.inline_end,
        },
        (WritingMode::VerticalLr, InlineDirection::Rtl) => EdgeSizes {
            left: l.block_start,
            right: l.block_end,
            bottom: l.inline_start,
            top: l.inline_end,
        },
        (WritingMode::SidewaysLr, InlineDirection::Ltr) => EdgeSizes {
            left: l.block_start,
            right: l.block_end,
            bottom: l.inline_start,
            top: l.inline_end,
        },
        (WritingMode::SidewaysLr, InlineDirection::Rtl) => EdgeSizes {
            left: l.block_start,
            right: l.block_end,
            top: l.inline_start,
            bottom: l.inline_end,
        },
    }
}

/// Projects a flow-relative `LogicalRect` into physical coordinates within a containing block
/// of physical size `(cb_width, cb_height)`.
pub fn logical_to_physical_rect(
    wm: WritingMode,
    dir: InlineDirection,
    lr: LogicalRect,
    cb_width: f32,
    cb_height: f32,
) -> PhysicalRect {
    if !wm.is_vertical() {
        let x = if dir == InlineDirection::Ltr {
            lr.inline_start
        } else {
            cb_width - lr.inline_start - lr.inline_size
        };
        PhysicalRect { x, y: lr.block_start, width: lr.inline_size, height: lr.block_size }
    } else {
        let x = if wm.is_block_rtl() {
            cb_width - lr.block_start - lr.block_size
        } else {
            lr.block_start
        };
        let y = if wm.is_inline_inverted(dir) {
            cb_height - lr.inline_start - lr.inline_size
        } else {
            lr.inline_start
        };
        PhysicalRect { x, y, width: lr.block_size, height: lr.inline_size }
    }
}

/// Maps physical containing block dimensions `(width, height)` into logical `(inline_size, block_size)`.
pub fn physical_to_logical_size(wm: WritingMode, width: f32, height: f32) -> (f32, f32) {
    if wm.is_vertical() { (height, width) } else { (width, height) }
}
