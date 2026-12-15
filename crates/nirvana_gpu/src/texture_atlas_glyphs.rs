//! Hardware GPU Texture Atlas Allocator, Subpixel/SDF/Emoji Glyph Cache, and
//! Vulkan Render-Graph with Transient Resource Memory Aliasing.
//!
//! This module implements three tightly integrated GPU memory and scheduling
//! subsystems for Nirvana's rendering backend:
//!
//! 1. **Multi-Page GPU Texture Atlas Allocator**:
//!    - [`SkylineAtlasAllocator`] implementing Jylänki's Skyline bin packing
//!      (Bottom-Left and Min-Waste-Fit heuristics) with skyline-node merging
//!      and a coalescing [`WasteMap`] free-rectangle recycler.
//!    - [`ShelfAtlasAllocator`] for uniform/quantized glyph heights with
//!      per-shelf free-span recycling and empty-shelf reclamation.
//!    - [`GuillotineAtlasAllocator`] for general 2D splitting and defrag staging.
//!    - [`MultiPageAtlasManager`] managing 2048×2048 / 4096×4096 (or custom)
//!      texture pages, 1px edge extrusion, spatial [`DirtyRectTracker`]
//!      coalescing into [`DirtyUploadBatch`] staging buffers, page compaction
//!      with relocation maps, and strict VRAM byte-budget LRU eviction with
//!      current-frame and explicit pinning.
//!
//! 2. **Subpixel, Color-Emoji & SDF Glyph Cache**:
//!    - [`SdfGenerator`] implementing the exact 2D Felzenszwalb-Huttenlocher
//!      Euclidean Distance Transform (EDT) in strict $O(W \cdot H)$ time with
//!      subpixel anti-aliased boundary initialization and reusable scratch
//!      buffers.
//!    - [`GpuGlyphCache`] managing dedicated atlas pools for [`GlyphFormat::Alpha8`],
//!      [`GlyphFormat::LcdRgb8`], [`GlyphFormat::ColorRgba8`], and
//!      [`GlyphFormat::Sdf8`], 4-phase horizontal subpixel quantization
//!      ([`SubpixelPhase`]), and instanced [`GlyphQuadVertex`] batching sorted
//!      by pipeline and atlas page ([`GlyphDrawBatch`]).
//!
//! 3. **Vulkan Render-Graph & Transient Memory Aliasing**:
//!    - [`RenderGraph`] with DAG construction (RAW/WAW/WAR hazards), cycle
//!      detection, dead-pass culling from swapchain/output sinks, deterministic
//!      topological ordering, and resource liveness analysis.
//!    - [`TransientHeapAliaser`] implementing greedy interval-graph transient
//!      VRAM aliasing with alignment enforcement and mathematical zero-overlap
//!      verification.
//!    - Automatic Vulkan [`PipelineBarrier`] generation covering layout
//!      transitions, memory/execution hazards, transient aliasing barriers, and
//!      final present-layout transitions.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

// ============================================================================
// Section 1: Core Geometry, Pixel Formats, Identifiers & Error Types
// ============================================================================

/// Strongly typed identifier for an atlas texture page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct AtlasPageId(pub u32);

impl AtlasPageId {
    /// Returns the raw numeric page index.
    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

impl fmt::Display for AtlasPageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Page({})", self.0)
    }
}

/// Strongly typed identifier for a live allocation inside an atlas manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct AllocationId(pub u64);

impl AllocationId {
    /// Returns the raw numeric allocation handle.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for AllocationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Alloc({})", self.0)
    }
}

/// Monotonically increasing frame counter used for LRU aging and frame-pinning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FrameIndex(pub u64);

impl FrameIndex {
    /// Returns the raw frame number.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Returns the next frame index using saturating arithmetic.
    #[inline]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// Returns the number of frames elapsed since `earlier`.
    #[inline]
    pub const fn frames_since(self, earlier: Self) -> u64 {
        self.0.saturating_sub(earlier.0)
    }
}

impl fmt::Display for FrameIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Frame({})", self.0)
    }
}

/// Integer 2D dimensions in texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct AtlasSize {
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
}

impl AtlasSize {
    /// Standard 2048×2048 atlas page size.
    pub const PAGE_2048: Self = Self {
        width: 2048,
        height: 2048,
    };

    /// Standard 4096×4096 atlas page size.
    pub const PAGE_4096: Self = Self {
        width: 4096,
        height: 4096,
    };

    /// Compact 1024×1024 atlas page size.
    pub const PAGE_1024: Self = Self {
        width: 1024,
        height: 1024,
    };

    /// Creates a new size.
    #[inline]
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// Returns total texel area as `u64` to avoid 32-bit overflow.
    #[inline]
    pub const fn area(self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Returns `true` if either dimension is zero.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns `true` if `other` fits within `self`.
    #[inline]
    pub const fn fits(self, other: Self) -> bool {
        other.width <= self.width && other.height <= self.height
    }
}

/// Integer 2D point in texel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct AtlasPoint {
    /// Horizontal offset from left edge.
    pub x: u32,
    /// Vertical offset from top edge.
    pub y: u32,
}

impl AtlasPoint {
    /// Creates a new texel coordinate.
    #[inline]
    pub const fn new(x: u32, y: u32) -> Self {
        Self { x, y }
    }
}

/// Integer axis-aligned rectangle in atlas texel space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct AtlasRect {
    /// Left edge X coordinate (inclusive).
    pub x: u32,
    /// Top edge Y coordinate (inclusive).
    pub y: u32,
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
}

impl AtlasRect {
    /// Empty rectangle at origin.
    pub const EMPTY: Self = Self {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };

    /// Creates a new rectangle from origin and dimensions.
    #[inline]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Creates a rectangle from inclusive min and exclusive max coordinates.
    #[inline]
    pub const fn from_min_max(min_x: u32, min_y: u32, max_x: u32, max_y: u32) -> Self {
        let width = max_x.saturating_sub(min_x);
        let height = max_y.saturating_sub(min_y);
        Self {
            x: min_x,
            y: min_y,
            width,
            height,
        }
    }

    /// Exclusive right edge coordinate.
    #[inline]
    pub const fn right(self) -> u32 {
        self.x.saturating_add(self.width)
    }

    /// Exclusive bottom edge coordinate.
    #[inline]
    pub const fn bottom(self) -> u32 {
        self.y.saturating_add(self.height)
    }

    /// Returns the dimensions of this rectangle.
    #[inline]
    pub const fn size(self) -> AtlasSize {
        AtlasSize {
            width: self.width,
            height: self.height,
        }
    }

    /// Returns the top-left corner of this rectangle.
    #[inline]
    pub const fn origin(self) -> AtlasPoint {
        AtlasPoint {
            x: self.x,
            y: self.y,
        }
    }

    /// Returns total texel area as `u64`.
    #[inline]
    pub const fn area(self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Returns `true` if width or height is zero.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns `true` if `point` lies inside `[x, right) × [y, bottom)`.
    #[inline]
    pub const fn contains_point(self, point: AtlasPoint) -> bool {
        point.x >= self.x && point.x < self.right() && point.y >= self.y && point.y < self.bottom()
    }

    /// Returns `true` if `other` is completely contained within `self`.
    #[inline]
    pub const fn contains_rect(self, other: Self) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    /// Returns `true` if `self` and `other` have non-empty interior overlap.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Returns `true` if `self` and `other` touch along an edge or overlap.
    #[inline]
    pub const fn touches_or_intersects(self, other: Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        self.x <= other.right()
            && other.x <= self.right()
            && self.y <= other.bottom()
            && other.y <= self.bottom()
    }

    /// Computes the bounding union of two rectangles.
    #[inline]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let min_x = self.x.min(other.x);
        let min_y = self.y.min(other.y);
        let max_x = self.right().max(other.right());
        let max_y = self.bottom().max(other.bottom());
        Self::from_min_max(min_x, min_y, max_x, max_y)
    }

    /// Computes the intersection rectangle, or `None` if disjoint.
    #[inline]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let min_x = self.x.max(other.x);
        let min_y = self.y.max(other.y);
        let max_x = self.right().min(other.right());
        let max_y = self.bottom().min(other.bottom());
        if min_x < max_x && min_y < max_y {
            Some(Self::from_min_max(min_x, min_y, max_x, max_y))
        } else {
            None
        }
    }

    /// Clamps this rectangle to lie inside `[0, max_w) × [0, max_h)`.
    #[inline]
    pub fn clamp_to_bounds(self, max_w: u32, max_h: u32) -> Self {
        let min_x = self.x.min(max_w);
        let min_y = self.y.min(max_h);
        let max_x = self.right().min(max_w);
        let max_y = self.bottom().min(max_h);
        Self::from_min_max(min_x, min_y, max_x, max_y)
    }

    /// Insets this rectangle by `pad` texels on all 4 sides.
    #[inline]
    pub const fn deflate(self, pad: u32) -> Self {
        let double_pad = pad.saturating_mul(2);
        if self.width <= double_pad || self.height <= double_pad {
            return Self::EMPTY;
        }
        Self {
            x: self.x.saturating_add(pad),
            y: self.y.saturating_add(pad),
            width: self.width - double_pad,
            height: self.height - double_pad,
        }
    }

    /// Expands this rectangle by `pad` texels on all 4 sides, clamped to bounds.
    #[inline]
    pub fn inflate_clamped(self, pad: u32, max_w: u32, max_h: u32) -> Self {
        if self.is_empty() {
            return Self::EMPTY;
        }
        let min_x = self.x.saturating_sub(pad);
        let min_y = self.y.saturating_sub(pad);
        let max_x = self.right().saturating_add(pad).min(max_w);
        let max_y = self.bottom().saturating_add(pad).min(max_h);
        Self::from_min_max(min_x, min_y, max_x, max_y)
    }

    /// Attempts to merge two rectangles if they form an exact larger rectangle
    /// (sharing an entire edge with identical span).
    #[inline]
    pub fn try_exact_merge(self, other: Self) -> Option<Self> {
        if self.is_empty() || other.is_empty() {
            return None;
        }
        // Horizontal merge: same y and height, touching horizontally.
        if self.y == other.y && self.height == other.height {
            if self.right() == other.x {
                return Some(Self::new(
                    self.x,
                    self.y,
                    self.width.saturating_add(other.width),
                    self.height,
                ));
            }
            if other.right() == self.x {
                return Some(Self::new(
                    other.x,
                    other.y,
                    other.width.saturating_add(self.width),
                    self.height,
                ));
            }
        }
        // Vertical merge: same x and width, touching vertically.
        if self.x == other.x && self.width == other.width {
            if self.bottom() == other.y {
                return Some(Self::new(
                    self.x,
                    self.y,
                    self.width,
                    self.height.saturating_add(other.height),
                ));
            }
            if other.bottom() == self.y {
                return Some(Self::new(
                    other.x,
                    other.y,
                    self.width,
                    other.height.saturating_add(self.height),
                ));
            }
        }
        None
    }

    /// Subtracts `cut` from `self`, returning up to 4 non-overlapping rectangles
    /// that partition `self \ cut`.
    pub fn subtract(self, cut: Self) -> Vec<Self> {
        let Some(inter) = self.intersection(cut) else {
            return if self.is_empty() {
                Vec::new()
            } else {
                vec![self]
            };
        };
        let mut out = Vec::with_capacity(4);
        // Top strip
        if inter.y > self.y {
            out.push(Self::from_min_max(self.x, self.y, self.right(), inter.y));
        }
        // Bottom strip
        if inter.bottom() < self.bottom() {
            out.push(Self::from_min_max(
                self.x,
                inter.bottom(),
                self.right(),
                self.bottom(),
            ));
        }
        // Left middle strip
        if inter.x > self.x {
            out.push(Self::from_min_max(self.x, inter.y, inter.x, inter.bottom()));
        }
        // Right middle strip
        if inter.right() < self.right() {
            out.push(Self::from_min_max(
                inter.right(),
                inter.y,
                self.right(),
                inter.bottom(),
            ));
        }
        out
    }

    /// Computes normalized UV coordinates on a page of `(page_w, page_h)`.
    #[inline]
    pub fn to_uv(self, page_w: u32, page_h: u32) -> UvRect {
        if page_w == 0 || page_h == 0 || self.is_empty() {
            return UvRect::ZERO;
        }
        let inv_w = 1.0 / (page_w as f32);
        let inv_h = 1.0 / (page_h as f32);
        UvRect {
            u0: (self.x as f32) * inv_w,
            v0: (self.y as f32) * inv_h,
            u1: (self.right() as f32) * inv_w,
            v1: (self.bottom() as f32) * inv_h,
        }
    }
}

/// Normalized `[0.0, 1.0]` texture coordinates for GPU quad sampling.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct UvRect {
    /// Left U coordinate.
    pub u0: f32,
    /// Top V coordinate.
    pub v0: f32,
    /// Right U coordinate.
    pub u1: f32,
    /// Bottom V coordinate.
    pub v1: f32,
}

impl UvRect {
    /// Zero-area UV rectangle.
    pub const ZERO: Self = Self {
        u0: 0.0,
        v0: 0.0,
        u1: 0.0,
        v1: 0.0,
    };

    /// Full-page UV rectangle `[0, 1] × [0, 1]`.
    pub const FULL: Self = Self {
        u0: 0.0,
        v0: 0.0,
        u1: 1.0,
        v1: 1.0,
    };

    /// Width in normalized UV space.
    #[inline]
    pub fn width(self) -> f32 {
        (self.u1 - self.u0).max(0.0)
    }

    /// Height in normalized UV space.
    #[inline]
    pub fn height(self) -> f32 {
        (self.v1 - self.v0).max(0.0)
    }

    /// Returns `true` if coordinates are finite, ordered, and within `[0, 1]`.
    #[inline]
    pub fn is_valid(self) -> bool {
        self.u0.is_finite()
            && self.v0.is_finite()
            && self.u1.is_finite()
            && self.v1.is_finite()
            && self.u0 >= 0.0
            && self.v0 >= 0.0
            && self.u1 <= 1.0
            && self.v1 <= 1.0
            && self.u0 <= self.u1
            && self.v0 <= self.v1
    }

    /// Returns a half-texel inset UV rectangle to prevent bilinear filtering
    /// from sampling neighboring atlas entries.
    #[inline]
    pub fn inset_half_texel(self, page_w: u32, page_h: u32) -> Self {
        if page_w == 0 || page_h == 0 {
            return self;
        }
        let half_u = 0.5 / (page_w as f32);
        let half_v = 0.5 / (page_h as f32);
        let u0 = self.u0 + half_u;
        let u1 = self.u1 - half_u;
        let v0 = self.v0 + half_v;
        let v1 = self.v1 - half_v;
        let (final_u0, final_u1) = if u0 <= u1 {
            (u0, u1)
        } else {
            let mid = 0.5 * (self.u0 + self.u1);
            (mid, mid)
        };
        let (final_v0, final_v1) = if v0 <= v1 {
            (v0, v1)
        } else {
            let mid = 0.5 * (self.v0 + self.v1);
            (mid, mid)
        };
        Self {
            u0: final_u0,
            v0: final_v0,
            u1: final_u1,
            v1: final_v1,
        }
    }
}

/// GPU texture pixel format supported by atlas pages and render-graph images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AtlasPixelFormat {
    /// Single-channel 8-bit unsigned normalized alpha (`VK_FORMAT_R8_UNORM`).
    Alpha8,
    /// Single-channel 16-bit unsigned normalized (`VK_FORMAT_R16_UNORM`).
    Alpha16,
    /// Subpixel LCD RGB coverage stored as 4-byte RGBA8 on GPU for alignment.
    LcdRgb8,
    /// 4-channel 8-bit sRGB/UNORM color (`VK_FORMAT_R8G8B8A8_UNORM`).
    ColorRgba8,
    /// Single-channel 8-bit Signed Distance Field (`VK_FORMAT_R8_UNORM`).
    Sdf8,
    /// Multi-channel Signed Distance Field stored in RGBA8.
    MsdfRgb8,
    /// Half-float HDR color (`VK_FORMAT_R16G16B16A16_SFLOAT`).
    Rgba16Float,
    /// Depth-stencil attachment (`VK_FORMAT_D24_UNORM_S8_UINT` / 4 bytes).
    Depth24Stencil8,
}

impl AtlasPixelFormat {
    /// Bytes per texel stored in GPU/shadow atlas memory.
    #[inline]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Alpha8 | Self::Sdf8 => 1,
            Self::Alpha16 => 2,
            Self::LcdRgb8 | Self::ColorRgba8 | Self::MsdfRgb8 | Self::Depth24Stencil8 => 4,
            Self::Rgba16Float => 8,
        }
    }

    /// Logical channel count of the format.
    #[inline]
    pub const fn channel_count(self) -> usize {
        match self {
            Self::Alpha8 | Self::Alpha16 | Self::Sdf8 => 1,
            Self::Depth24Stencil8 => 2,
            Self::LcdRgb8 | Self::MsdfRgb8 => 3,
            Self::ColorRgba8 | Self::Rgba16Float => 4,
        }
    }

    /// Required staging row alignment in bytes for Vulkan buffer-to-image copies.
    #[inline]
    pub const fn staging_row_alignment(self) -> u32 {
        match self {
            Self::Alpha8 | Self::Sdf8 | Self::Alpha16 => 4,
            Self::LcdRgb8 | Self::ColorRgba8 | Self::MsdfRgb8 | Self::Depth24Stencil8 => 4,
            Self::Rgba16Float => 8,
        }
    }

    /// Computes aligned row pitch in bytes for a given texel width.
    #[inline]
    pub const fn aligned_row_pitch(self, width: u32) -> u32 {
        let raw = width.saturating_mul(self.bytes_per_pixel() as u32);
        let align = self.staging_row_alignment();
        let rem = raw % align;
        if rem == 0 {
            raw
        } else {
            raw.saturating_add(align - rem)
        }
    }

    /// Total byte size for a tightly packed `width × height` image.
    #[inline]
    pub const fn tight_byte_size(self, width: u32, height: u32) -> usize {
        (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(self.bytes_per_pixel())
    }

    /// Returns `true` if this format represents a signed distance field.
    #[inline]
    pub const fn is_sdf(self) -> bool {
        matches!(self, Self::Sdf8 | Self::MsdfRgb8)
    }

    /// Returns `true` if this format carries full RGBA color.
    #[inline]
    pub const fn is_color(self) -> bool {
        matches!(self, Self::ColorRgba8 | Self::Rgba16Float)
    }

    /// Returns `true` if this format is a depth/stencil format.
    #[inline]
    pub const fn is_depth_stencil(self) -> bool {
        matches!(self, Self::Depth24Stencil8)
    }

    /// Returns the Vulkan `VkFormat` integer code for interop with `vk.rs`.
    #[inline]
    pub const fn vulkan_format_code(self) -> u32 {
        match self {
            Self::Alpha8 | Self::Sdf8 => 9,        // VK_FORMAT_R8_UNORM
            Self::Alpha16 => 70,                   // VK_FORMAT_R16_UNORM
            Self::LcdRgb8 | Self::ColorRgba8 | Self::MsdfRgb8 => 37, // VK_FORMAT_R8G8B8A8_UNORM
            Self::Rgba16Float => 97,               // VK_FORMAT_R16G16B16A16_SFLOAT
            Self::Depth24Stencil8 => 129,          // VK_FORMAT_D24_UNORM_S8_UINT
        }
    }

    /// Human-readable format label.
    #[inline]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Alpha8 => "R8_UNORM(Alpha8)",
            Self::Alpha16 => "R16_UNORM(Alpha16)",
            Self::LcdRgb8 => "R8G8B8A8_UNORM(LcdRgb8)",
            Self::ColorRgba8 => "R8G8B8A8_UNORM(ColorRgba8)",
            Self::Sdf8 => "R8_UNORM(Sdf8)",
            Self::MsdfRgb8 => "R8G8B8A8_UNORM(MsdfRgb8)",
            Self::Rgba16Float => "R16G16B16A16_SFLOAT",
            Self::Depth24Stencil8 => "D24_UNORM_S8_UINT",
        }
    }
}

/// Complete descriptor of an allocated region inside a GPU texture atlas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasRegion {
    /// Unique allocation handle.
    pub allocation_id: AllocationId,
    /// Backing atlas page identifier.
    pub page_id: AtlasPageId,
    /// Full allocated rectangle including padding/extrusion border.
    pub allocated_rect: AtlasRect,
    /// Usable inner content rectangle (without padding border).
    pub inner_rect: AtlasRect,
    /// Normalized UV coordinates corresponding to `inner_rect`.
    pub uv: UvRect,
    /// Pixel format of the backing page.
    pub format: AtlasPixelFormat,
    /// Padding texels around `inner_rect`.
    pub padding: u32,
    /// Page generation counter (incremented on page compaction/recreation).
    pub generation: u32,
}

/// Comprehensive error type for atlas allocation, SDF generation, glyph caching,
/// and render-graph compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtlasError {
    /// Zero or invalid dimensions were requested.
    InvalidDimensions {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },
    /// Requested allocation exceeds the maximum page dimensions.
    AllocationTooLarge {
        /// Requested width (with padding).
        req_width: u32,
        /// Requested height (with padding).
        req_height: u32,
        /// Maximum page width.
        page_width: u32,
        /// Maximum page height.
        page_height: u32,
    },
    /// Strict VRAM byte budget cannot accommodate the request even after LRU eviction.
    OutOfVramBudget {
        /// Current VRAM bytes in use.
        current_bytes: usize,
        /// Additional bytes needed.
        needed_bytes: usize,
        /// Configured hard VRAM budget in bytes.
        budget_bytes: usize,
    },
    /// Maximum number of atlas pages reached and no space could be reclaimed.
    PageLimitExceeded {
        /// Maximum allowed pages.
        max_pages: usize,
    },
    /// Referenced allocation handle does not exist or was evicted.
    InvalidAllocationId(AllocationId),
    /// Referenced page handle does not exist.
    PageNotFound(AtlasPageId),
    /// Pixel buffer length does not match `width * height * bytes_per_pixel`.
    PixelBufferSizeMismatch {
        /// Expected byte length.
        expected: usize,
        /// Actual provided byte length.
        actual: usize,
    },
    /// Incompatible pixel/glyph format was provided.
    FormatMismatch {
        /// Expected format name.
        expected: &'static str,
        /// Actual format name.
        actual: &'static str,
    },
    /// An internal invariant verification failed.
    InvariantViolation(String),
    /// Render graph contains a dependency cycle.
    GraphCycleDetected {
        /// Passes involved in or blocked by the cycle.
        cycle_passes: Vec<PassId>,
    },
    /// Render graph referenced an unknown resource handle.
    UnknownResource(ResourceHandle),
    /// Render graph referenced an unknown pass handle.
    UnknownPass(PassId),
    /// Transient memory aliasing detected overlapping lifetimes sharing memory.
    AliasOverlapViolation {
        /// First conflicting resource.
        resource_a: ResourceHandle,
        /// Second conflicting resource.
        resource_b: ResourceHandle,
        /// Heap identifier where overlap occurred.
        heap_id: HeapId,
    },
    /// Transient heap allocation exceeded configured maximum heap capacity.
    TransientHeapExhausted {
        /// Bytes requested for the resource.
        requested_bytes: u64,
        /// Configured maximum heap size.
        max_heap_bytes: u64,
    },
}

impl fmt::Display for AtlasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid dimensions: {width}x{height}")
            }
            Self::AllocationTooLarge {
                req_width,
                req_height,
                page_width,
                page_height,
            } => write!(
                f,
                "allocation {req_width}x{req_height} exceeds page size {page_width}x{page_height}"
            ),
            Self::OutOfVramBudget {
                current_bytes,
                needed_bytes,
                budget_bytes,
            } => write!(
                f,
                "VRAM budget exhausted: {current_bytes} used + {needed_bytes} needed > {budget_bytes} budget"
            ),
            Self::PageLimitExceeded { max_pages } => {
                write!(f, "atlas page limit reached ({max_pages})")
            }
            Self::InvalidAllocationId(id) => write!(f, "invalid or evicted allocation {id}"),
            Self::PageNotFound(id) => write!(f, "atlas page not found: {id}"),
            Self::PixelBufferSizeMismatch { expected, actual } => {
                write!(f, "pixel buffer size mismatch: expected {expected} bytes, got {actual}")
            }
            Self::FormatMismatch { expected, actual } => {
                write!(f, "format mismatch: expected {expected}, got {actual}")
            }
            Self::InvariantViolation(msg) => write!(f, "invariant violation: {msg}"),
            Self::GraphCycleDetected { cycle_passes } => {
                write!(f, "render graph cycle detected across {} passes", cycle_passes.len())
            }
            Self::UnknownResource(h) => write!(f, "unknown render-graph resource {h}"),
            Self::UnknownPass(p) => write!(f, "unknown render-graph pass {p}"),
            Self::AliasOverlapViolation {
                resource_a,
                resource_b,
                heap_id,
            } => write!(
                f,
                "transient heap {heap_id} alias overlap between {resource_a} and {resource_b}"
            ),
            Self::TransientHeapExhausted {
                requested_bytes,
                max_heap_bytes,
            } => write!(
                f,
                "transient heap exhausted: requested {requested_bytes} bytes > max {max_heap_bytes}"
            ),
        }
    }
}

impl std::error::Error for AtlasError {}

/// Utilization and fragmentation telemetry for a single atlas page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageUtilizationReport {
    /// Page identifier.
    pub page_id: AtlasPageId,
    /// Page dimensions.
    pub size: AtlasSize,
    /// Backing VRAM size in bytes.
    pub vram_bytes: usize,
    /// Number of live allocations on this page.
    pub live_allocations: usize,
    /// Number of pinned allocations on this page.
    pub pinned_allocations: usize,
    /// Total allocated texel area.
    pub allocated_texels: u64,
    /// Total page texel area.
    pub total_texels: u64,
    /// Occupancy ratio in `[0.0, 1.0]`.
    pub occupancy: f32,
    /// Estimated dead/fragmented ratio in `[0.0, 1.0]`.
    pub fragmentation_ratio: f32,
    /// Reclaimable waste-map texel area.
    pub waste_map_texels: u64,
    /// Current page compaction generation.
    pub generation: u32,
}

/// Aggregate memory and operational statistics for a [`MultiPageAtlasManager`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasMemoryStats {
    /// Number of active GPU pages.
    pub page_count: usize,
    /// Total live allocations across all pages.
    pub live_allocations: usize,
    /// Total currently pinned allocations.
    pub pinned_allocations: usize,
    /// Current VRAM bytes allocated for pages.
    pub current_vram_bytes: usize,
    /// Peak VRAM bytes observed.
    pub peak_vram_bytes: usize,
    /// Hard VRAM budget in bytes.
    pub vram_budget_bytes: usize,
    /// Average texel occupancy across all active pages.
    pub average_occupancy: f32,
    /// Cumulative number of successful allocations.
    pub total_allocations: u64,
    /// Cumulative number of LRU evictions.
    pub total_evictions: u64,
    /// Cumulative number of page compactions executed.
    pub total_compactions: u64,
    /// Cumulative bytes uploaded to GPU via dirty batches.
    pub total_uploaded_bytes: u64,
}

// ============================================================================
// Section 2: Bin-Packing Allocators (Skyline + WasteMap, Shelf, Guillotine)
// ============================================================================

/// Placement heuristic for [`SkylineAtlasAllocator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SkylineHeuristic {
    /// Classic Bottom-Left: minimizes top Y edge, breaking ties by smallest X.
    #[default]
    BottomLeft,
    /// Min-Waste-Fit: minimizes wasted gap area underneath the placed rect,
    /// breaking ties by lowest top Y edge.
    MinWasteFit,
}

/// Split rule for guillotine free-rectangle partitioning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GuillotineSplitRule {
    /// Split along the shorter leftover axis (minimizes fragmentation).
    #[default]
    ShorterLeftoverAxis,
    /// Split along the longer leftover axis.
    LongerLeftoverAxis,
    /// Split to minimize the area of the smaller resulting rectangle.
    MinimizeArea,
    /// Split to maximize the area of the larger resulting rectangle.
    MaximizeArea,
    /// Split along the shorter overall rectangle axis.
    ShorterAxis,
    /// Split along the longer overall rectangle axis.
    LongerAxis,
}

/// Free-rectangle selection heuristic for guillotine allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GuillotineSelectHeuristic {
    /// Best Area Fit: smallest free rectangle area that fits.
    #[default]
    BestAreaFit,
    /// Best Short Side Fit: minimizes `min(free_w - w, free_h - h)`.
    BestShortSideFit,
    /// Best Long Side Fit: minimizes `max(free_w - w, free_h - h)`.
    BestLongSideFit,
}

/// Free-rectangle recycler used as a waste map by [`SkylineAtlasAllocator`] and
/// as the core free list for [`GuillotineAtlasAllocator`].
///
/// Captures sub-skyline waste pockets and deallocated rectangles, coalescing
/// adjacent exact-edge neighbors so reclaimed space remains usable for larger
/// subsequent allocations.
#[derive(Debug, Clone)]
pub struct WasteMap {
    free_rects: Vec<AtlasRect>,
    max_rects: usize,
    split_rule: GuillotineSplitRule,
    select_heuristic: GuillotineSelectHeuristic,
    total_reclaimed_allocations: u64,
}

impl WasteMap {
    /// Creates an empty waste map with default capacity limit (4096 rects).
    pub fn new() -> Self {
        Self::with_capacity_limit(4096)
    }

    /// Creates an empty waste map with a configurable upper bound on tracked
    /// free rectangles.
    pub fn with_capacity_limit(max_rects: usize) -> Self {
        Self {
            free_rects: Vec::new(),
            max_rects: max_rects.max(64),
            split_rule: GuillotineSplitRule::ShorterLeftoverAxis,
            select_heuristic: GuillotineSelectHeuristic::BestShortSideFit,
            total_reclaimed_allocations: 0,
        }
    }

    /// Configures the guillotine split rule and selection heuristic.
    pub fn with_rules(
        mut self,
        split_rule: GuillotineSplitRule,
        select_heuristic: GuillotineSelectHeuristic,
    ) -> Self {
        self.split_rule = split_rule;
        self.select_heuristic = select_heuristic;
        self
    }

    /// Clears all tracked free rectangles.
    pub fn clear(&mut self) {
        self.free_rects.clear();
    }

    /// Returns the number of tracked free rectangles.
    #[inline]
    pub fn len(&self) -> usize {
        self.free_rects.len()
    }

    /// Returns `true` if no free rectangles are tracked.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.free_rects.is_empty()
    }

    /// Returns a read-only slice of the tracked free rectangles.
    #[inline]
    pub fn rects(&self) -> &[AtlasRect] {
        &self.free_rects
    }

    /// Total free texel area currently tracked in the waste map.
    pub fn total_free_area(&self) -> u64 {
        self.free_rects.iter().map(|r| r.area()).sum()
    }

    /// Returns the largest free rectangle by area, if any.
    pub fn largest_free_rect(&self) -> Option<AtlasRect> {
        self.free_rects.iter().copied().max_by_key(|r| r.area())
    }

    /// Total number of allocations satisfied from this waste map.
    #[inline]
    pub fn total_reclaimed_allocations(&self) -> u64 {
        self.total_reclaimed_allocations
    }

    /// Inserts a free rectangle into the waste map, subtracting any accidental
    /// overlap with existing free rectangles and coalescing adjacent neighbors.
    pub fn insert_rect(&mut self, rect: AtlasRect) {
        if rect.is_empty() {
            return;
        }
        // Maintain strict non-overlap invariant among free_rects by carving out
        // any overlapping existing free regions.
        let mut pending = vec![rect];
        for existing in &self.free_rects {
            let mut next_pending = Vec::with_capacity(pending.len());
            for piece in pending {
                if piece.intersects(*existing) {
                    next_pending.extend(piece.subtract(*existing));
                } else {
                    next_pending.push(piece);
                }
            }
            pending = next_pending;
            if pending.is_empty() {
                return;
            }
        }

        for piece in pending {
            if !piece.is_empty() {
                self.push_and_coalesce(piece);
            }
        }

        // Enforce capacity cap by dropping the smallest slivers if needed.
        if self.free_rects.len() > self.max_rects {
            self.coalesce_all();
            while self.free_rects.len() > self.max_rects {
                if let Some((min_idx, _)) = self
                    .free_rects
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, r)| r.area())
                {
                    self.free_rects.swap_remove(min_idx);
                } else {
                    break;
                }
            }
        }
    }

    /// Pushes a single non-overlapping rectangle and greedily merges it with
    /// any exact-edge neighbor.
    fn push_and_coalesce(&mut self, mut candidate: AtlasRect) {
        loop {
            let mut merged_idx = None;
            for (idx, existing) in self.free_rects.iter().enumerate() {
                if let Some(combined) = candidate.try_exact_merge(*existing) {
                    candidate = combined;
                    merged_idx = Some(idx);
                    break;
                }
            }
            if let Some(idx) = merged_idx {
                self.free_rects.swap_remove(idx);
            } else {
                self.free_rects.push(candidate);
                break;
            }
        }
    }

    /// Runs a full pairwise coalescing pass over all free rectangles.
    pub fn coalesce_all(&mut self) {
        let mut merged_any = true;
        while merged_any {
            merged_any = false;
            let mut i = 0;
            while i < self.free_rects.len() {
                let mut j = i + 1;
                while j < self.free_rects.len() {
                    if let Some(combined) = self.free_rects[i].try_exact_merge(self.free_rects[j]) {
                        self.free_rects[i] = combined;
                        self.free_rects.swap_remove(j);
                        merged_any = true;
                    } else {
                        j += 1;
                    }
                }
                i += 1;
            }
        }
    }

    /// Attempts to allocate a `width × height` rectangle from the waste map.
    pub fn allocate(&mut self, width: u32, height: u32) -> Option<AtlasRect> {
        if width == 0 || height == 0 || self.free_rects.is_empty() {
            return None;
        }
        let mut best_idx: Option<usize> = None;
        let mut best_score = (u64::MAX, u64::MAX);

        for (idx, free) in self.free_rects.iter().enumerate() {
            if width <= free.width && height <= free.height {
                let score = self.score_fit(*free, width, height);
                if score < best_score {
                    best_score = score;
                    best_idx = Some(idx);
                }
            }
        }

        let idx = best_idx?;
        let chosen = self.free_rects.swap_remove(idx);
        let placed = AtlasRect::new(chosen.x, chosen.y, width, height);
        self.split_free_rect(chosen, width, height);
        self.total_reclaimed_allocations = self.total_reclaimed_allocations.saturating_add(1);
        Some(placed)
    }

    /// Removes any portion of tracked free rectangles that overlaps `occupied`.
    pub fn clip_against(&mut self, occupied: AtlasRect) {
        if occupied.is_empty() || self.free_rects.is_empty() {
            return;
        }
        let mut i = 0;
        while i < self.free_rects.len() {
            if self.free_rects[i].intersects(occupied) {
                let rect = self.free_rects.swap_remove(i);
                for rem in rect.subtract(occupied) {
                    if !rem.is_empty() {
                        self.free_rects.push(rem);
                    }
                }
            } else {
                i += 1;
            }
        }
    }

    /// Evaluates fit score (lower is better) according to the active heuristic.
    fn score_fit(&self, free: AtlasRect, width: u32, height: u32) -> (u64, u64) {
        let rem_w = (free.width - width) as u64;
        let rem_h = (free.height - height) as u64;
        match self.select_heuristic {
            GuillotineSelectHeuristic::BestAreaFit => {
                let leftover_area = free.area().saturating_sub((width as u64) * (height as u64));
                let short_side = rem_w.min(rem_h);
                (leftover_area, short_side)
            }
            GuillotineSelectHeuristic::BestShortSideFit => {
                let short_side = rem_w.min(rem_h);
                let long_side = rem_w.max(rem_h);
                (short_side, long_side)
            }
            GuillotineSelectHeuristic::BestLongSideFit => {
                let long_side = rem_w.max(rem_h);
                let short_side = rem_w.min(rem_h);
                (long_side, short_side)
            }
        }
    }

    /// Splits the remaining L-shaped region of `free` after placing `width × height`
    /// at `(free.x, free.y)` into up to 2 non-overlapping rectangles.
    fn split_free_rect(&mut self, free: AtlasRect, width: u32, height: u32) {
        let w = free.width - width;
        let h = free.height - height;

        let split_horizontal = match self.split_rule {
            GuillotineSplitRule::ShorterLeftoverAxis => w <= h,
            GuillotineSplitRule::LongerLeftoverAxis => w > h,
            GuillotineSplitRule::MinimizeArea => {
                (width as u64) * (h as u64) > (w as u64) * (height as u64)
            }
            GuillotineSplitRule::MaximizeArea => {
                (width as u64) * (h as u64) <= (w as u64) * (height as u64)
            }
            GuillotineSplitRule::ShorterAxis => free.width <= free.height,
            GuillotineSplitRule::LongerAxis => free.width > free.height,
        };

        let (bottom, right) = if split_horizontal {
            // Horizontal cut at y + height: bottom gets full width, right gets height.
            let bottom = AtlasRect::new(free.x, free.y + height, free.width, h);
            let right = AtlasRect::new(free.x + width, free.y, w, height);
            (bottom, right)
        } else {
            // Vertical cut at x + width: right gets full height, bottom gets width.
            let bottom = AtlasRect::new(free.x, free.y + height, width, h);
            let right = AtlasRect::new(free.x + width, free.y, w, free.height);
            (bottom, right)
        };

        if !bottom.is_empty() {
            self.push_and_coalesce(bottom);
        }
        if !right.is_empty() {
            self.push_and_coalesce(right);
        }
    }

    /// Verifies that no two free rectangles overlap and all lie inside `(max_w, max_h)`.
    pub fn verify_invariants(&self, max_w: u32, max_h: u32) -> Result<(), String> {
        let bounds = AtlasRect::new(0, 0, max_w, max_h);
        for (i, r) in self.free_rects.iter().enumerate() {
            if r.is_empty() {
                return Err(format!("waste map rect {i} is empty"));
            }
            if !bounds.contains_rect(*r) {
                return Err(format!(
                    "waste map rect {i} ({r:?}) exceeds bounds {max_w}x{max_h}"
                ));
            }
            for (j, other) in self.free_rects.iter().enumerate().skip(i + 1) {
                if r.intersects(*other) {
                    return Err(format!(
                        "waste map rects {i} ({r:?}) and {j} ({other:?}) overlap"
                    ));
                }
            }
        }
        Ok(())
    }
}

impl Default for WasteMap {
    fn default() -> Self {
        Self::new()
    }
}

/// A single horizontal segment of the skyline envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkylineNode {
    /// Left X coordinate of this skyline segment.
    pub x: u32,
    /// Current occupied top Y coordinate along this segment.
    pub y: u32,
    /// Horizontal span of this segment in texels.
    pub width: u32,
}

impl SkylineNode {
    /// Exclusive right X coordinate of this skyline segment.
    #[inline]
    pub const fn right(self) -> u32 {
        self.x.saturating_add(self.width)
    }
}

/// Configuration parameters for [`SkylineAtlasAllocator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkylineConfig {
    /// Placement heuristic (`BottomLeft` or `MinWasteFit`).
    pub heuristic: SkylineHeuristic,
    /// Whether to capture sub-skyline waste gaps and deallocated rects in a [`WasteMap`].
    pub use_waste_map: bool,
    /// Maximum number of free rects retained in the waste map.
    pub max_waste_rects: usize,
}

impl Default for SkylineConfig {
    fn default() -> Self {
        Self {
            heuristic: SkylineHeuristic::MinWasteFit,
            use_waste_map: true,
            max_waste_rects: 4096,
        }
    }
}

/// High-utilization 2D Skyline bin packer with skyline-node merging and
/// [`WasteMap`] free-rectangle reclamation.
#[derive(Debug, Clone)]
pub struct SkylineAtlasAllocator {
    width: u32,
    height: u32,
    config: SkylineConfig,
    skyline: Vec<SkylineNode>,
    waste_map: WasteMap,
    allocated_area: u64,
    allocation_count: usize,
}

impl SkylineAtlasAllocator {
    /// Creates a new Skyline allocator for a `width × height` surface using
    /// default configuration (`MinWasteFit` + `WasteMap` enabled).
    pub fn new(width: u32, height: u32) -> Self {
        Self::with_config(width, height, SkylineConfig::default())
    }

    /// Creates a new Skyline allocator with explicit configuration.
    pub fn with_config(width: u32, height: u32, config: SkylineConfig) -> Self {
        let skyline = if width > 0 && height > 0 {
            vec![SkylineNode { x: 0, y: 0, width }]
        } else {
            Vec::new()
        };
        Self {
            width,
            height,
            config,
            skyline,
            waste_map: WasteMap::with_capacity_limit(config.max_waste_rects),
            allocated_area: 0,
            allocation_count: 0,
        }
    }

    /// Surface width in texels.
    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Surface height in texels.
    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Active configuration.
    #[inline]
    pub const fn config(&self) -> SkylineConfig {
        self.config
    }

    /// Current skyline nodes from left to right.
    #[inline]
    pub fn skyline_nodes(&self) -> &[SkylineNode] {
        &self.skyline
    }

    /// Read-only reference to the internal waste map.
    #[inline]
    pub fn waste_map(&self) -> &WasteMap {
        &self.waste_map
    }

    /// Total texel area currently allocated.
    #[inline]
    pub const fn allocated_area(&self) -> u64 {
        self.allocated_area
    }

    /// Total texel area of the surface.
    #[inline]
    pub const fn total_area(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Unallocated texel area remaining.
    #[inline]
    pub const fn free_area(&self) -> u64 {
        self.total_area().saturating_sub(self.allocated_area)
    }

    /// Number of currently live allocations.
    #[inline]
    pub const fn allocation_count(&self) -> usize {
        self.allocation_count
    }

    /// Surface occupancy ratio in `[0.0, 1.0]`.
    #[inline]
    pub fn occupancy(&self) -> f32 {
        let total = self.total_area();
        if total == 0 {
            0.0
        } else {
            (self.allocated_area as f64 / total as f64) as f32
        }
    }

    /// Total texel area beneath the skyline envelope (allocated + trapped waste).
    pub fn skyline_envelope_area(&self) -> u64 {
        self.skyline
            .iter()
            .map(|n| (n.width as u64) * (n.y as u64))
            .sum()
    }

    /// Estimated external fragmentation ratio in `[0.0, 1.0]`.
    pub fn fragmentation_ratio(&self) -> f32 {
        let env = self.skyline_envelope_area();
        if env == 0 {
            return 0.0;
        }
        let dead = env.saturating_sub(self.allocated_area);
        (dead as f64 / env as f64).clamp(0.0, 1.0) as f32
    }

    /// Resets the allocator to empty with the same dimensions.
    pub fn clear(&mut self) {
        self.skyline.clear();
        if self.width > 0 && self.height > 0 {
            self.skyline.push(SkylineNode {
                x: 0,
                y: 0,
                width: self.width,
            });
        }
        self.waste_map.clear();
        self.allocated_area = 0;
        self.allocation_count = 0;
    }

    /// Resets the allocator to empty with new dimensions.
    pub fn reset(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.clear();
    }

    /// Allocates a `width × height` rectangle, returning `None` if it does not fit.
    pub fn allocate(&mut self, width: u32, height: u32) -> Option<AtlasRect> {
        if width == 0 || height == 0 || width > self.width || height > self.height {
            return None;
        }

        // First try to reclaim from the waste map (deallocated holes and sub-skyline pockets).
        if self.config.use_waste_map
            && let Some(rect) = self.waste_map.allocate(width, height)
        {
            self.allocated_area = self.allocated_area.saturating_add(rect.area());
            self.allocation_count += 1;
            return Some(rect);
        }

        // Evaluate candidate skyline positions.
        let placement = match self.config.heuristic {
            SkylineHeuristic::BottomLeft => self.find_bottom_left(width, height),
            SkylineHeuristic::MinWasteFit => self.find_min_waste_fit(width, height),
        }?;

        let (best_idx, placed) = placement;
        self.add_skyline_level(best_idx, placed);
        self.allocated_area = self.allocated_area.saturating_add(placed.area());
        self.allocation_count += 1;
        Some(placed)
    }

    /// Returns a previously allocated rectangle back to the allocator's waste map.
    ///
    /// Returns `true` if the rectangle was valid and accepted.
    pub fn deallocate(&mut self, rect: AtlasRect) -> bool {
        if rect.is_empty() || rect.right() > self.width || rect.bottom() > self.height {
            return false;
        }
        let area = rect.area();
        if area > self.allocated_area || self.allocation_count == 0 {
            return false;
        }
        self.allocated_area -= area;
        self.allocation_count -= 1;

        if self.allocation_count == 0 {
            // Completely empty — collapse skyline back to y = 0 immediately.
            self.clear();
            return true;
        }

        if self.config.use_waste_map {
            self.waste_map.insert_rect(rect);
        }
        true
    }

    /// Checks whether a `width × height` rect fits at skyline node `node_idx`,
    /// returning the required placement Y coordinate.
    fn rect_fits_at(&self, node_idx: usize, width: u32, height: u32) -> Option<u32> {
        let x = self.skyline[node_idx].x;
        if x.saturating_add(width) > self.width {
            return None;
        }
        let mut width_left = width;
        let mut i = node_idx;
        let mut y = self.skyline[node_idx].y;
        while width_left > 0 {
            if i >= self.skyline.len() {
                return None;
            }
            y = y.max(self.skyline[i].y);
            if y.saturating_add(height) > self.height {
                return None;
            }
            if self.skyline[i].width >= width_left {
                break;
            }
            width_left -= self.skyline[i].width;
            i += 1;
        }
        Some(y)
    }

    /// Computes `(y, wasted_area)` for placing `width × height` at `node_idx`.
    fn rect_fits_with_waste(&self, node_idx: usize, width: u32, height: u32) -> Option<(u32, u64)> {
        let y = self.rect_fits_at(node_idx, width, height)?;
        let x = self.skyline[node_idx].x;
        let x_end = x + width;
        let mut wasted: u64 = 0;

        for node in &self.skyline[node_idx..] {
            if node.x >= x_end {
                break;
            }
            let seg_end = node.right().min(x_end);
            let overlap_w = seg_end.saturating_sub(node.x) as u64;
            let gap_h = y.saturating_sub(node.y) as u64;
            wasted = wasted.saturating_add(overlap_w * gap_h);
        }
        Some((y, wasted))
    }

    /// Bottom-Left placement: minimize `y + height`, tie-break by smallest `width` of
    /// supporting segment then smallest `x`.
    fn find_bottom_left(&self, width: u32, height: u32) -> Option<(usize, AtlasRect)> {
        let mut best_height = u32::MAX;
        let mut best_width = u32::MAX;
        let mut best_idx: Option<usize> = None;
        let mut best_rect = AtlasRect::EMPTY;

        for i in 0..self.skyline.len() {
            if let Some(y) = self.rect_fits_at(i, width, height) {
                let top = y + height;
                if top < best_height
                    || (top == best_height && self.skyline[i].width < best_width)
                {
                    best_height = top;
                    best_width = self.skyline[i].width;
                    best_idx = Some(i);
                    best_rect = AtlasRect::new(self.skyline[i].x, y, width, height);
                }
            }
        }
        best_idx.map(|idx| (idx, best_rect))
    }

    /// Min-Waste-Fit placement: minimize wasted area under the rect, tie-break
    /// by lowest top edge `y + height`.
    fn find_min_waste_fit(&self, width: u32, height: u32) -> Option<(usize, AtlasRect)> {
        let mut best_waste = u64::MAX;
        let mut best_top = u32::MAX;
        let mut best_idx: Option<usize> = None;
        let mut best_rect = AtlasRect::EMPTY;

        for i in 0..self.skyline.len() {
            if let Some((y, wasted)) = self.rect_fits_with_waste(i, width, height) {
                let top = y + height;
                if wasted < best_waste || (wasted == best_waste && top < best_top) {
                    best_waste = wasted;
                    best_top = top;
                    best_idx = Some(i);
                    best_rect = AtlasRect::new(self.skyline[i].x, y, width, height);
                }
            }
        }
        best_idx.map(|idx| (idx, best_rect))
    }

    /// Updates the skyline contour after placing `rect` at `node_idx`, recording
    /// any newly formed waste pockets into the waste map and merging adjacent
    /// equal-height skyline nodes.
    fn add_skyline_level(&mut self, node_idx: usize, rect: AtlasRect) {
        if self.config.use_waste_map {
            self.record_waste_under_rect(node_idx, rect);
        }

        let new_node = SkylineNode {
            x: rect.x,
            y: rect.bottom(),
            width: rect.width,
        };
        self.skyline.insert(node_idx, new_node);

        // Clip or remove all subsequent skyline nodes covered by `new_node`.
        let i = node_idx + 1;
        while i < self.skyline.len() {
            let prev_right = self.skyline[i - 1].right();
            if self.skyline[i].x < prev_right {
                let shrink = prev_right - self.skyline[i].x;
                if self.skyline[i].width <= shrink {
                    self.skyline.remove(i);
                    continue;
                } else {
                    self.skyline[i].x += shrink;
                    self.skyline[i].width -= shrink;
                    break;
                }
            } else {
                break;
            }
        }

        self.merge_skylines();
    }

    /// Captures all sub-skyline rectangular pockets between the old skyline
    /// segments and the bottom edge of `rect` into `self.waste_map`.
    fn record_waste_under_rect(&mut self, node_idx: usize, rect: AtlasRect) {
        let rect_right = rect.right();
        let mut waste_rects = Vec::new();
        for node in &self.skyline[node_idx..] {
            if node.x >= rect_right {
                break;
            }
            if node.y < rect.y {
                let seg_right = node.right().min(rect_right);
                let seg_w = seg_right.saturating_sub(node.x);
                let gap_h = rect.y - node.y;
                if seg_w > 0 && gap_h > 0 {
                    waste_rects.push(AtlasRect::new(node.x, node.y, seg_w, gap_h));
                }
            }
        }
        for wrect in waste_rects {
            self.waste_map.insert_rect(wrect);
        }
    }

    /// Merges adjacent skyline segments that share the exact same `y` coordinate.
    fn merge_skylines(&mut self) {
        let mut i = 0;
        while i + 1 < self.skyline.len() {
            if self.skyline[i].y == self.skyline[i + 1].y {
                self.skyline[i].width = self.skyline[i]
                    .width
                    .saturating_add(self.skyline[i + 1].width);
                self.skyline.remove(i + 1);
            } else {
                i += 1;
            }
        }
    }

    /// Verifies all structural invariants of the skyline and waste map.
    pub fn verify_invariants(&self) -> Result<(), String> {
        if self.width == 0 || self.height == 0 {
            if !self.skyline.is_empty() {
                return Err("zero-sized skyline allocator must have empty skyline".to_string());
            }
            return Ok(());
        }
        if self.skyline.is_empty() {
            return Err("non-empty skyline allocator has no skyline nodes".to_string());
        }
        let mut expected_x = 0u32;
        for (idx, node) in self.skyline.iter().enumerate() {
            if node.x != expected_x {
                return Err(format!(
                    "skyline discontinuity at node {idx}: expected x={expected_x}, got {}",
                    node.x
                ));
            }
            if node.width == 0 {
                return Err(format!("skyline node {idx} has zero width"));
            }
            if node.y > self.height {
                return Err(format!(
                    "skyline node {idx} y={} exceeds surface height {}",
                    node.y, self.height
                ));
            }
            if idx > 0 && self.skyline[idx - 1].y == node.y {
                return Err(format!(
                    "unmerged adjacent skyline nodes at {} and {idx} with y={}",
                    idx - 1,
                    node.y
                ));
            }
            expected_x = node.right();
        }
        if expected_x != self.width {
            return Err(format!(
                "skyline total span {expected_x} does not match width {}",
                self.width
            ));
        }
        if self.allocated_area > self.total_area() {
            return Err(format!(
                "allocated_area {} exceeds total_area {}",
                self.allocated_area,
                self.total_area()
            ));
        }
        self.waste_map.verify_invariants(self.width, self.height)?;
        Ok(())
    }
}

/// Placement heuristic for [`ShelfAtlasAllocator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ShelfHeuristic {
    /// Picks the shelf whose height is closest to the requested height.
    #[default]
    BestHeightFit,
    /// Picks the first shelf that can accommodate the rectangle.
    FirstFit,
    /// Continues from the most recently used shelf before scanning others.
    NextFit,
}

/// Configuration for [`ShelfAtlasAllocator`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShelfConfig {
    /// Shelf selection heuristic.
    pub heuristic: ShelfHeuristic,
    /// Quantize newly created shelf heights up to multiples of this value
    /// (e.g. 4 or 8 texels) to improve shelf sharing across similar glyph sizes.
    pub height_quantum: u32,
    /// Maximum ratio `shelf_height / req_height` allowed when reusing an
    /// existing shelf (prevents tiny glyphs from wasting tall shelves).
    pub max_height_waste_ratio: f32,
}

impl Default for ShelfConfig {
    fn default() -> Self {
        Self {
            heuristic: ShelfHeuristic::BestHeightFit,
            height_quantum: 4,
            max_height_waste_ratio: 1.75,
        }
    }
}

/// A horizontal row inside a [`ShelfAtlasAllocator`].
#[derive(Debug, Clone)]
pub struct ShelfRow {
    /// Top Y coordinate of this shelf.
    pub y: u32,
    /// Fixed height of this shelf.
    pub height: u32,
    /// Next unallocated X cursor on the right side of this shelf.
    pub cursor_x: u32,
    /// Number of live allocations on this shelf.
    pub live_count: u32,
    /// Sum of allocated texel areas on this shelf.
    pub allocated_area: u64,
    /// Recycled horizontal free spans `(x, width)` from deallocated entries.
    free_spans: Vec<(u32, u32)>,
}

impl ShelfRow {
    fn new(y: u32, height: u32) -> Self {
        Self {
            y,
            height,
            cursor_x: 0,
            live_count: 0,
            allocated_area: 0,
            free_spans: Vec::new(),
        }
    }

    /// Tries to allocate `width` horizontally from recycled free spans or the
    /// right tail of the shelf.
    fn try_allocate(&mut self, width: u32, req_height: u32, page_width: u32) -> Option<AtlasRect> {
        // First check recycled horizontal spans (best-fit width).
        let mut best_span: Option<(usize, u32)> = None;
        for (idx, &(_sx, sw)) in self.free_spans.iter().enumerate() {
            if sw >= width {
                let waste = sw - width;
                if best_span.is_none_or(|(_, best_w)| waste < best_w) {
                    best_span = Some((idx, waste));
                }
            }
        }
        if let Some((idx, _)) = best_span {
            let (sx, sw) = self.free_spans.swap_remove(idx);
            let rem = sw - width;
            if rem > 0 {
                self.free_spans.push((sx + width, rem));
            }
            self.live_count += 1;
            self.allocated_area = self
                .allocated_area
                .saturating_add((width as u64) * (req_height as u64));
            return Some(AtlasRect::new(sx, self.y, width, req_height));
        }

        // Otherwise allocate from the right tail.
        if self.cursor_x.saturating_add(width) <= page_width {
            let x = self.cursor_x;
            self.cursor_x += width;
            self.live_count += 1;
            self.allocated_area = self
                .allocated_area
                .saturating_add((width as u64) * (req_height as u64));
            return Some(AtlasRect::new(x, self.y, width, req_height));
        }
        None
    }

    /// Returns a horizontal span `[x, x + width)` back to this shelf and merges
    /// adjacent free spans / rewinds `cursor_x`.
    fn deallocate(&mut self, rect: AtlasRect) -> bool {
        if self.live_count == 0 || rect.y != self.y || rect.height > self.height {
            return false;
        }
        self.live_count -= 1;
        self.allocated_area = self.allocated_area.saturating_sub(rect.area());

        if self.live_count == 0 {
            self.cursor_x = 0;
            self.free_spans.clear();
            return true;
        }

        // Insert and coalesce horizontal spans.
        self.free_spans.push((rect.x, rect.width));
        self.free_spans.sort_unstable_by_key(|&(x, _)| x);
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(self.free_spans.len());
        for (sx, sw) in self.free_spans.drain(..) {
            if let Some(last) = merged.last_mut()
                && last.0.saturating_add(last.1) == sx
            {
                last.1 = last.1.saturating_add(sw);
                continue;
            }
            merged.push((sx, sw));
        }
        // Rewind cursor_x if the rightmost free span touches cursor_x.
        while let Some(&(sx, sw)) = merged.last() {
            if sx.saturating_add(sw) == self.cursor_x {
                self.cursor_x = sx;
                merged.pop();
            } else {
                break;
            }
        }
        self.free_spans = merged;
        true
    }
}

/// Fast Shelf bin-packing allocator tailored for uniform or quantized glyph heights.
#[derive(Debug, Clone)]
pub struct ShelfAtlasAllocator {
    width: u32,
    height: u32,
    config: ShelfConfig,
    shelves: Vec<ShelfRow>,
    next_shelf_y: u32,
    last_shelf_idx: usize,
    allocated_area: u64,
    allocation_count: usize,
}

impl ShelfAtlasAllocator {
    /// Creates a new Shelf allocator with default configuration.
    pub fn new(width: u32, height: u32) -> Self {
        Self::with_config(width, height, ShelfConfig::default())
    }

    /// Creates a new Shelf allocator with explicit configuration.
    pub fn with_config(width: u32, height: u32, config: ShelfConfig) -> Self {
        Self {
            width,
            height,
            config,
            shelves: Vec::new(),
            next_shelf_y: 0,
            last_shelf_idx: 0,
            allocated_area: 0,
            allocation_count: 0,
        }
    }

    /// Surface width in texels.
    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Surface height in texels.
    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Read-only slice of current shelves.
    #[inline]
    pub fn shelves(&self) -> &[ShelfRow] {
        &self.shelves
    }

    /// Total allocated texel area.
    #[inline]
    pub const fn allocated_area(&self) -> u64 {
        self.allocated_area
    }

    /// Total surface texel area.
    #[inline]
    pub const fn total_area(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Number of live allocations.
    #[inline]
    pub const fn allocation_count(&self) -> usize {
        self.allocation_count
    }

    /// Surface occupancy ratio in `[0.0, 1.0]`.
    #[inline]
    pub fn occupancy(&self) -> f32 {
        let total = self.total_area();
        if total == 0 {
            0.0
        } else {
            (self.allocated_area as f64 / total as f64) as f32
        }
    }

    /// Fragmentation ratio relative to the total shelf-covered area.
    pub fn fragmentation_ratio(&self) -> f32 {
        let shelf_area: u64 = self
            .shelves
            .iter()
            .map(|s| (self.width as u64) * (s.height as u64))
            .sum();
        if shelf_area == 0 {
            return 0.0;
        }
        let dead = shelf_area.saturating_sub(self.allocated_area);
        (dead as f64 / shelf_area as f64).clamp(0.0, 1.0) as f32
    }

    /// Clears all shelves and allocations.
    pub fn clear(&mut self) {
        self.shelves.clear();
        self.next_shelf_y = 0;
        self.last_shelf_idx = 0;
        self.allocated_area = 0;
        self.allocation_count = 0;
    }

    /// Resets dimensions and clears all state.
    pub fn reset(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.clear();
    }

    /// Quantizes a requested height up to `height_quantum` without exceeding
    /// remaining vertical space.
    fn quantized_shelf_height(&self, req_height: u32) -> u32 {
        let q = self.config.height_quantum.max(1);
        let rem = req_height % q;
        let rounded = if rem == 0 {
            req_height
        } else {
            req_height.saturating_add(q - rem)
        };
        let remaining_y = self.height.saturating_sub(self.next_shelf_y);
        if rounded <= remaining_y {
            rounded
        } else {
            req_height
        }
    }

    /// Returns whether an existing shelf is height-compatible with `req_height`.
    fn shelf_accepts_height(&self, shelf_h: u32, req_height: u32) -> bool {
        if shelf_h < req_height {
            return false;
        }
        let max_h = ((req_height as f32) * self.config.max_height_waste_ratio.max(1.0)).ceil()
            as u32;
        shelf_h <= max_h.max(req_height.saturating_add(self.config.height_quantum))
    }

    /// Checks whether a shelf currently has horizontal room for `width`.
    fn shelf_has_horizontal_room(&self, shelf: &ShelfRow, width: u32) -> bool {
        if shelf.cursor_x.saturating_add(width) <= self.width {
            return true;
        }
        shelf.free_spans.iter().any(|&(_, sw)| sw >= width)
    }

    /// Allocates a `width × height` rectangle on an existing or newly opened shelf.
    pub fn allocate(&mut self, width: u32, height: u32) -> Option<AtlasRect> {
        if width == 0 || height == 0 || width > self.width || height > self.height {
            return None;
        }

        // Try existing shelves according to heuristic.
        let chosen_idx = match self.config.heuristic {
            ShelfHeuristic::BestHeightFit => {
                let mut best: Option<(usize, u32)> = None;
                for (idx, shelf) in self.shelves.iter().enumerate() {
                    if self.shelf_accepts_height(shelf.height, height)
                        && self.shelf_has_horizontal_room(shelf, width)
                    {
                        let diff = shelf.height - height;
                        if best.is_none_or(|(_, best_diff)| diff < best_diff) {
                            best = Some((idx, diff));
                        }
                    }
                }
                best.map(|(idx, _)| idx)
            }
            ShelfHeuristic::FirstFit => self.shelves.iter().enumerate().find_map(|(idx, shelf)| {
                if self.shelf_accepts_height(shelf.height, height)
                    && self.shelf_has_horizontal_room(shelf, width)
                {
                    Some(idx)
                } else {
                    None
                }
            }),
            ShelfHeuristic::NextFit => {
                let n = self.shelves.len();
                let mut found = None;
                for offset in 0..n {
                    let idx = (self.last_shelf_idx + offset) % n;
                    let shelf = &self.shelves[idx];
                    if self.shelf_accepts_height(shelf.height, height)
                        && self.shelf_has_horizontal_room(shelf, width)
                    {
                        found = Some(idx);
                        break;
                    }
                }
                found
            }
        };

        if let Some(idx) = chosen_idx
            && let Some(rect) = self.shelves[idx].try_allocate(width, height, self.width)
        {
            self.last_shelf_idx = idx;
            self.allocated_area = self.allocated_area.saturating_add(rect.area());
            self.allocation_count += 1;
            return Some(rect);
        }

        // Open a new shelf if vertical room remains.
        let shelf_h = self.quantized_shelf_height(height);
        if self.next_shelf_y.saturating_add(shelf_h) <= self.height {
            let mut row = ShelfRow::new(self.next_shelf_y, shelf_h);
            let rect = row.try_allocate(width, height, self.width)?;
            self.next_shelf_y += shelf_h;
            let idx = self.shelves.len();
            self.shelves.push(row);
            self.last_shelf_idx = idx;
            self.allocated_area = self.allocated_area.saturating_add(rect.area());
            self.allocation_count += 1;
            return Some(rect);
        }

        // Fallback: relax height-waste ratio and try any tall-enough existing shelf.
        let mut fallback: Option<(usize, u32)> = None;
        for (idx, shelf) in self.shelves.iter().enumerate() {
            if shelf.height >= height && self.shelf_has_horizontal_room(shelf, width) {
                let diff = shelf.height - height;
                if fallback.is_none_or(|(_, best_diff)| diff < best_diff) {
                    fallback = Some((idx, diff));
                }
            }
        }
        if let Some((idx, _)) = fallback
            && let Some(rect) = self.shelves[idx].try_allocate(width, height, self.width)
        {
            self.last_shelf_idx = idx;
            self.allocated_area = self.allocated_area.saturating_add(rect.area());
            self.allocation_count += 1;
            return Some(rect);
        }

        None
    }

    /// Deallocates a rectangle from its owning shelf, reclaiming trailing empty
    /// shelves when possible.
    pub fn deallocate(&mut self, rect: AtlasRect) -> bool {
        if rect.is_empty() || rect.right() > self.width || rect.bottom() > self.height {
            return false;
        }
        let Some(idx) = self
            .shelves
            .iter()
            .position(|s| rect.y == s.y && rect.height <= s.height)
        else {
            return false;
        };

        if !self.shelves[idx].deallocate(rect) {
            return false;
        }
        self.allocated_area = self.allocated_area.saturating_sub(rect.area());
        self.allocation_count = self.allocation_count.saturating_sub(1);

        // Pop trailing empty shelves to recover vertical space.
        while let Some(last) = self.shelves.last() {
            if last.live_count == 0 {
                let popped = self.shelves.pop().unwrap();
                self.next_shelf_y = popped.y;
            } else {
                break;
            }
        }
        if self.last_shelf_idx >= self.shelves.len() {
            self.last_shelf_idx = self.shelves.len().saturating_sub(1);
        }
        true
    }

    /// Verifies shelf ordering, non-overlapping spans, and bounds invariants.
    pub fn verify_invariants(&self) -> Result<(), String> {
        let mut expected_y = 0u32;
        for (idx, shelf) in self.shelves.iter().enumerate() {
            if shelf.y != expected_y {
                return Err(format!(
                    "shelf {idx} y={} != expected {expected_y}",
                    shelf.y
                ));
            }
            if shelf.height == 0 {
                return Err(format!("shelf {idx} has zero height"));
            }
            if shelf.cursor_x > self.width {
                return Err(format!(
                    "shelf {idx} cursor_x={} > width={}",
                    shelf.cursor_x, self.width
                ));
            }
            for w in shelf.free_spans.windows(2) {
                if w[0].0.saturating_add(w[0].1) > w[1].0 {
                    return Err(format!("shelf {idx} has overlapping free spans"));
                }
            }
            if let Some(&(sx, sw)) = shelf.free_spans.last()
                && sx.saturating_add(sw) > shelf.cursor_x
            {
                return Err(format!("shelf {idx} free span exceeds cursor_x"));
            }
            expected_y = shelf.y.saturating_add(shelf.height);
        }
        if expected_y != self.next_shelf_y {
            return Err(format!(
                "shelf sum height {expected_y} != next_shelf_y {}",
                self.next_shelf_y
            ));
        }
        if self.next_shelf_y > self.height {
            return Err(format!(
                "next_shelf_y {} exceeds surface height {}",
                self.next_shelf_y, self.height
            ));
        }
        Ok(())
    }
}

/// General-purpose 2D Guillotine bin-packing allocator built on [`WasteMap`].
#[derive(Debug, Clone)]
pub struct GuillotineAtlasAllocator {
    width: u32,
    height: u32,
    free_list: WasteMap,
    allocated_area: u64,
    allocation_count: usize,
}

impl GuillotineAtlasAllocator {
    /// Creates a new Guillotine allocator covering `[0, width) × [0, height)`.
    pub fn new(
        width: u32,
        height: u32,
        split_rule: GuillotineSplitRule,
        select_heuristic: GuillotineSelectHeuristic,
    ) -> Self {
        let mut free_list = WasteMap::with_capacity_limit(8192).with_rules(split_rule, select_heuristic);
        if width > 0 && height > 0 {
            free_list.insert_rect(AtlasRect::new(0, 0, width, height));
        }
        Self {
            width,
            height,
            free_list,
            allocated_area: 0,
            allocation_count: 0,
        }
    }

    /// Allocates a `width × height` rectangle.
    pub fn allocate(&mut self, width: u32, height: u32) -> Option<AtlasRect> {
        let rect = self.free_list.allocate(width, height)?;
        self.allocated_area = self.allocated_area.saturating_add(rect.area());
        self.allocation_count += 1;
        Some(rect)
    }

    /// Returns a rectangle to the guillotine free list with coalescing.
    pub fn deallocate(&mut self, rect: AtlasRect) -> bool {
        if rect.is_empty() || rect.right() > self.width || rect.bottom() > self.height {
            return false;
        }
        let area = rect.area();
        if area > self.allocated_area || self.allocation_count == 0 {
            return false;
        }
        self.allocated_area -= area;
        self.allocation_count -= 1;
        self.free_list.insert_rect(rect);
        true
    }

    /// Clears all allocations and resets to a single full-surface free rect.
    pub fn clear(&mut self) {
        self.free_list.clear();
        if self.width > 0 && self.height > 0 {
            self.free_list
                .insert_rect(AtlasRect::new(0, 0, self.width, self.height));
        }
        self.allocated_area = 0;
        self.allocation_count = 0;
    }

    /// Occupancy ratio in `[0.0, 1.0]`.
    pub fn occupancy(&self) -> f32 {
        let total = (self.width as u64) * (self.height as u64);
        if total == 0 {
            0.0
        } else {
            (self.allocated_area as f64 / total as f64) as f32
        }
    }

    /// Verifies non-overlapping free rectangles within surface bounds.
    pub fn verify_invariants(&self) -> Result<(), String> {
        self.free_list.verify_invariants(self.width, self.height)
    }
}

// ============================================================================
// Section 3: Multi-Page GPU Texture Atlas Manager, Dirty Rects, Compaction & LRU
// ============================================================================

/// A dirty sub-rectangle on an atlas page awaiting GPU upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasDirtyRect {
    /// Target atlas page.
    pub page_id: AtlasPageId,
    /// Dirty texel region on the page.
    pub rect: AtlasRect,
}

/// Tracks and spatially coalesces per-frame dirty rectangles on a single page.
///
/// Adjacent or nearby dirty uploads are merged whenever the bounding union
/// introduces no more than `merge_slack_texels` of extra texel area, collapsing
/// hundreds of tiny glyph uploads into a handful of DMA copy commands without
/// bloating transfer bandwidth.
#[derive(Debug, Clone)]
pub struct DirtyRectTracker {
    page_id: AtlasPageId,
    page_width: u32,
    page_height: u32,
    merge_slack_texels: u64,
    max_rects_before_merge: usize,
    rects: Vec<AtlasRect>,
}

impl DirtyRectTracker {
    /// Creates a new tracker for a page of `(page_width, page_height)`.
    pub fn new(
        page_id: AtlasPageId,
        page_width: u32,
        page_height: u32,
        merge_slack_texels: u32,
    ) -> Self {
        Self {
            page_id,
            page_width,
            page_height,
            merge_slack_texels: merge_slack_texels as u64,
            max_rects_before_merge: 64,
            rects: Vec::new(),
        }
    }

    /// Marks `rect` as dirty (clamped to page bounds) and merges with existing
    /// dirty rectangles when beneficial.
    pub fn mark_dirty(&mut self, rect: AtlasRect) {
        let clamped = rect.clamp_to_bounds(self.page_width, self.page_height);
        if clamped.is_empty() {
            return;
        }
        // Fast path: if already contained by an existing dirty rect, skip.
        for existing in &self.rects {
            if existing.contains_rect(clamped) {
                return;
            }
        }
        self.rects.push(clamped);
        if self.rects.len() >= self.max_rects_before_merge {
            self.coalesce();
        }
    }

    /// Marks the entire page as dirty, discarding finer-grained rects.
    pub fn mark_full_page(&mut self) {
        self.rects.clear();
        if self.page_width > 0 && self.page_height > 0 {
            self.rects
                .push(AtlasRect::new(0, 0, self.page_width, self.page_height));
        }
    }

    /// Returns `true` if no dirty regions are pending.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Returns the number of currently pending dirty rects.
    #[inline]
    pub fn len(&self) -> usize {
        self.rects.len()
    }

    /// Coalesces overlapping and low-slack nearby dirty rectangles.
    pub fn coalesce(&mut self) {
        if self.rects.len() <= 1 {
            return;
        }
        let mut changed = true;
        while changed {
            changed = false;
            let mut i = 0;
            while i < self.rects.len() {
                let mut j = i + 1;
                while j < self.rects.len() {
                    let a = self.rects[i];
                    let b = self.rects[j];
                    let u = a.union(b);
                    let sum_area = a.area().saturating_add(b.area());
                    let slack = u.area().saturating_sub(sum_area);
                    if a.touches_or_intersects(b) || slack <= self.merge_slack_texels {
                        self.rects[i] = u;
                        self.rects.swap_remove(j);
                        changed = true;
                    } else {
                        j += 1;
                    }
                }
                i += 1;
            }
        }
        // Sort by (y, x) for cache-friendly row-major staging extraction.
        self.rects.sort_unstable_by_key(|r| (r.y, r.x));
    }

    /// Coalesces and drains all pending dirty rectangles as [`AtlasDirtyRect`]s.
    pub fn drain_coalesced(&mut self) -> Vec<AtlasDirtyRect> {
        self.coalesce();
        let page_id = self.page_id;
        self.rects
            .drain(..)
            .map(|rect| AtlasDirtyRect { page_id, rect })
            .collect()
    }

    /// Clears all pending dirty rectangles without returning them.
    pub fn clear(&mut self) {
        self.rects.clear();
    }
}

/// A single Vulkan buffer-to-image copy command referencing a slice of a
/// [`DirtyUploadBatch`]'s staging buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyUploadCommand {
    /// Destination atlas page.
    pub page_id: AtlasPageId,
    /// Destination texel rectangle on the page.
    pub dst_rect: AtlasRect,
    /// Byte offset inside [`DirtyUploadBatch::staging_data`].
    pub staging_offset: usize,
    /// Byte length of this upload region in `staging_data`.
    pub byte_length: usize,
    /// Row stride in bytes in `staging_data` (aligned for Vulkan DMA).
    pub row_pitch_bytes: u32,
    /// Pixel format of the upload.
    pub format: AtlasPixelFormat,
}

/// Contiguous CPU-to-GPU staging upload batch emitted once per frame across all
/// modified atlas pages.
#[derive(Debug, Clone, Default)]
pub struct DirtyUploadBatch {
    /// Contiguous staging buffer containing row-aligned pixel data.
    pub staging_data: Vec<u8>,
    /// Ordered list of copy commands into GPU atlas textures.
    pub commands: Vec<DirtyUploadCommand>,
}

impl DirtyUploadBatch {
    /// Creates an empty upload batch.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if there are no copy commands to submit.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// Number of copy commands in this batch.
    #[inline]
    pub fn command_count(&self) -> usize {
        self.commands.len()
    }

    /// Total staging bytes to transfer to the GPU.
    #[inline]
    pub fn total_bytes(&self) -> usize {
        self.staging_data.len()
    }

    /// Total texels covered by all copy commands.
    pub fn total_texels(&self) -> u64 {
        self.commands.iter().map(|c| c.dst_rect.area()).sum()
    }

    /// Appends a dirty rectangle copied out of a page's tightly-packed CPU
    /// shadow buffer (`page_pixels` of dimensions `page_width × page_height`).
    pub fn append_from_shadow_buffer(
        &mut self,
        page_id: AtlasPageId,
        rect: AtlasRect,
        format: AtlasPixelFormat,
        page_width: u32,
        page_pixels: &[u8],
    ) {
        if rect.is_empty() {
            return;
        }
        let bpp = format.bytes_per_pixel();
        let align = format.staging_row_alignment() as usize;
        // Pad staging_offset to alignment boundary.
        let rem = self.staging_data.len() % align;
        if rem != 0 {
            self.staging_data
                .resize(self.staging_data.len() + (align - rem), 0);
        }
        let staging_offset = self.staging_data.len();
        let row_pitch = format.aligned_row_pitch(rect.width) as usize;
        let copy_row_bytes = (rect.width as usize) * bpp;
        let src_stride = (page_width as usize) * bpp;
        let total_cmd_bytes = row_pitch * (rect.height as usize);
        self.staging_data
            .resize(staging_offset + total_cmd_bytes, 0);

        for row in 0..(rect.height as usize) {
            let src_y = (rect.y as usize) + row;
            let src_start = src_y * src_stride + (rect.x as usize) * bpp;
            let src_end = src_start + copy_row_bytes;
            let dst_start = staging_offset + row * row_pitch;
            let dst_end = dst_start + copy_row_bytes;
            if src_end <= page_pixels.len() && dst_end <= self.staging_data.len() {
                self.staging_data[dst_start..dst_end]
                    .copy_from_slice(&page_pixels[src_start..src_end]);
            }
        }

        self.commands.push(DirtyUploadCommand {
            page_id,
            dst_rect: rect,
            staging_offset,
            byte_length: total_cmd_bytes,
            row_pitch_bytes: row_pitch as u32,
            format,
        });
    }
}

/// Packing strategy used by each [`AtlasPage`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AtlasPagePolicy {
    /// Skyline packer with configurable heuristic and waste-map recycling.
    Skyline(SkylineConfig),
    /// Shelf packer with configurable heuristic and height quantization.
    Shelf(ShelfConfig),
    /// Guillotine packer with configurable split and selection rules.
    Guillotine {
        /// Split rule.
        split_rule: GuillotineSplitRule,
        /// Selection heuristic.
        select_heuristic: GuillotineSelectHeuristic,
    },
}

impl Default for AtlasPagePolicy {
    fn default() -> Self {
        Self::Skyline(SkylineConfig::default())
    }
}

/// Internal polymorphic page allocator enum.
#[derive(Debug, Clone)]
enum PageAllocator {
    Skyline(SkylineAtlasAllocator),
    Shelf(ShelfAtlasAllocator),
    Guillotine(GuillotineAtlasAllocator),
}

impl PageAllocator {
    fn new(width: u32, height: u32, policy: AtlasPagePolicy) -> Self {
        match policy {
            AtlasPagePolicy::Skyline(cfg) => {
                Self::Skyline(SkylineAtlasAllocator::with_config(width, height, cfg))
            }
            AtlasPagePolicy::Shelf(cfg) => {
                Self::Shelf(ShelfAtlasAllocator::with_config(width, height, cfg))
            }
            AtlasPagePolicy::Guillotine {
                split_rule,
                select_heuristic,
            } => Self::Guillotine(GuillotineAtlasAllocator::new(
                width,
                height,
                split_rule,
                select_heuristic,
            )),
        }
    }

    fn allocate(&mut self, width: u32, height: u32) -> Option<AtlasRect> {
        match self {
            Self::Skyline(a) => a.allocate(width, height),
            Self::Shelf(a) => a.allocate(width, height),
            Self::Guillotine(a) => a.allocate(width, height),
        }
    }

    fn deallocate(&mut self, rect: AtlasRect) -> bool {
        match self {
            Self::Skyline(a) => a.deallocate(rect),
            Self::Shelf(a) => a.deallocate(rect),
            Self::Guillotine(a) => a.deallocate(rect),
        }
    }

    fn clear(&mut self) {
        match self {
            Self::Skyline(a) => a.clear(),
            Self::Shelf(a) => a.clear(),
            Self::Guillotine(a) => a.clear(),
        }
    }

    fn occupancy(&self) -> f32 {
        match self {
            Self::Skyline(a) => a.occupancy(),
            Self::Shelf(a) => a.occupancy(),
            Self::Guillotine(a) => a.occupancy(),
        }
    }

    fn fragmentation_ratio(&self) -> f32 {
        match self {
            Self::Skyline(a) => a.fragmentation_ratio(),
            Self::Shelf(a) => a.fragmentation_ratio(),
            Self::Guillotine(a) => 1.0 - a.occupancy(),
        }
    }

    fn waste_map_texels(&self) -> u64 {
        match self {
            Self::Skyline(a) => a.waste_map().total_free_area(),
            Self::Shelf(_) | Self::Guillotine(_) => 0,
        }
    }

    fn allocated_area(&self) -> u64 {
        match self {
            Self::Skyline(a) => a.allocated_area(),
            Self::Shelf(a) => a.allocated_area(),
            Self::Guillotine(a) => a.allocated_area,
        }
    }

    fn verify_invariants(&self) -> Result<(), String> {
        match self {
            Self::Skyline(a) => a.verify_invariants(),
            Self::Shelf(a) => a.verify_invariants(),
            Self::Guillotine(a) => a.verify_invariants(),
        }
    }
}

/// Relocation record emitted when a page is compacted/defragmented.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AllocationRelocation {
    /// Relocated allocation handle.
    pub allocation_id: AllocationId,
    /// Page containing the allocation.
    pub page_id: AtlasPageId,
    /// Previous full allocated rectangle.
    pub old_allocated_rect: AtlasRect,
    /// New full allocated rectangle.
    pub new_allocated_rect: AtlasRect,
    /// New inner content rectangle.
    pub new_inner_rect: AtlasRect,
    /// Updated UV coordinates for `new_inner_rect`.
    pub new_uv: UvRect,
    /// New page generation.
    pub new_generation: u32,
}

/// Summary report returned after compacting one or more pages.
#[derive(Debug, Clone)]
pub struct CompactionReport {
    /// Pages that were compacted.
    pub compacted_pages: Vec<AtlasPageId>,
    /// All relocated allocations with updated rects and UVs.
    pub relocations: Vec<AllocationRelocation>,
    /// Average fragmentation ratio before compaction.
    pub fragmentation_before: f32,
    /// Average fragmentation ratio after compaction.
    pub fragmentation_after: f32,
}

/// Metadata stored per live allocation on an [`AtlasPage`].
#[derive(Debug, Clone, Copy)]
struct PageAllocationEntry {
    allocated_rect: AtlasRect,
    inner_rect: AtlasRect,
    padding: u32,
    extrude_border: bool,
}

/// A single GPU texture atlas page with CPU shadow pixel buffer, bin packer,
/// dirty-rect tracker, border extrusion, and in-place compaction.
#[derive(Debug, Clone)]
pub struct AtlasPage {
    id: AtlasPageId,
    width: u32,
    height: u32,
    format: AtlasPixelFormat,
    policy: AtlasPagePolicy,
    allocator: PageAllocator,
    pixels: Vec<u8>,
    entries: HashMap<AllocationId, PageAllocationEntry>,
    dirty: DirtyRectTracker,
    generation: u32,
    created_frame: FrameIndex,
    last_used_frame: FrameIndex,
}

impl AtlasPage {
    /// Creates a new zero-initialized atlas page.
    pub fn new(
        id: AtlasPageId,
        width: u32,
        height: u32,
        format: AtlasPixelFormat,
        policy: AtlasPagePolicy,
        dirty_merge_slack_texels: u32,
        created_frame: FrameIndex,
    ) -> Result<Self, AtlasError> {
        if width == 0 || height == 0 {
            return Err(AtlasError::InvalidDimensions { width, height });
        }
        let byte_len = format.tight_byte_size(width, height);
        Ok(Self {
            id,
            width,
            height,
            format,
            policy,
            allocator: PageAllocator::new(width, height, policy),
            pixels: vec![0u8; byte_len],
            entries: HashMap::new(),
            dirty: DirtyRectTracker::new(id, width, height, dirty_merge_slack_texels),
            generation: 1,
            created_frame,
            last_used_frame: created_frame,
        })
    }

    /// Page identifier.
    #[inline]
    pub const fn id(&self) -> AtlasPageId {
        self.id
    }

    /// Page width in texels.
    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Page height in texels.
    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Pixel format.
    #[inline]
    pub const fn format(&self) -> AtlasPixelFormat {
        self.format
    }

    /// VRAM footprint of this page in bytes.
    #[inline]
    pub const fn vram_bytes(&self) -> usize {
        self.format.tight_byte_size(self.width, self.height)
    }

    /// Current page compaction generation.
    #[inline]
    pub const fn generation(&self) -> u32 {
        self.generation
    }

    /// Frame on which this page was created.
    #[inline]
    pub const fn created_frame(&self) -> FrameIndex {
        self.created_frame
    }

    /// Most recent frame on which an allocation on this page was touched.
    #[inline]
    pub const fn last_used_frame(&self) -> FrameIndex {
        self.last_used_frame
    }

    /// Number of live allocations on this page.
    #[inline]
    pub fn live_count(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no live allocations remain on this page.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Current occupancy ratio in `[0.0, 1.0]`.
    #[inline]
    pub fn occupancy(&self) -> f32 {
        self.allocator.occupancy()
    }

    /// Current fragmentation ratio in `[0.0, 1.0]`.
    #[inline]
    pub fn fragmentation_ratio(&self) -> f32 {
        self.allocator.fragmentation_ratio()
    }

    /// Read-only view of the CPU shadow pixel buffer.
    #[inline]
    pub fn shadow_pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Allocates a region for content of size `inner_width × inner_height` with
    /// `padding` texels on all 4 sides.
    pub fn allocate(
        &mut self,
        allocation_id: AllocationId,
        inner_width: u32,
        inner_height: u32,
        padding: u32,
        extrude_border: bool,
        frame: FrameIndex,
    ) -> Option<AtlasRegion> {
        let total_w = inner_width.checked_add(padding.checked_mul(2)?)?;
        let total_h = inner_height.checked_add(padding.checked_mul(2)?)?;
        let allocated_rect = self.allocator.allocate(total_w, total_h)?;
        let inner_rect = AtlasRect::new(
            allocated_rect.x + padding,
            allocated_rect.y + padding,
            inner_width,
            inner_height,
        );
        self.entries.insert(
            allocation_id,
            PageAllocationEntry {
                allocated_rect,
                inner_rect,
                padding,
                extrude_border,
            },
        );
        self.last_used_frame = frame;
        Some(AtlasRegion {
            allocation_id,
            page_id: self.id,
            allocated_rect,
            inner_rect,
            uv: inner_rect.to_uv(self.width, self.height),
            format: self.format,
            padding,
            generation: self.generation,
        })
    }

    /// Writes tightly-packed pixel data for `allocation_id` into the shadow
    /// buffer, applies optional 1px border extrusion, and marks the dirty rect.
    pub fn write_pixels(
        &mut self,
        allocation_id: AllocationId,
        src_pixels: &[u8],
    ) -> Result<(), AtlasError> {
        let entry = self
            .entries
            .get(&allocation_id)
            .copied()
            .ok_or(AtlasError::InvalidAllocationId(allocation_id))?;

        let bpp = self.format.bytes_per_pixel();
        let expected = self
            .format
            .tight_byte_size(entry.inner_rect.width, entry.inner_rect.height);
        if src_pixels.len() != expected {
            return Err(AtlasError::PixelBufferSizeMismatch {
                expected,
                actual: src_pixels.len(),
            });
        }

        let page_stride = (self.width as usize) * bpp;
        let row_bytes = (entry.inner_rect.width as usize) * bpp;

        // Zero-clear padding border first when padding > 0.
        if entry.padding > 0 {
            let full_row_bytes = (entry.allocated_rect.width as usize) * bpp;
            for r in 0..(entry.allocated_rect.height as usize) {
                let dst_y = (entry.allocated_rect.y as usize) + r;
                let dst_start = dst_y * page_stride + (entry.allocated_rect.x as usize) * bpp;
                self.pixels[dst_start..dst_start + full_row_bytes].fill(0);
            }
        }

        // Copy inner pixel rows.
        for r in 0..(entry.inner_rect.height as usize) {
            let src_start = r * row_bytes;
            let dst_y = (entry.inner_rect.y as usize) + r;
            let dst_start = dst_y * page_stride + (entry.inner_rect.x as usize) * bpp;
            self.pixels[dst_start..dst_start + row_bytes]
                .copy_from_slice(&src_pixels[src_start..src_start + row_bytes]);
        }

        // Extrude 1px edge border to prevent bilinear texture bleed.
        if entry.extrude_border && entry.padding >= 1 && !entry.inner_rect.is_empty() {
            self.extrude_inner_border(entry.inner_rect);
        }

        self.dirty.mark_dirty(entry.allocated_rect);
        Ok(())
    }

    /// Replicates the 4 edge pixel strips of `inner` outward by 1 texel into
    /// its surrounding padding border.
    fn extrude_inner_border(&mut self, inner: AtlasRect) {
        let bpp = self.format.bytes_per_pixel();
        let stride = (self.width as usize) * bpp;
        let ix = inner.x as usize;
        let iy = inner.y as usize;
        let iw = inner.width as usize;
        let ih = inner.height as usize;

        // Left & right columns (including inner rows)
        for r in 0..ih {
            let y = iy + r;
            let row_off = y * stride;
            let left_src = row_off + ix * bpp;
            let left_dst = row_off + (ix - 1) * bpp;
            self.pixels.copy_within(left_src..left_src + bpp, left_dst);

            let right_src = row_off + (ix + iw - 1) * bpp;
            let right_dst = row_off + (ix + iw) * bpp;
            self.pixels
                .copy_within(right_src..right_src + bpp, right_dst);
        }

        // Top & bottom rows (including the 2 extruded corner texels)
        let full_x = ix - 1;
        let full_w_bytes = (iw + 2) * bpp;
        let top_src = iy * stride + full_x * bpp;
        let top_dst = (iy - 1) * stride + full_x * bpp;
        self.pixels
            .copy_within(top_src..top_src + full_w_bytes, top_dst);

        let bot_src = (iy + ih - 1) * stride + full_x * bpp;
        let bot_dst = (iy + ih) * stride + full_x * bpp;
        self.pixels
            .copy_within(bot_src..bot_src + full_w_bytes, bot_dst);
    }

    /// Reads tightly-packed inner pixels for `allocation_id` out of the shadow buffer.
    pub fn read_pixels(&self, allocation_id: AllocationId) -> Result<Vec<u8>, AtlasError> {
        let entry = self
            .entries
            .get(&allocation_id)
            .copied()
            .ok_or(AtlasError::InvalidAllocationId(allocation_id))?;
        let bpp = self.format.bytes_per_pixel();
        let page_stride = (self.width as usize) * bpp;
        let row_bytes = (entry.inner_rect.width as usize) * bpp;
        let mut out = vec![0u8; row_bytes * (entry.inner_rect.height as usize)];
        for r in 0..(entry.inner_rect.height as usize) {
            let src_y = (entry.inner_rect.y as usize) + r;
            let src_start = src_y * page_stride + (entry.inner_rect.x as usize) * bpp;
            let dst_start = r * row_bytes;
            out[dst_start..dst_start + row_bytes]
                .copy_from_slice(&self.pixels[src_start..src_start + row_bytes]);
        }
        Ok(out)
    }

    /// Removes `allocation_id` from this page and reclaims its rectangle.
    pub fn deallocate(&mut self, allocation_id: AllocationId) -> Option<AtlasRect> {
        let entry = self.entries.remove(&allocation_id)?;
        let _ = self.allocator.deallocate(entry.allocated_rect);
        Some(entry.allocated_rect)
    }

    /// Marks this page as touched on `frame`.
    #[inline]
    pub fn touch(&mut self, frame: FrameIndex) {
        self.last_used_frame = frame;
    }

    /// Extracts coalesced dirty uploads from this page into `batch`.
    pub fn flush_dirty_into(&mut self, batch: &mut DirtyUploadBatch) {
        let dirty_rects = self.dirty.drain_coalesced();
        for d in dirty_rects {
            batch.append_from_shadow_buffer(
                self.id,
                d.rect,
                self.format,
                self.width,
                &self.pixels,
            );
        }
    }

    /// Defragments and repacks all live allocations on this page sorted by
    /// decreasing height/area into a fresh allocator and shadow pixel buffer.
    ///
    /// Preserves every pixel byte bit-for-bit, increments `generation`, marks
    /// the page dirty for GPU upload, and returns all [`AllocationRelocation`]s.
    pub fn compact(&mut self) -> Result<Vec<AllocationRelocation>, AtlasError> {
        if self.entries.is_empty() {
            self.allocator.clear();
            self.pixels.fill(0);
            self.dirty.clear();
            return Ok(Vec::new());
        }

        // Snapshot all live entries sorted by decreasing (height, width, id) for optimal packing.
        let mut items: Vec<(AllocationId, PageAllocationEntry)> =
            self.entries.iter().map(|(&id, &e)| (id, e)).collect();
        items.sort_unstable_by(|a, b| {
            b.1.allocated_rect
                .height
                .cmp(&a.1.allocated_rect.height)
                .then_with(|| b.1.allocated_rect.width.cmp(&a.1.allocated_rect.width))
                .then_with(|| a.0.cmp(&b.0))
        });

        let mut new_allocator = PageAllocator::new(self.width, self.height, self.policy);
        let mut new_pixels = vec![0u8; self.pixels.len()];
        let mut new_entries = HashMap::with_capacity(items.len());
        let mut relocations = Vec::with_capacity(items.len());

        let bpp = self.format.bytes_per_pixel();
        let stride = (self.width as usize) * bpp;
        let next_gen = self.generation.wrapping_add(1).max(1);

        for (id, old_entry) in items {
            let Some(new_alloc_rect) = new_allocator.allocate(
                old_entry.allocated_rect.width,
                old_entry.allocated_rect.height,
            ) else {
                // If repacking fails to fit (rare edge case with heuristic variance),
                // abort compaction cleanly without corrupting existing page state.
                return Ok(Vec::new());
            };

            // Copy full allocated rect (including extruded border) from old shadow buffer.
            let copy_row_bytes = (old_entry.allocated_rect.width as usize) * bpp;
            for r in 0..(old_entry.allocated_rect.height as usize) {
                let src_y = (old_entry.allocated_rect.y as usize) + r;
                let dst_y = (new_alloc_rect.y as usize) + r;
                let src_off = src_y * stride + (old_entry.allocated_rect.x as usize) * bpp;
                let dst_off = dst_y * stride + (new_alloc_rect.x as usize) * bpp;
                new_pixels[dst_off..dst_off + copy_row_bytes]
                    .copy_from_slice(&self.pixels[src_off..src_off + copy_row_bytes]);
            }

            let new_inner_rect = AtlasRect::new(
                new_alloc_rect.x + old_entry.padding,
                new_alloc_rect.y + old_entry.padding,
                old_entry.inner_rect.width,
                old_entry.inner_rect.height,
            );
            let new_uv = new_inner_rect.to_uv(self.width, self.height);

            new_entries.insert(
                id,
                PageAllocationEntry {
                    allocated_rect: new_alloc_rect,
                    inner_rect: new_inner_rect,
                    padding: old_entry.padding,
                    extrude_border: old_entry.extrude_border,
                },
            );
            relocations.push(AllocationRelocation {
                allocation_id: id,
                page_id: self.id,
                old_allocated_rect: old_entry.allocated_rect,
                new_allocated_rect: new_alloc_rect,
                new_inner_rect,
                new_uv,
                new_generation: next_gen,
            });
        }

        self.allocator = new_allocator;
        self.pixels = new_pixels;
        self.entries = new_entries;
        self.generation = next_gen;
        self.dirty.mark_full_page();
        Ok(relocations)
    }

    /// Generates a utilization report for this page.
    pub fn utilization_report(&self, pinned_count: usize) -> PageUtilizationReport {
        PageUtilizationReport {
            page_id: self.id,
            size: AtlasSize::new(self.width, self.height),
            vram_bytes: self.vram_bytes(),
            live_allocations: self.entries.len(),
            pinned_allocations: pinned_count,
            allocated_texels: self.allocator.allocated_area(),
            total_texels: (self.width as u64) * (self.height as u64),
            occupancy: self.occupancy(),
            fragmentation_ratio: self.fragmentation_ratio(),
            waste_map_texels: self.allocator.waste_map_texels(),
            generation: self.generation,
        }
    }

    /// Verifies that no two live allocations on this page overlap and that the
    /// underlying bin packer's invariants hold.
    pub fn verify_invariants(&self) -> Result<(), String> {
        self.allocator.verify_invariants()?;
        let bounds = AtlasRect::new(0, 0, self.width, self.height);
        let rects: Vec<(AllocationId, AtlasRect)> = self
            .entries
            .iter()
            .map(|(&id, e)| (id, e.allocated_rect))
            .collect();
        for (i, (id_a, ra)) in rects.iter().enumerate() {
            if !bounds.contains_rect(*ra) {
                return Err(format!(
                    "page {} alloc {id_a} ({ra:?}) out of bounds {}x{}",
                    self.id, self.width, self.height
                ));
            }
            for (id_b, rb) in rects.iter().skip(i + 1) {
                if ra.intersects(*rb) {
                    return Err(format!(
                        "page {} overlap between {id_a} ({ra:?}) and {id_b} ({rb:?})",
                        self.id
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Eviction and VRAM budget policy for [`MultiPageAtlasManager`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasEvictionPolicy {
    /// Hard upper bound on total VRAM bytes across all pages in this manager.
    pub vram_budget_bytes: usize,
    /// Minimum age in frames before an unpinned entry is preferred for eviction.
    pub min_eviction_age_frames: u64,
    /// When `true`, any allocation created or touched in `current_frame` is
    /// strictly protected from eviction during that frame.
    pub protect_current_frame: bool,
    /// When `true`, completely empty pages beyond the first page are freed to
    /// reclaim VRAM immediately during eviction pressure.
    pub evict_empty_pages: bool,
    /// Fragmentation ratio threshold above which auto-compaction may run.
    pub compaction_fragmentation_threshold: f32,
}

impl Default for AtlasEvictionPolicy {
    fn default() -> Self {
        Self {
            // Default 64 MiB VRAM budget per manager.
            vram_budget_bytes: 64 * 1024 * 1024,
            min_eviction_age_frames: 2,
            protect_current_frame: true,
            evict_empty_pages: true,
            compaction_fragmentation_threshold: 0.45,
        }
    }
}

/// Configuration for [`MultiPageAtlasManager`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasManagerConfig {
    /// Pixel format for all pages in this manager.
    pub format: AtlasPixelFormat,
    /// Default width of newly created atlas pages (e.g. 2048 or 4096).
    pub page_width: u32,
    /// Default height of newly created atlas pages (e.g. 2048 or 4096).
    pub page_height: u32,
    /// Hard limit on number of pages.
    pub max_pages: usize,
    /// Default border padding in texels around each inner allocation.
    pub default_padding: u32,
    /// Whether to replicate 1px border texels on upload.
    pub extrude_borders: bool,
    /// Packing policy per page.
    pub policy: AtlasPagePolicy,
    /// VRAM budget and LRU eviction policy.
    pub eviction: AtlasEvictionPolicy,
    /// Texel area slack allowed when coalescing nearby dirty rectangles.
    pub dirty_merge_slack_texels: u32,
}

impl AtlasManagerConfig {
    /// Creates a standard 2048×2048 configuration for a given pixel format.
    pub fn standard_2048(format: AtlasPixelFormat, vram_budget_bytes: usize) -> Self {
        Self {
            format,
            page_width: 2048,
            page_height: 2048,
            max_pages: 16,
            default_padding: 1,
            extrude_borders: true,
            policy: AtlasPagePolicy::Skyline(SkylineConfig::default()),
            eviction: AtlasEvictionPolicy {
                vram_budget_bytes,
                ..AtlasEvictionPolicy::default()
            },
            dirty_merge_slack_texels: 256,
        }
    }

    /// Creates a standard 4096×4096 configuration for a given pixel format.
    pub fn standard_4096(format: AtlasPixelFormat, vram_budget_bytes: usize) -> Self {
        Self {
            format,
            page_width: 4096,
            page_height: 4096,
            max_pages: 8,
            default_padding: 1,
            extrude_borders: true,
            policy: AtlasPagePolicy::Skyline(SkylineConfig::default()),
            eviction: AtlasEvictionPolicy {
                vram_budget_bytes,
                ..AtlasEvictionPolicy::default()
            },
            dirty_merge_slack_texels: 512,
        }
    }
}

/// Global tracking record for each live allocation in [`MultiPageAtlasManager`].
#[derive(Debug, Clone, Copy)]
struct AllocationMeta {
    region: AtlasRegion,
    last_used_frame: FrameIndex,
    last_touch_seq: u64,
    pin_count: u32,
}

/// Multi-page GPU texture atlas manager with strict VRAM budget enforcement,
/// frame-pinned LRU eviction, dirty-rect coalescing, and page compaction.
#[derive(Debug, Clone)]
pub struct MultiPageAtlasManager {
    config: AtlasManagerConfig,
    pages: Vec<AtlasPage>,
    allocations: HashMap<AllocationId, AllocationMeta>,
    next_page_id: u32,
    next_alloc_id: u64,
    touch_seq: u64,
    current_frame: FrameIndex,
    peak_vram_bytes: usize,
    total_allocations: u64,
    total_evictions: u64,
    total_compactions: u64,
    total_uploaded_bytes: u64,
    recently_evicted: Vec<AllocationId>,
}

impl MultiPageAtlasManager {
    /// Creates a new multi-page atlas manager.
    pub fn new(config: AtlasManagerConfig) -> Result<Self, AtlasError> {
        if config.page_width == 0 || config.page_height == 0 {
            return Err(AtlasError::InvalidDimensions {
                width: config.page_width,
                height: config.page_height,
            });
        }
        Ok(Self {
            config,
            pages: Vec::new(),
            allocations: HashMap::new(),
            next_page_id: 0,
            next_alloc_id: 1,
            touch_seq: 1,
            current_frame: FrameIndex(0),
            peak_vram_bytes: 0,
            total_allocations: 0,
            total_evictions: 0,
            total_compactions: 0,
            total_uploaded_bytes: 0,
            recently_evicted: Vec::new(),
        })
    }

    /// Returns the active configuration.
    #[inline]
    pub const fn config(&self) -> AtlasManagerConfig {
        self.config
    }

    /// Advances the current frame counter (used for frame-pinning and LRU aging).
    pub fn begin_frame(&mut self, frame: FrameIndex) {
        self.current_frame = frame;
    }

    /// Current frame index.
    #[inline]
    pub const fn current_frame(&self) -> FrameIndex {
        self.current_frame
    }

    /// Current VRAM bytes occupied by all active pages.
    pub fn current_vram_bytes(&self) -> usize {
        self.pages.iter().map(|p| p.vram_bytes()).sum()
    }

    /// Number of active pages.
    #[inline]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Number of live allocations across all pages.
    #[inline]
    pub fn live_allocation_count(&self) -> usize {
        self.allocations.len()
    }

    /// Read-only access to active pages.
    #[inline]
    pub fn pages(&self) -> &[AtlasPage] {
        &self.pages
    }

    /// Looks up a page by identifier.
    pub fn page(&self, page_id: AtlasPageId) -> Option<&AtlasPage> {
        self.pages.iter().find(|p| p.id() == page_id)
    }

    /// Drains the list of allocation IDs evicted since the last call.
    pub fn take_evicted_ids(&mut self) -> Vec<AllocationId> {
        std::mem::take(&mut self.recently_evicted)
    }

    /// Looks up an allocation region and updates its LRU timestamp & frame pin.
    pub fn touch(&mut self, id: AllocationId) -> Option<AtlasRegion> {
        let seq = self.next_touch_seq();
        let frame = self.current_frame;
        let meta = self.allocations.get_mut(&id)?;
        meta.last_used_frame = frame;
        meta.last_touch_seq = seq;
        let page_id = meta.region.page_id;
        let region = meta.region;
        if let Some(page) = self.pages.iter_mut().find(|p| p.id() == page_id) {
            page.touch(frame);
        }
        Some(region)
    }

    /// Looks up an allocation region without modifying LRU state.
    pub fn get(&self, id: AllocationId) -> Option<AtlasRegion> {
        self.allocations.get(&id).map(|m| m.region)
    }

    /// Increments the explicit pin reference count on `id`, preventing LRU
    /// eviction until balanced by [`Self::unpin`].
    pub fn pin(&mut self, id: AllocationId) -> Result<(), AtlasError> {
        let meta = self
            .allocations
            .get_mut(&id)
            .ok_or(AtlasError::InvalidAllocationId(id))?;
        meta.pin_count = meta.pin_count.saturating_add(1);
        Ok(())
    }

    /// Decrements the explicit pin reference count on `id`.
    pub fn unpin(&mut self, id: AllocationId) -> Result<(), AtlasError> {
        let meta = self
            .allocations
            .get_mut(&id)
            .ok_or(AtlasError::InvalidAllocationId(id))?;
        meta.pin_count = meta.pin_count.saturating_sub(1);
        Ok(())
    }

    /// Returns `true` if `id` is currently protected from eviction (either
    /// explicitly pinned or touched during `current_frame` when frame-pinning
    /// is enabled).
    pub fn is_protected(&self, id: AllocationId) -> bool {
        self.allocations.get(&id).is_some_and(|m| {
            m.pin_count > 0
                || (self.config.eviction.protect_current_frame
                    && m.last_used_frame == self.current_frame)
        })
    }

    /// Allocates space for `width × height` content (plus configured padding)
    /// without uploading pixels yet.
    pub fn allocate(&mut self, width: u32, height: u32) -> Result<AtlasRegion, AtlasError> {
        if width == 0 || height == 0 {
            return Err(AtlasError::InvalidDimensions { width, height });
        }
        let pad = self.config.default_padding;
        let total_w = width.saturating_add(pad.saturating_mul(2));
        let total_h = height.saturating_add(pad.saturating_mul(2));
        if total_w > self.config.page_width || total_h > self.config.page_height {
            return Err(AtlasError::AllocationTooLarge {
                req_width: total_w,
                req_height: total_h,
                page_width: self.config.page_width,
                page_height: self.config.page_height,
            });
        }

        let alloc_id = AllocationId(self.next_alloc_id);
        self.next_alloc_id = self.next_alloc_id.saturating_add(1);

        // 1. Try existing pages.
        if let Some(region) = self.try_allocate_on_existing_pages(alloc_id, width, height, pad) {
            self.record_new_allocation(region);
            return Ok(region);
        }

        // 2. Try creating a new page if within VRAM budget and page limit.
        let new_page_bytes = self
            .config
            .format
            .tight_byte_size(self.config.page_width, self.config.page_height);
        if self.pages.len() < self.config.max_pages
            && self.current_vram_bytes().saturating_add(new_page_bytes)
                <= self.config.eviction.vram_budget_bytes
        {
            let page_idx = self.spawn_new_page()?;
            if let Some(region) = self.pages[page_idx].allocate(
                alloc_id,
                width,
                height,
                pad,
                self.config.extrude_borders,
                self.current_frame,
            ) {
                self.record_new_allocation(region);
                return Ok(region);
            }
        }

        // 3. Evict LRU unpinned entries until space becomes available, compacting
        //    fragmented pages if needed to reclaim contiguous rectangles.
        let target_area = (total_w as u64) * (total_h as u64) * 2;
        let evicted = self.evict_lru_for_space(target_area);
        if evicted > 0 {
            if let Some(region) =
                self.try_allocate_on_existing_pages(alloc_id, width, height, pad)
            {
                self.record_new_allocation(region);
                return Ok(region);
            }
            // Compact pages that had evictions so freed holes coalesce.
            let _ = self.compact_all_fragmented(0.05);
            if let Some(region) =
                self.try_allocate_on_existing_pages(alloc_id, width, height, pad)
            {
                self.record_new_allocation(region);
                return Ok(region);
            }
        }

        // 4. Aggressive fallback: evict all unpinned entries across the coldest page
        //    and retry allocation.
        if self.evict_coldest_unpinned_entries(usize::MAX) > 0 {
            let _ = self.compact_all_fragmented(0.01);
            if let Some(region) =
                self.try_allocate_on_existing_pages(alloc_id, width, height, pad)
            {
                self.record_new_allocation(region);
                return Ok(region);
            }
        }

        // 5. If VRAM budget was the bottleneck, report OutOfVramBudget; otherwise PageLimitExceeded.
        if self.current_vram_bytes().saturating_add(new_page_bytes)
            > self.config.eviction.vram_budget_bytes
        {
            Err(AtlasError::OutOfVramBudget {
                current_bytes: self.current_vram_bytes(),
                needed_bytes: new_page_bytes,
                budget_bytes: self.config.eviction.vram_budget_bytes,
            })
        } else {
            Err(AtlasError::PageLimitExceeded {
                max_pages: self.config.max_pages,
            })
        }
    }

    /// Allocates space and uploads tightly-packed pixel data in a single step.
    pub fn allocate_and_upload(
        &mut self,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<AtlasRegion, AtlasError> {
        let expected = self.config.format.tight_byte_size(width, height);
        if pixels.len() != expected {
            return Err(AtlasError::PixelBufferSizeMismatch {
                expected,
                actual: pixels.len(),
            });
        }
        let region = self.allocate(width, height)?;
        let page = self
            .pages
            .iter_mut()
            .find(|p| p.id() == region.page_id)
            .ok_or(AtlasError::PageNotFound(region.page_id))?;
        page.write_pixels(region.allocation_id, pixels)?;
        Ok(region)
    }

    /// Reads back the inner pixel data of a live allocation.
    pub fn read_pixels(&self, id: AllocationId) -> Result<Vec<u8>, AtlasError> {
        let meta = self
            .allocations
            .get(&id)
            .ok_or(AtlasError::InvalidAllocationId(id))?;
        let page = self
            .page(meta.region.page_id)
            .ok_or(AtlasError::PageNotFound(meta.region.page_id))?;
        page.read_pixels(id)
    }

    /// Deallocates a live allocation and reclaims its atlas rectangle.
    pub fn deallocate(&mut self, id: AllocationId) -> Result<(), AtlasError> {
        let meta = self
            .allocations
            .remove(&id)
            .ok_or(AtlasError::InvalidAllocationId(id))?;
        if let Some(page) = self
            .pages
            .iter_mut()
            .find(|p| p.id() == meta.region.page_id)
        {
            let _ = page.deallocate(id);
        }
        self.prune_empty_pages();
        Ok(())
    }

    /// Compacts a single page and updates all cached region metadata.
    pub fn compact_page(&mut self, page_id: AtlasPageId) -> Result<CompactionReport, AtlasError> {
        let Some(page) = self.pages.iter_mut().find(|p| p.id() == page_id) else {
            return Err(AtlasError::PageNotFound(page_id));
        };
        let frag_before = page.fragmentation_ratio();
        let relocations = page.compact()?;
        let frag_after = page.fragmentation_ratio();
        if !relocations.is_empty() {
            self.total_compactions = self.total_compactions.saturating_add(1);
            self.apply_relocations(&relocations);
        }
        Ok(CompactionReport {
            compacted_pages: vec![page_id],
            relocations,
            fragmentation_before: frag_before,
            fragmentation_after: frag_after,
        })
    }

    /// Compacts every page whose fragmentation ratio meets or exceeds `min_frag`.
    pub fn compact_all_fragmented(
        &mut self,
        min_frag: f32,
    ) -> Result<CompactionReport, AtlasError> {
        let mut compacted_pages = Vec::new();
        let mut all_relocations = Vec::new();
        let mut before_sum = 0.0f32;
        let mut after_sum = 0.0f32;

        for page in &mut self.pages {
            let frag = page.fragmentation_ratio();
            if frag >= min_frag && !page.is_empty() {
                before_sum += frag;
                let relocs = page.compact()?;
                after_sum += page.fragmentation_ratio();
                if !relocs.is_empty() {
                    compacted_pages.push(page.id());
                    all_relocations.extend(relocs);
                }
            }
        }

        if !compacted_pages.is_empty() {
            self.total_compactions = self
                .total_compactions
                .saturating_add(compacted_pages.len() as u64);
            self.apply_relocations(&all_relocations);
        }
        let n = compacted_pages.len().max(1) as f32;
        Ok(CompactionReport {
            compacted_pages,
            relocations: all_relocations,
            fragmentation_before: before_sum / n,
            fragmentation_after: after_sum / n,
        })
    }

    /// Flushes and coalesces dirty upload rects across all pages into a single
    /// GPU staging [`DirtyUploadBatch`].
    pub fn flush_dirty_uploads(&mut self) -> DirtyUploadBatch {
        let mut batch = DirtyUploadBatch::new();
        for page in &mut self.pages {
            page.flush_dirty_into(&mut batch);
        }
        self.total_uploaded_bytes = self
            .total_uploaded_bytes
            .saturating_add(batch.total_bytes() as u64);
        batch
    }

    /// Collects utilization reports for every active page.
    pub fn page_reports(&self) -> Vec<PageUtilizationReport> {
        let mut pinned_per_page: HashMap<AtlasPageId, usize> = HashMap::new();
        for (&id, meta) in &self.allocations {
            if self.is_protected(id) {
                *pinned_per_page.entry(meta.region.page_id).or_insert(0) += 1;
            }
        }
        self.pages
            .iter()
            .map(|p| p.utilization_report(*pinned_per_page.get(&p.id()).unwrap_or(&0)))
            .collect()
    }

    /// Returns aggregate memory and operational statistics.
    pub fn stats(&self) -> AtlasMemoryStats {
        let current_vram = self.current_vram_bytes();
        let avg_occ = if self.pages.is_empty() {
            0.0
        } else {
            let sum: f32 = self.pages.iter().map(|p| p.occupancy()).sum();
            sum / (self.pages.len() as f32)
        };
        let pinned_allocations = self
            .allocations
            .keys()
            .filter(|&&id| self.is_protected(id))
            .count();
        AtlasMemoryStats {
            page_count: self.pages.len(),
            live_allocations: self.allocations.len(),
            pinned_allocations,
            current_vram_bytes: current_vram,
            peak_vram_bytes: self.peak_vram_bytes,
            vram_budget_bytes: self.config.eviction.vram_budget_bytes,
            average_occupancy: avg_occ,
            total_allocations: self.total_allocations,
            total_evictions: self.total_evictions,
            total_compactions: self.total_compactions,
            total_uploaded_bytes: self.total_uploaded_bytes,
        }
    }

    /// Verifies all invariants across all pages, metadata maps, and VRAM budget.
    pub fn verify_all_invariants(&self) -> Result<(), String> {
        let vram = self.current_vram_bytes();
        if vram > self.config.eviction.vram_budget_bytes {
            return Err(format!(
                "VRAM budget violated: {vram} > {}",
                self.config.eviction.vram_budget_bytes
            ));
        }
        let mut total_page_entries = 0usize;
        for page in &self.pages {
            page.verify_invariants()?;
            total_page_entries += page.live_count();
        }
        if total_page_entries != self.allocations.len() {
            return Err(format!(
                "page entry count {total_page_entries} != manager allocation count {}",
                self.allocations.len()
            ));
        }
        Ok(())
    }

    // --- Internal helpers ---

    fn next_touch_seq(&mut self) -> u64 {
        let s = self.touch_seq;
        self.touch_seq = self.touch_seq.saturating_add(1);
        s
    }

    fn try_allocate_on_existing_pages(
        &mut self,
        alloc_id: AllocationId,
        width: u32,
        height: u32,
        pad: u32,
    ) -> Option<AtlasRegion> {
        for page in &mut self.pages {
            if let Some(region) = page.allocate(
                alloc_id,
                width,
                height,
                pad,
                self.config.extrude_borders,
                self.current_frame,
            ) {
                return Some(region);
            }
        }
        None
    }

    fn spawn_new_page(&mut self) -> Result<usize, AtlasError> {
        let page_id = AtlasPageId(self.next_page_id);
        self.next_page_id = self.next_page_id.saturating_add(1);
        let page = AtlasPage::new(
            page_id,
            self.config.page_width,
            self.config.page_height,
            self.config.format,
            self.config.policy,
            self.config.dirty_merge_slack_texels,
            self.current_frame,
        )?;
        self.pages.push(page);
        let vram = self.current_vram_bytes();
        if vram > self.peak_vram_bytes {
            self.peak_vram_bytes = vram;
        }
        Ok(self.pages.len() - 1)
    }

    fn record_new_allocation(&mut self, region: AtlasRegion) {
        let seq = self.next_touch_seq();
        self.allocations.insert(
            region.allocation_id,
            AllocationMeta {
                region,
                last_used_frame: self.current_frame,
                last_touch_seq: seq,
                pin_count: 0,
            },
        );
        self.total_allocations = self.total_allocations.saturating_add(1);
    }

    fn apply_relocations(&mut self, relocations: &[AllocationRelocation]) {
        for reloc in relocations {
            if let Some(meta) = self.allocations.get_mut(&reloc.allocation_id) {
                meta.region.allocated_rect = reloc.new_allocated_rect;
                meta.region.inner_rect = reloc.new_inner_rect;
                meta.region.uv = reloc.new_uv;
                meta.region.generation = reloc.new_generation;
            }
        }
    }

    /// Evicts least-recently-used unpinned allocations until at least
    /// `target_texel_area` has been freed.
    fn evict_lru_for_space(&mut self, target_texel_area: u64) -> usize {
        let mut candidates: Vec<(AllocationId, FrameIndex, u64, u64)> = self
            .allocations
            .iter()
            .filter_map(|(&id, meta)| {
                if self.is_protected(id) {
                    return None;
                }
                Some((
                    id,
                    meta.last_used_frame,
                    meta.last_touch_seq,
                    meta.region.allocated_rect.area(),
                ))
            })
            .collect();

        // Sort oldest frame first, then oldest touch sequence.
        candidates.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));

        let mut freed_area = 0u64;
        let mut evicted_count = 0usize;
        for (id, _, _, area) in candidates {
            if freed_area >= target_texel_area && evicted_count > 0 {
                break;
            }
            if self.evict_single(id) {
                freed_area = freed_area.saturating_add(area);
                evicted_count += 1;
            }
        }
        self.prune_empty_pages();
        evicted_count
    }

    /// Evicts up to `max_evictions` oldest unpinned entries across all pages.
    fn evict_coldest_unpinned_entries(&mut self, max_evictions: usize) -> usize {
        let mut candidates: Vec<(AllocationId, FrameIndex, u64)> = self
            .allocations
            .iter()
            .filter_map(|(&id, meta)| {
                if self.is_protected(id) {
                    return None;
                }
                Some((id, meta.last_used_frame, meta.last_touch_seq))
            })
            .collect();
        candidates.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));

        let mut evicted = 0usize;
        for (id, _, _) in candidates.into_iter().take(max_evictions) {
            if self.evict_single(id) {
                evicted += 1;
            }
        }
        self.prune_empty_pages();
        evicted
    }

    fn evict_single(&mut self, id: AllocationId) -> bool {
        let Some(meta) = self.allocations.remove(&id) else {
            return false;
        };
        if let Some(page) = self
            .pages
            .iter_mut()
            .find(|p| p.id() == meta.region.page_id)
        {
            let _ = page.deallocate(id);
        }
        self.total_evictions = self.total_evictions.saturating_add(1);
        self.recently_evicted.push(id);
        true
    }

    fn prune_empty_pages(&mut self) {
        if !self.config.eviction.evict_empty_pages || self.pages.len() <= 1 {
            return;
        }
        let mut kept_first_empty = false;
        self.pages.retain(|p| {
            if !p.is_empty() {
                true
            } else if !kept_first_empty {
                kept_first_empty = true;
                true
            } else {
                false
            }
        });
    }
}

// ============================================================================
// Section 4: Exact 2D Felzenszwalb-Huttenlocher EDT Signed Distance Field
// ============================================================================

/// Finite infinity sentinel for squared distance fields (avoids `inf - inf` NaN).
const EDT_INF: f32 = 1.0e20;

/// Configuration for [`SdfGenerator`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SdfConfig {
    /// Distance field spread radius in texels (maps `[-spread_px, +spread_px]`
    /// into `[0, 255]`).
    pub spread_px: f32,
    /// Border padding in texels added on all 4 sides of the input bitmap.
    pub padding_px: u32,
    /// Quantized byte value representing the exact zero-distance edge (default 128).
    pub edge_value: u8,
    /// Alpha threshold `[0, 255]` used for binary inside/outside classification
    /// when `use_subpixel_aa` is disabled.
    pub alpha_threshold: u8,
    /// Whether to use subpixel anti-aliased boundary offsets for grayscale inputs.
    pub use_subpixel_aa: bool,
    /// When `true`, inverts the sign of the distance field.
    pub invert: bool,
}

impl Default for SdfConfig {
    fn default() -> Self {
        Self {
            spread_px: 8.0,
            padding_px: 6,
            edge_value: 128,
            alpha_threshold: 128,
            use_subpixel_aa: true,
            invert: false,
        }
    }
}

/// Generated 8-bit Signed Distance Field bitmap with analytical sampling helpers.
#[derive(Debug, Clone, PartialEq)]
pub struct SdfBitmap {
    /// Total width including SDF padding.
    pub width: u32,
    /// Total height including SDF padding.
    pub height: u32,
    /// Distance spread radius in texels.
    pub spread_px: f32,
    /// Quantized zero-crossing value (typically 128).
    pub edge_value: u8,
    /// Padding added around the source bitmap.
    pub padding_px: u32,
    /// Row-major `R8_UNORM` signed distance texels (`width * height` bytes).
    pub data: Vec<u8>,
}

impl SdfBitmap {
    /// Decodes the signed distance in texels at integer coordinate `(x, y)`.
    /// Positive values lie inside the glyph, negative values lie outside.
    pub fn sample_distance_px(&self, x: u32, y: u32) -> f32 {
        if x >= self.width || y >= self.height {
            return -self.spread_px;
        }
        let raw = self.data[(y as usize) * (self.width as usize) + (x as usize)];
        self.decode_u8(raw)
    }

    /// Decodes a quantized SDF byte into signed texel distance.
    #[inline]
    pub fn decode_u8(&self, v: u8) -> f32 {
        let centered = (v as f32) - (self.edge_value as f32);
        let scale = if centered >= 0.0 {
            (255.0 - self.edge_value as f32).max(1.0)
        } else {
            (self.edge_value as f32).max(1.0)
        };
        (centered / scale) * self.spread_px
    }

    /// Bilinearly interpolates the signed distance at continuous texel
    /// coordinates `(fx, fy)`.
    pub fn sample_bilinear_distance_px(&self, fx: f32, fy: f32) -> f32 {
        if self.width == 0 || self.height == 0 {
            return -self.spread_px;
        }
        let max_x = (self.width - 1) as f32;
        let max_y = (self.height - 1) as f32;
        let cx = fx.clamp(0.0, max_x);
        let cy = fy.clamp(0.0, max_y);

        let x0 = cx.floor() as u32;
        let y0 = cy.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);

        let tx = cx - (x0 as f32);
        let ty = cy - (y0 as f32);

        let d00 = self.sample_distance_px(x0, y0);
        let d10 = self.sample_distance_px(x1, y0);
        let d01 = self.sample_distance_px(x0, y1);
        let d11 = self.sample_distance_px(x1, y1);

        let top = d00 + (d10 - d00) * tx;
        let bot = d01 + (d11 - d01) * tx;
        top + (bot - top) * ty
    }

    /// Reconstructs smooth anti-aliased alpha coverage `[0.0, 1.0]` at continuous
    /// coordinates `(fx, fy)` for a given screen-space zoom `scale` and
    /// `smoothing_px` (typically `0.5` for crisp 1px AA).
    pub fn reconstruct_alpha(&self, fx: f32, fy: f32, scale: f32, smoothing_px: f32) -> f32 {
        let dist_px = self.sample_bilinear_distance_px(fx, fy) * scale.max(0.01);
        let half_w = smoothing_px.max(0.001);
        let t = ((dist_px + half_w) / (2.0 * half_w)).clamp(0.0, 1.0);
        // Smoothstep hermite interpolation.
        t * t * (3.0 - 2.0 * t)
    }
}

/// Accuracy error metrics when comparing a generated [`SdfBitmap`] against an
/// analytical reference signed distance function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SdfAccuracyReport {
    /// Maximum absolute error in texels within the active band `|d| < spread_px`.
    pub max_abs_error_px: f32,
    /// Root-mean-square error in texels within the active band.
    pub rmse_px: f32,
    /// Number of band texels evaluated.
    pub evaluated_texels: usize,
}

/// Reusable scratch buffers for zero-allocation repeated 1D/2D EDT passes.
#[derive(Debug, Clone, Default)]
pub struct SdfScratchBuffers {
    f: Vec<f32>,
    d: Vec<f32>,
    v: Vec<usize>,
    z: Vec<f32>,
    outer_grid: Vec<f32>,
    inner_grid: Vec<f32>,
}

impl SdfScratchBuffers {
    /// Ensures 1D scratch arrays have capacity for a scanline of length `n`.
    fn prepare_1d(&mut self, n: usize) {
        if self.f.len() < n {
            self.f.resize(n, 0.0);
            self.d.resize(n, 0.0);
            self.v.resize(n, 0);
            self.z.resize(n + 1, 0.0);
        }
    }

    /// Ensures 2D grids have length `count`.
    fn prepare_2d(&mut self, count: usize) {
        self.outer_grid.resize(count, EDT_INF);
        self.inner_grid.resize(count, EDT_INF);
    }
}

/// Exact 2D Euclidean Distance Transform (EDT) SDF generator implementing
/// Felzenszwalb & Huttenlocher's $O(W \cdot H)$ lower-envelope-of-parabolas
/// algorithm.
#[derive(Debug, Clone, Default)]
pub struct SdfGenerator {
    scratch: SdfScratchBuffers,
}

impl SdfGenerator {
    /// Creates a new SDF generator with reusable internal scratch buffers.
    pub fn new() -> Self {
        Self::default()
    }

    /// Exact 1D squared Euclidean Distance Transform in $O(n)$ time:
    /// `d[p] = min_{0 <= q < n} ((p - q)^2 + f[q])`.
    pub fn edt_1d(f: &[f32], d: &mut [f32], v: &mut [usize], z: &mut [f32]) {
        let n = f.len();
        if n == 0 {
            return;
        }
        // Locate first finite seed parabola.
        let Some(first_seed) = f.iter().position(|&val| val < EDT_INF * 0.5) else {
            for out in &mut d[..n] {
                *out = EDT_INF;
            }
            return;
        };

        let mut k: usize = 0;
        v[0] = first_seed;
        z[0] = f32::NEG_INFINITY;
        z[1] = f32::INFINITY;

        for q in (first_seed + 1)..n {
            let fq = f[q];
            if fq >= EDT_INF * 0.5 {
                continue;
            }
            let qf = q as f32;
            let q_term = fq + qf * qf;
            loop {
                let vk = v[k];
                let vkf = vk as f32;
                let s = (q_term - (f[vk] + vkf * vkf)) / (2.0 * (qf - vkf));
                if s <= z[k] {
                    k -= 1;
                } else {
                    k += 1;
                    v[k] = q;
                    z[k] = s;
                    z[k + 1] = f32::INFINITY;
                    break;
                }
            }
        }

        let mut env_idx: usize = 0;
        for (p, out) in d[..n].iter_mut().enumerate() {
            let pf = p as f32;
            while z[env_idx + 1] < pf {
                env_idx += 1;
            }
            let vk = v[env_idx];
            let diff = pf - (vk as f32);
            *out = diff * diff + f[vk];
        }
    }

    /// Runs an in-place separable 2D squared EDT on `grid` (`width × height`)
    /// in strict $O(W \cdot H)$ time (column pass followed by row pass).
    pub fn edt_2d_in_place(&mut self, grid: &mut [f32], width: usize, height: usize) {
        if width == 0 || height == 0 {
            return;
        }
        let max_dim = width.max(height);
        self.scratch.prepare_1d(max_dim);

        // Pass 1: transform each column.
        for x in 0..width {
            for y in 0..height {
                self.scratch.f[y] = grid[y * width + x];
            }
            Self::edt_1d(
                &self.scratch.f[..height],
                &mut self.scratch.d[..height],
                &mut self.scratch.v[..height],
                &mut self.scratch.z[..=height],
            );
            for y in 0..height {
                grid[y * width + x] = self.scratch.d[y];
            }
        }

        // Pass 2: transform each row.
        for y in 0..height {
            let row_start = y * width;
            self.scratch.f[..width].copy_from_slice(&grid[row_start..row_start + width]);
            Self::edt_1d(
                &self.scratch.f[..width],
                &mut self.scratch.d[..width],
                &mut self.scratch.v[..width],
                &mut self.scratch.z[..=width],
            );
            grid[row_start..row_start + width].copy_from_slice(&self.scratch.d[..width]);
        }
    }

    /// Generates an 8-bit [`SdfBitmap`] from an 8-bit alpha coverage bitmap.
    pub fn generate_from_alpha(
        &mut self,
        alpha: &[u8],
        width: u32,
        height: u32,
        config: &SdfConfig,
    ) -> Result<SdfBitmap, AtlasError> {
        if width == 0 || height == 0 {
            return Err(AtlasError::InvalidDimensions { width, height });
        }
        let expected = (width as usize).saturating_mul(height as usize);
        if alpha.len() != expected {
            return Err(AtlasError::PixelBufferSizeMismatch {
                expected,
                actual: alpha.len(),
            });
        }

        let pad = config.padding_px as usize;
        let out_w = (width as usize) + pad * 2;
        let out_h = (height as usize) + pad * 2;
        let total = out_w * out_h;
        self.scratch.prepare_2d(total);

        // Detect whether the input contains anti-aliased gray values.
        let has_aa = config.use_subpixel_aa && alpha.iter().any(|&a| a > 0 && a < 255);

        self.scratch.outer_grid[..total].fill(EDT_INF);
        self.scratch.inner_grid[..total].fill(0.0);

        for y in 0..(height as usize) {
            for x in 0..(width as usize) {
                let a = alpha[y * (width as usize) + x];
                let dst = (y + pad) * out_w + (x + pad);
                if has_aa {
                    if a == 255 {
                        self.scratch.outer_grid[dst] = 0.0;
                        self.scratch.inner_grid[dst] = EDT_INF;
                    } else if a == 0 {
                        self.scratch.outer_grid[dst] = EDT_INF;
                        self.scratch.inner_grid[dst] = 0.0;
                    } else {
                        let af = (a as f32) / 255.0;
                        let d_out = (0.5 - af).max(0.0);
                        let d_in = (af - 0.5).max(0.0);
                        self.scratch.outer_grid[dst] = d_out * d_out;
                        self.scratch.inner_grid[dst] = d_in * d_in;
                    }
                } else if a >= config.alpha_threshold {
                    self.scratch.outer_grid[dst] = 0.0;
                    self.scratch.inner_grid[dst] = EDT_INF;
                } else {
                    self.scratch.outer_grid[dst] = EDT_INF;
                    self.scratch.inner_grid[dst] = 0.0;
                }
            }
        }

        // Swap grids out temporarily to satisfy borrow checker during in-place 2D EDT.
        let mut outer = std::mem::take(&mut self.scratch.outer_grid);
        let mut inner = std::mem::take(&mut self.scratch.inner_grid);
        self.edt_2d_in_place(&mut outer[..total], out_w, out_h);
        self.edt_2d_in_place(&mut inner[..total], out_w, out_h);

        let spread = config.spread_px.max(0.5);
        let edge = config.edge_value as f32;
        let pos_scale = (255.0 - edge).max(1.0);
        let neg_scale = edge.max(1.0);
        let sign = if config.invert { -1.0 } else { 1.0 };

        let mut data = vec![0u8; total];
        for i in 0..total {
            let d_in = if inner[i] >= EDT_INF * 0.5 {
                spread * 2.0
            } else {
                inner[i].sqrt()
            };
            let d_out = if outer[i] >= EDT_INF * 0.5 {
                spread * 2.0
            } else {
                outer[i].sqrt()
            };

            let raw_sd = if has_aa {
                d_in - d_out
            } else if d_in > 0.0 {
                (d_in - 0.5).max(0.0)
            } else if d_out > 0.0 {
                -(d_out - 0.5).max(0.0)
            } else {
                0.0
            };

            let sd = raw_sd * sign;
            let norm = (sd / spread).clamp(-1.0, 1.0);
            let encoded = if norm >= 0.0 {
                edge + norm * pos_scale
            } else {
                edge + norm * neg_scale
            };
            data[i] = encoded.round().clamp(0.0, 255.0) as u8;
        }

        // Restore scratch buffers for reuse.
        self.scratch.outer_grid = outer;
        self.scratch.inner_grid = inner;

        Ok(SdfBitmap {
            width: out_w as u32,
            height: out_h as u32,
            spread_px: spread,
            edge_value: config.edge_value,
            padding_px: config.padding_px,
            data,
        })
    }

    /// Generates an 8-bit [`SdfBitmap`] from a boolean inside/outside mask.
    pub fn generate_from_binary_mask(
        &mut self,
        mask: &[bool],
        width: u32,
        height: u32,
        config: &SdfConfig,
    ) -> Result<SdfBitmap, AtlasError> {
        let alpha: Vec<u8> = mask.iter().map(|&b| if b { 255 } else { 0 }).collect();
        let mut bin_cfg = *config;
        bin_cfg.use_subpixel_aa = false;
        bin_cfg.alpha_threshold = 128;
        self.generate_from_alpha(&alpha, width, height, &bin_cfg)
    }

    /// Evaluates the accuracy of a generated [`SdfBitmap`] against an analytical
    /// reference signed distance function `ref_sdf(x, y)` (in SDF bitmap
    /// coordinates). Only texels inside the representable band
    /// `|ref_d| <= spread_px - 1.0` are included.
    pub fn evaluate_accuracy<F>(sdf: &SdfBitmap, ref_sdf: F) -> SdfAccuracyReport
    where
        F: Fn(f32, f32) -> f32,
    {
        let band = (sdf.spread_px - 1.0).max(0.5);
        let mut max_err = 0.0f32;
        let mut sum_sq = 0.0f64;
        let mut count = 0usize;

        for y in 0..sdf.height {
            for x in 0..sdf.width {
                let expected = ref_sdf(x as f32, y as f32);
                if expected.abs() <= band {
                    let actual = sdf.sample_distance_px(x, y);
                    let err = (actual - expected).abs();
                    if err > max_err {
                        max_err = err;
                    }
                    sum_sq += (err as f64) * (err as f64);
                    count += 1;
                }
            }
        }
        let rmse = if count == 0 {
            0.0
        } else {
            (sum_sq / (count as f64)).sqrt() as f32
        };
        SdfAccuracyReport {
            max_abs_error_px: max_err,
            rmse_px: rmse,
            evaluated_texels: count,
        }
    }
}

// ============================================================================
// Section 5: Subpixel, Color-Emoji & SDF GPU Glyph Cache + Instanced Batching
// ============================================================================

/// 4-phase horizontal subpixel X quantization for crisp glyph rendering without
/// excessive atlas proliferation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum SubpixelPhase {
    /// Fractional X offset `0.00` px.
    #[default]
    P0,
    /// Fractional X offset `0.25` px.
    P25,
    /// Fractional X offset `0.50` px.
    P50,
    /// Fractional X offset `0.75` px.
    P75,
}

impl SubpixelPhase {
    /// Quantizes a continuous horizontal pen position `x` into `(integer_x, phase)`
    /// by rounding to the nearest quarter-pixel (`0.00`, `0.25`, `0.50`, `0.75`).
    pub fn quantize_x(x: f32) -> (i32, Self) {
        let quarters = (x * 4.0).round() as i64;
        let int_x = quarters.div_euclid(4) as i32;
        let rem = quarters.rem_euclid(4);
        let phase = match rem {
            0 => Self::P0,
            1 => Self::P25,
            2 => Self::P50,
            _ => Self::P75,
        };
        (int_x, phase)
    }

    /// Returns the subpixel offset in texels.
    #[inline]
    pub const fn offset_px(self) -> f32 {
        match self {
            Self::P0 => 0.0,
            Self::P25 => 0.25,
            Self::P50 => 0.50,
            Self::P75 => 0.75,
        }
    }

    /// Returns the 0..3 bucket index.
    #[inline]
    pub const fn index(self) -> u8 {
        match self {
            Self::P0 => 0,
            Self::P25 => 1,
            Self::P50 => 2,
            Self::P75 => 3,
        }
    }
}

/// Glyph texture format determining which dedicated atlas pool and shader
/// pipeline handles a cached glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GlyphFormat {
    /// 8-bit grayscale alpha coverage mask.
    Alpha8,
    /// Subpixel LCD RGB coverage (stored as RGBA8 for dual-source blending).
    LcdRgb8,
    /// Full-color RGBA8 bitmap (color emoji, COLR/CPAL, CBDT/CBLC).
    ColorRgba8,
    /// 8-bit Signed Distance Field for zoom-invariant text & rotated transforms.
    Sdf8,
}

impl GlyphFormat {
    /// Maps this glyph format to its backing [`AtlasPixelFormat`].
    #[inline]
    pub const fn to_atlas_format(self) -> AtlasPixelFormat {
        match self {
            Self::Alpha8 => AtlasPixelFormat::Alpha8,
            Self::LcdRgb8 => AtlasPixelFormat::LcdRgb8,
            Self::ColorRgba8 => AtlasPixelFormat::ColorRgba8,
            Self::Sdf8 => AtlasPixelFormat::Sdf8,
        }
    }

    /// Returns `true` if this format benefits from 4-phase subpixel X caching.
    #[inline]
    pub const fn uses_subpixel_phase(self) -> bool {
        matches!(self, Self::Alpha8 | Self::LcdRgb8)
    }

    /// Shader pipeline identifier code for GPU instanced rendering.
    #[inline]
    pub const fn pipeline_code(self) -> u32 {
        match self {
            Self::Alpha8 => 0,
            Self::LcdRgb8 => 1,
            Self::ColorRgba8 => 2,
            Self::Sdf8 => 3,
        }
    }
}

/// Unique lookup key for a cached glyph in [`GpuGlyphCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphAtlasKey {
    /// Font face identifier.
    pub font_id: u32,
    /// Glyph index within the font face.
    pub glyph_id: u32,
    /// Font size quantized to tenths of a pixel (e.g. `160` = `16.0px`).
    pub size_tenths_px: u16,
    /// Horizontal subpixel phase (`P0` forced for `ColorRgba8` and `Sdf8`).
    pub subpixel_phase: SubpixelPhase,
    /// Target glyph format & atlas pool.
    pub format: GlyphFormat,
    /// Synthetic style flags (bit 0 = faux bold, bit 1 = faux italic).
    pub synthesis_flags: u8,
}

impl GlyphAtlasKey {
    /// Creates a normalized key, forcing `SubpixelPhase::P0` for formats that
    /// do not require subpixel phase buckets (`ColorRgba8`, `Sdf8`).
    pub fn new(
        font_id: u32,
        glyph_id: u32,
        size_px: f32,
        subpixel_phase: SubpixelPhase,
        format: GlyphFormat,
    ) -> Self {
        let phase = if format.uses_subpixel_phase() {
            subpixel_phase
        } else {
            SubpixelPhase::P0
        };
        let tenths = (size_px.max(0.1) * 10.0).round().clamp(1.0, u16::MAX as f32) as u16;
        Self {
            font_id,
            glyph_id,
            size_tenths_px: tenths,
            subpixel_phase: phase,
            format,
            synthesis_flags: 0,
        }
    }

    /// Sets synthesis flags (bold/italic) and returns the updated key.
    #[inline]
    pub const fn with_synthesis_flags(mut self, flags: u8) -> Self {
        self.synthesis_flags = flags;
        self
    }

    /// Returns the font size in pixels.
    #[inline]
    pub fn size_px(self) -> f32 {
        (self.size_tenths_px as f32) * 0.1
    }
}

/// Positioning and scaling metrics for a rasterized glyph.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GlyphMetrics {
    /// Horizontal bearing from pen origin to left edge of glyph bitmap.
    pub bearing_x: f32,
    /// Vertical bearing from baseline to top edge of glyph bitmap (positive up).
    pub bearing_y: f32,
    /// Horizontal pen advance.
    pub advance_x: f32,
    /// Rasterized bitmap width in texels (excluding SDF padding).
    pub bitmap_width: u32,
    /// Rasterized bitmap height in texels (excluding SDF padding).
    pub bitmap_height: u32,
    /// SDF spread radius in texels (0.0 for non-SDF glyphs).
    pub sdf_spread_px: f32,
    /// SDF padding added around the source bitmap (0 for non-SDF glyphs).
    pub sdf_padding_px: u32,
    /// Canonical font size used when rasterizing an SDF glyph.
    pub sdf_base_size_px: f32,
}

/// Input bitmap provided to [`GpuGlyphCache::insert_glyph`].
#[derive(Debug, Clone, Copy)]
pub struct GlyphRasterInput<'a> {
    /// Width of `pixels` in texels.
    pub width: u32,
    /// Height of `pixels` in texels.
    pub height: u32,
    /// Pixel format of `pixels`. Note: `GlyphFormat::Alpha8` may be passed when
    /// inserting into a `GlyphFormat::Sdf8` key to trigger automatic EDT SDF generation.
    pub input_format: GlyphFormat,
    /// Glyph positioning metrics.
    pub metrics: GlyphMetrics,
    /// Tightly-packed pixel bytes.
    pub pixels: &'a [u8],
}

/// Cached glyph record residing in one of the four GPU glyph atlas pools.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CachedGlyph {
    /// Cache key.
    pub key: GlyphAtlasKey,
    /// Backing atlas allocation handle.
    pub allocation_id: AllocationId,
    /// Backing atlas page identifier.
    pub page_id: AtlasPageId,
    /// Inner content rectangle on the atlas page.
    pub atlas_rect: AtlasRect,
    /// Normalized UV coordinates.
    pub uv: UvRect,
    /// Glyph metrics (including SDF padding/spread if applicable).
    pub metrics: GlyphMetrics,
    /// Glyph format / pool.
    pub format: GlyphFormat,
    /// Most recent frame this glyph was accessed.
    pub last_used_frame: FrameIndex,
    /// Cumulative cache hit counter.
    pub hit_count: u64,
}

/// GPU-ready instanced vertex payload for a single glyph quad (`#[repr(C)]`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphQuadVertex {
    /// Screen-space top-left X coordinate.
    pub pos_x: f32,
    /// Screen-space top-left Y coordinate.
    pub pos_y: f32,
    /// Screen-space quad width.
    pub size_x: f32,
    /// Screen-space quad height.
    pub size_y: f32,
    /// Atlas UV min X.
    pub uv_min_x: f32,
    /// Atlas UV min Y.
    pub uv_min_y: f32,
    /// Atlas UV max X.
    pub uv_max_x: f32,
    /// Atlas UV max Y.
    pub uv_max_y: f32,
    /// RGBA tint color (white `[1, 1, 1, 1]` for un-tinted color emoji).
    pub color_rgba: [f32; 4],
    /// SDF shader parameters: `[spread_px, edge_threshold, scale_factor, outline_px]`.
    pub sdf_params: [f32; 4],
    /// Atlas page index within the format's descriptor array.
    pub page_id: u32,
    /// Pipeline/format code (`GlyphFormat::pipeline_code`).
    pub format_code: u32,
    /// Scissor/clip rectangle index.
    pub clip_id: u32,
    /// Auxiliary flags (subpixel phase in low 2 bits).
    pub flags: u32,
}

/// A shaped glyph placement request for draw-batch emission.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphPlacement {
    /// Key identifying the cached glyph.
    pub key: GlyphAtlasKey,
    /// Continuous screen-space pen X coordinate.
    pub pen_x: f32,
    /// Continuous screen-space baseline Y coordinate.
    pub pen_y: f32,
    /// Desired render scale (1.0 for pixel-exact bitmaps, arbitrary for SDF).
    pub scale: f32,
    /// Foreground RGBA color.
    pub color_rgba: [f32; 4],
    /// Active clip rectangle ID.
    pub clip_id: u32,
}

/// Instanced draw batch of glyphs sharing the same format pipeline and atlas page.
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphDrawBatch {
    /// Glyph format (determines shader pipeline).
    pub format: GlyphFormat,
    /// Backing atlas page (determines bound texture descriptor).
    pub page_id: AtlasPageId,
    /// Instanced quad vertices for GPU draw-instanced submission.
    pub instances: Vec<GlyphQuadVertex>,
    /// Screen-space bounding box `[min_x, min_y, max_x, max_y]`.
    pub bounds: [f32; 4],
}

impl GlyphDrawBatch {
    /// Number of glyph quad instances in this batch.
    #[inline]
    pub fn instance_count(&self) -> usize {
        self.instances.len()
    }

    /// Returns `true` if the batch has no instances.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.instances.is_empty()
    }
}

/// Per-pool dirty upload batches flushed from [`GpuGlyphCache`].
#[derive(Debug, Clone, Default)]
pub struct GlyphPoolUploadBatches {
    /// Dirty uploads for grayscale alpha glyphs.
    pub alpha8: DirtyUploadBatch,
    /// Dirty uploads for LCD subpixel glyphs.
    pub lcd_rgb8: DirtyUploadBatch,
    /// Dirty uploads for RGBA color emoji glyphs.
    pub color_rgba8: DirtyUploadBatch,
    /// Dirty uploads for SDF glyphs.
    pub sdf8: DirtyUploadBatch,
}

impl GlyphPoolUploadBatches {
    /// Total staging bytes across all 4 glyph pools.
    pub fn total_bytes(&self) -> usize {
        self.alpha8.total_bytes()
            + self.lcd_rgb8.total_bytes()
            + self.color_rgba8.total_bytes()
            + self.sdf8.total_bytes()
    }

    /// Total copy commands across all 4 glyph pools.
    pub fn total_commands(&self) -> usize {
        self.alpha8.command_count()
            + self.lcd_rgb8.command_count()
            + self.color_rgba8.command_count()
            + self.sdf8.command_count()
    }

    /// Returns `true` if all 4 pools have no pending uploads.
    pub fn is_empty(&self) -> bool {
        self.alpha8.is_empty()
            && self.lcd_rgb8.is_empty()
            && self.color_rgba8.is_empty()
            && self.sdf8.is_empty()
    }
}

/// Configuration for [`GpuGlyphCache`]'s four dedicated atlas pools.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphCacheConfig {
    /// Page size for `Alpha8` grayscale glyph pool.
    pub alpha_page_size: AtlasSize,
    /// VRAM budget for `Alpha8` pool.
    pub alpha_vram_budget: usize,
    /// Page size for `LcdRgb8` subpixel glyph pool.
    pub lcd_page_size: AtlasSize,
    /// VRAM budget for `LcdRgb8` pool.
    pub lcd_vram_budget: usize,
    /// Page size for `ColorRgba8` emoji pool.
    pub emoji_page_size: AtlasSize,
    /// VRAM budget for `ColorRgba8` pool.
    pub emoji_vram_budget: usize,
    /// Page size for `Sdf8` signed-distance-field glyph pool.
    pub sdf_page_size: AtlasSize,
    /// VRAM budget for `Sdf8` pool.
    pub sdf_vram_budget: usize,
    /// SDF generator parameters.
    pub sdf_config: SdfConfig,
    /// Canonical font size in pixels used when rasterizing SDF glyphs.
    pub sdf_canonical_size_px: f32,
}

impl Default for GlyphCacheConfig {
    fn default() -> Self {
        Self {
            alpha_page_size: AtlasSize::PAGE_2048,
            alpha_vram_budget: 16 * 1024 * 1024,
            lcd_page_size: AtlasSize::PAGE_2048,
            lcd_vram_budget: 32 * 1024 * 1024,
            emoji_page_size: AtlasSize::PAGE_2048,
            emoji_vram_budget: 64 * 1024 * 1024,
            sdf_page_size: AtlasSize::PAGE_2048,
            sdf_vram_budget: 16 * 1024 * 1024,
            sdf_config: SdfConfig::default(),
            sdf_canonical_size_px: 48.0,
        }
    }
}

/// Operational statistics for [`GpuGlyphCache`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphCacheStats {
    /// Total cache hits.
    pub hits: u64,
    /// Total cache misses.
    pub misses: u64,
    /// Cache hit rate in `[0.0, 1.0]`.
    pub hit_rate: f32,
    /// Total live cached glyphs across all pools.
    pub live_glyphs: usize,
    /// Live glyphs in `Alpha8` pool.
    pub alpha_glyphs: usize,
    /// Live glyphs in `LcdRgb8` pool.
    pub lcd_glyphs: usize,
    /// Live glyphs in `ColorRgba8` pool.
    pub emoji_glyphs: usize,
    /// Live glyphs in `Sdf8` pool.
    pub sdf_glyphs: usize,
    /// Total VRAM bytes used across all 4 pools.
    pub total_vram_bytes: usize,
    /// Total cumulative evictions across all 4 pools.
    pub total_evictions: u64,
}

/// Multi-pool GPU glyph cache supporting grayscale alpha, 4-phase LCD subpixel,
/// full-color RGBA emoji, and exact EDT SDF glyphs with sorted instanced draw
/// batching.
#[derive(Debug, Clone)]
pub struct GpuGlyphCache {
    config: GlyphCacheConfig,
    alpha_pool: MultiPageAtlasManager,
    lcd_pool: MultiPageAtlasManager,
    emoji_pool: MultiPageAtlasManager,
    sdf_pool: MultiPageAtlasManager,
    sdf_generator: SdfGenerator,
    entries: HashMap<GlyphAtlasKey, CachedGlyph>,
    alloc_to_key: HashMap<(GlyphFormat, AllocationId), GlyphAtlasKey>,
    current_frame: FrameIndex,
    hits: u64,
    misses: u64,
}

impl GpuGlyphCache {
    /// Creates a new [`GpuGlyphCache`] with 4 dedicated atlas pools.
    ///
    /// `Alpha8` and `LcdRgb8` use [`ShelfAtlasAllocator`] for uniform glyph
    /// heights; `ColorRgba8` and `Sdf8` use [`SkylineAtlasAllocator`] with
    /// waste-map recycling for variable-sized emoji and padded SDF bitmaps.
    pub fn new(config: GlyphCacheConfig) -> Result<Self, AtlasError> {
        let make_pool = |format: AtlasPixelFormat,
                         size: AtlasSize,
                         budget: usize,
                         policy: AtlasPagePolicy| {
            MultiPageAtlasManager::new(AtlasManagerConfig {
                format,
                page_width: size.width,
                page_height: size.height,
                max_pages: 16,
                default_padding: 1,
                extrude_borders: true,
                policy,
                eviction: AtlasEvictionPolicy {
                    vram_budget_bytes: budget,
                    ..AtlasEvictionPolicy::default()
                },
                dirty_merge_slack_texels: 256,
            })
        };

        let shelf_policy = AtlasPagePolicy::Shelf(ShelfConfig::default());
        let skyline_policy = AtlasPagePolicy::Skyline(SkylineConfig::default());

        Ok(Self {
            config,
            alpha_pool: make_pool(
                AtlasPixelFormat::Alpha8,
                config.alpha_page_size,
                config.alpha_vram_budget,
                shelf_policy,
            )?,
            lcd_pool: make_pool(
                AtlasPixelFormat::LcdRgb8,
                config.lcd_page_size,
                config.lcd_vram_budget,
                shelf_policy,
            )?,
            emoji_pool: make_pool(
                AtlasPixelFormat::ColorRgba8,
                config.emoji_page_size,
                config.emoji_vram_budget,
                skyline_policy,
            )?,
            sdf_pool: make_pool(
                AtlasPixelFormat::Sdf8,
                config.sdf_page_size,
                config.sdf_vram_budget,
                skyline_policy,
            )?,
            sdf_generator: SdfGenerator::new(),
            entries: HashMap::new(),
            alloc_to_key: HashMap::new(),
            current_frame: FrameIndex(0),
            hits: 0,
            misses: 0,
        })
    }

    /// Advances the frame counter on all 4 pools for frame-pinning and LRU aging.
    pub fn begin_frame(&mut self, frame: FrameIndex) {
        self.current_frame = frame;
        self.alpha_pool.begin_frame(frame);
        self.lcd_pool.begin_frame(frame);
        self.emoji_pool.begin_frame(frame);
        self.sdf_pool.begin_frame(frame);
    }

    /// Returns the active configuration.
    #[inline]
    pub const fn config(&self) -> GlyphCacheConfig {
        self.config
    }

    /// Looks up a cached glyph, updating its LRU timestamp and current-frame pin.
    pub fn get(&mut self, key: &GlyphAtlasKey) -> Option<CachedGlyph> {
        let Some(entry) = self.entries.get_mut(key) else {
            self.misses = self.misses.saturating_add(1);
            return None;
        };
        self.hits = self.hits.saturating_add(1);
        entry.last_used_frame = self.current_frame;
        entry.hit_count = entry.hit_count.saturating_add(1);
        let alloc_id = entry.allocation_id;
        let format = entry.format;
        let snapshot = *entry;
        let _ = self.pool_mut(format).touch(alloc_id);
        Some(snapshot)
    }

    /// Returns `true` if `key` is currently resident in the cache (without touching LRU).
    pub fn contains(&self, key: &GlyphAtlasKey) -> bool {
        self.entries.contains_key(key)
    }

    /// Inserts a rasterized glyph into its format-appropriate atlas pool.
    ///
    /// When `key.format == GlyphFormat::Sdf8` and `input.input_format == GlyphFormat::Alpha8`,
    /// this method automatically runs [`SdfGenerator::generate_from_alpha`] to
    /// produce an exact $O(W \cdot H)$ EDT signed distance field before upload.
    pub fn insert_glyph(
        &mut self,
        key: GlyphAtlasKey,
        input: GlyphRasterInput<'_>,
    ) -> Result<CachedGlyph, AtlasError> {
        // Normalize subpixel phase according to format.
        let normalized_key = GlyphAtlasKey {
            subpixel_phase: if key.format.uses_subpixel_phase() {
                key.subpixel_phase
            } else {
                SubpixelPhase::P0
            },
            ..key
        };

        // If already cached, return existing after touching LRU without recording a miss.
        if self.entries.contains_key(&normalized_key)
            && let Some(existing) = self.get(&normalized_key)
        {
            return Ok(existing);
        }

        let (upload_w, upload_h, upload_pixels_owned, mut metrics) =
            if normalized_key.format == GlyphFormat::Sdf8
                && input.input_format == GlyphFormat::Alpha8
            {
                let sdf = self.sdf_generator.generate_from_alpha(
                    input.pixels,
                    input.width,
                    input.height,
                    &self.config.sdf_config,
                )?;
                let mut m = input.metrics;
                m.bitmap_width = input.width;
                m.bitmap_height = input.height;
                m.sdf_spread_px = sdf.spread_px;
                m.sdf_padding_px = sdf.padding_px;
                if m.sdf_base_size_px <= 0.0 {
                    m.sdf_base_size_px = normalized_key.size_px();
                }
                (sdf.width, sdf.height, Some(sdf.data), m)
            } else if normalized_key.format == input.input_format {
                (input.width, input.height, None, input.metrics)
            } else {
                return Err(AtlasError::FormatMismatch {
                    expected: normalized_key.format.to_atlas_format().display_name(),
                    actual: input.input_format.to_atlas_format().display_name(),
                });
            };

        if metrics.bitmap_width == 0 {
            metrics.bitmap_width = input.width;
        }
        if metrics.bitmap_height == 0 {
            metrics.bitmap_height = input.height;
        }

        let pixel_slice: &[u8] = match &upload_pixels_owned {
            Some(buf) => buf.as_slice(),
            None => input.pixels,
        };

        let region = self
            .pool_mut(normalized_key.format)
            .allocate_and_upload(upload_w, upload_h, pixel_slice)?;

        // Reconcile any LRU evictions triggered by the allocation.
        self.reconcile_evictions(normalized_key.format);

        let cached = CachedGlyph {
            key: normalized_key,
            allocation_id: region.allocation_id,
            page_id: region.page_id,
            atlas_rect: region.inner_rect,
            uv: region.uv,
            metrics,
            format: normalized_key.format,
            last_used_frame: self.current_frame,
            hit_count: 0,
        };

        self.entries.insert(normalized_key, cached);
        self.alloc_to_key
            .insert((normalized_key.format, region.allocation_id), normalized_key);
        Ok(cached)
    }

    /// Compacts fragmented pages across all 4 pools and updates cached glyph
    /// rectangles and UVs in place.
    pub fn compact_all_pools(&mut self, min_frag: f32) -> Result<usize, AtlasError> {
        let mut total_relocated = 0usize;
        for fmt in [
            GlyphFormat::Alpha8,
            GlyphFormat::LcdRgb8,
            GlyphFormat::ColorRgba8,
            GlyphFormat::Sdf8,
        ] {
            let report = self.pool_mut(fmt).compact_all_fragmented(min_frag)?;
            for reloc in &report.relocations {
                if let Some(&key) = self.alloc_to_key.get(&(fmt, reloc.allocation_id)) {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        entry.atlas_rect = reloc.new_inner_rect;
                        entry.uv = reloc.new_uv;
                    }
                    total_relocated += 1;
                }
            }
        }
        Ok(total_relocated)
    }

    /// Flushes coalesced dirty upload batches across all 4 glyph pools.
    pub fn flush_dirty_uploads(&mut self) -> GlyphPoolUploadBatches {
        GlyphPoolUploadBatches {
            alpha8: self.alpha_pool.flush_dirty_uploads(),
            lcd_rgb8: self.lcd_pool.flush_dirty_uploads(),
            color_rgba8: self.emoji_pool.flush_dirty_uploads(),
            sdf8: self.sdf_pool.flush_dirty_uploads(),
        }
    }

    /// Builds GPU-ready instanced [`GlyphDrawBatch`]es for `placements`,
    /// automatically sorted by `(format, page_id)` to minimize pipeline and
    /// descriptor set switches.
    pub fn build_draw_batches(&mut self, placements: &[GlyphPlacement]) -> Vec<GlyphDrawBatch> {
        let mut grouped: BTreeMap<(GlyphFormat, AtlasPageId), Vec<GlyphQuadVertex>> =
            BTreeMap::new();

        for p in placements {
            let (int_x, phase) = if p.key.format.uses_subpixel_phase() {
                SubpixelPhase::quantize_x(p.pen_x)
            } else {
                (p.pen_x.round() as i32, SubpixelPhase::P0)
            };

            let lookup_key = GlyphAtlasKey {
                subpixel_phase: phase,
                ..p.key
            };

            // Try exact phase first, falling back to P0 if only P0 was cached.
            let cached = match self.get(&lookup_key) {
                Some(c) => c,
                None if phase != SubpixelPhase::P0 => {
                    let fallback = GlyphAtlasKey {
                        subpixel_phase: SubpixelPhase::P0,
                        ..p.key
                    };
                    match self.get(&fallback) {
                        Some(c) => c,
                        None => continue,
                    }
                }
                None => continue,
            };

            let scale = if cached.format == GlyphFormat::Sdf8 {
                let base = cached.metrics.sdf_base_size_px.max(1.0);
                let target_size = p.key.size_px() * p.scale.max(0.01);
                target_size / base
            } else {
                p.scale.max(0.01)
            };

            let pad_px = (cached.metrics.sdf_padding_px as f32) * scale;
            let pos_x = (int_x as f32) + cached.metrics.bearing_x * scale - pad_px;
            let pos_y = p.pen_y.round() - cached.metrics.bearing_y * scale - pad_px;
            let size_x = (cached.atlas_rect.width as f32) * scale;
            let size_y = (cached.atlas_rect.height as f32) * scale;

            let sdf_params = if cached.format == GlyphFormat::Sdf8 {
                [
                    cached.metrics.sdf_spread_px,
                    (self.config.sdf_config.edge_value as f32) / 255.0,
                    scale,
                    0.0,
                ]
            } else {
                [0.0; 4]
            };

            let quad = GlyphQuadVertex {
                pos_x,
                pos_y,
                size_x,
                size_y,
                uv_min_x: cached.uv.u0,
                uv_min_y: cached.uv.v0,
                uv_max_x: cached.uv.u1,
                uv_max_y: cached.uv.v1,
                color_rgba: p.color_rgba,
                sdf_params,
                page_id: cached.page_id.raw(),
                format_code: cached.format.pipeline_code(),
                clip_id: p.clip_id,
                flags: phase.index() as u32,
            };

            grouped
                .entry((cached.format, cached.page_id))
                .or_default()
                .push(quad);
        }

        grouped
            .into_iter()
            .map(|((format, page_id), instances)| {
                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for q in &instances {
                    min_x = min_x.min(q.pos_x);
                    min_y = min_y.min(q.pos_y);
                    max_x = max_x.max(q.pos_x + q.size_x);
                    max_y = max_y.max(q.pos_y + q.size_y);
                }
                if !min_x.is_finite() {
                    min_x = 0.0;
                    min_y = 0.0;
                    max_x = 0.0;
                    max_y = 0.0;
                }
                GlyphDrawBatch {
                    format,
                    page_id,
                    instances,
                    bounds: [min_x, min_y, max_x, max_y],
                }
            })
            .collect()
    }

    /// Returns a read-only reference to the underlying atlas pool for `format`.
    pub fn pool(&self, format: GlyphFormat) -> &MultiPageAtlasManager {
        match format {
            GlyphFormat::Alpha8 => &self.alpha_pool,
            GlyphFormat::LcdRgb8 => &self.lcd_pool,
            GlyphFormat::ColorRgba8 => &self.emoji_pool,
            GlyphFormat::Sdf8 => &self.sdf_pool,
        }
    }

    /// Collects aggregate statistics across all 4 glyph pools.
    pub fn stats(&self) -> GlyphCacheStats {
        let total_lookups = self.hits.saturating_add(self.misses);
        let hit_rate = if total_lookups == 0 {
            0.0
        } else {
            (self.hits as f64 / total_lookups as f64) as f32
        };
        let alpha_s = self.alpha_pool.stats();
        let lcd_s = self.lcd_pool.stats();
        let emoji_s = self.emoji_pool.stats();
        let sdf_s = self.sdf_pool.stats();

        GlyphCacheStats {
            hits: self.hits,
            misses: self.misses,
            hit_rate,
            live_glyphs: self.entries.len(),
            alpha_glyphs: alpha_s.live_allocations,
            lcd_glyphs: lcd_s.live_allocations,
            emoji_glyphs: emoji_s.live_allocations,
            sdf_glyphs: sdf_s.live_allocations,
            total_vram_bytes: alpha_s.current_vram_bytes
                + lcd_s.current_vram_bytes
                + emoji_s.current_vram_bytes
                + sdf_s.current_vram_bytes,
            total_evictions: alpha_s.total_evictions
                + lcd_s.total_evictions
                + emoji_s.total_evictions
                + sdf_s.total_evictions,
        }
    }

    /// Verifies invariants across all 4 pools and the glyph entry maps.
    pub fn verify_all_invariants(&self) -> Result<(), String> {
        self.alpha_pool.verify_all_invariants()?;
        self.lcd_pool.verify_all_invariants()?;
        self.emoji_pool.verify_all_invariants()?;
        self.sdf_pool.verify_all_invariants()?;
        if self.entries.len() != self.alloc_to_key.len() {
            return Err(format!(
                "glyph cache entries ({}) != reverse index ({})",
                self.entries.len(),
                self.alloc_to_key.len()
            ));
        }
        Ok(())
    }

    fn pool_mut(&mut self, format: GlyphFormat) -> &mut MultiPageAtlasManager {
        match format {
            GlyphFormat::Alpha8 => &mut self.alpha_pool,
            GlyphFormat::LcdRgb8 => &mut self.lcd_pool,
            GlyphFormat::ColorRgba8 => &mut self.emoji_pool,
            GlyphFormat::Sdf8 => &mut self.sdf_pool,
        }
    }

    fn reconcile_evictions(&mut self, format: GlyphFormat) {
        let evicted = self.pool_mut(format).take_evicted_ids();
        for alloc_id in evicted {
            if let Some(key) = self.alloc_to_key.remove(&(format, alloc_id)) {
                self.entries.remove(&key);
            }
        }
    }
}

// ============================================================================
// Section 6: Vulkan Render-Graph, Liveness Analysis & Transient Heap Aliasing
// ============================================================================

/// Strongly typed handle for a resource tracked by [`RenderGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ResourceHandle(pub u32);

impl ResourceHandle {
    /// Returns the raw numeric resource index.
    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

impl fmt::Display for ResourceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Res({})", self.0)
    }
}

/// Strongly typed identifier for a pass node in [`RenderGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct PassId(pub u32);

impl PassId {
    /// Returns the raw numeric pass index.
    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

impl fmt::Display for PassId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pass({})", self.0)
    }
}

/// Strongly typed identifier for a transient VRAM heap backing aliased resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct HeapId(pub u32);

impl HeapId {
    /// Returns the raw numeric heap index.
    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

impl fmt::Display for HeapId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Heap({})", self.0)
    }
}

/// Vulkan image layout states used for automatic pipeline barrier transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageLayout {
    /// Initial undefined layout (contents may be discarded on transition).
    #[default]
    Undefined,
    /// General layout supporting compute storage image read/write.
    General,
    /// Optimal layout for color render target attachments.
    ColorAttachmentOptimal,
    /// Optimal layout for depth/stencil write attachments.
    DepthStencilAttachmentOptimal,
    /// Optimal layout for read-only depth/stencil sampling or testing.
    DepthStencilReadOnlyOptimal,
    /// Optimal layout for fragment/compute sampled texture reads.
    ShaderReadOnlyOptimal,
    /// Optimal layout as transfer copy source.
    TransferSrcOptimal,
    /// Optimal layout as transfer copy destination.
    TransferDstOptimal,
    /// Swapchain presentation layout (`VK_IMAGE_LAYOUT_PRESENT_SRC_KHR`).
    PresentSrcKhr,
}

impl ImageLayout {
    /// Returns `true` if this layout is strictly read-only.
    #[inline]
    pub const fn is_read_only(self) -> bool {
        matches!(
            self,
            Self::DepthStencilReadOnlyOptimal
                | Self::ShaderReadOnlyOptimal
                | Self::TransferSrcOptimal
                | Self::PresentSrcKhr
        )
    }

    /// Returns `true` if this layout is a render-pass attachment layout.
    #[inline]
    pub const fn is_attachment(self) -> bool {
        matches!(
            self,
            Self::ColorAttachmentOptimal
                | Self::DepthStencilAttachmentOptimal
                | Self::DepthStencilReadOnlyOptimal
        )
    }

    /// Returns the Vulkan `VkImageLayout` integer constant.
    #[inline]
    pub const fn vulkan_layout_code(self) -> u32 {
        match self {
            Self::Undefined => 0,
            Self::General => 1,
            Self::ColorAttachmentOptimal => 2,
            Self::DepthStencilAttachmentOptimal => 3,
            Self::DepthStencilReadOnlyOptimal => 4,
            Self::ShaderReadOnlyOptimal => 5,
            Self::TransferSrcOptimal => 6,
            Self::TransferDstOptimal => 7,
            Self::PresentSrcKhr => 1_000_001_002,
        }
    }

    /// Human-readable Vulkan layout name.
    #[inline]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Undefined => "UNDEFINED",
            Self::General => "GENERAL",
            Self::ColorAttachmentOptimal => "COLOR_ATTACHMENT_OPTIMAL",
            Self::DepthStencilAttachmentOptimal => "DEPTH_STENCIL_ATTACHMENT_OPTIMAL",
            Self::DepthStencilReadOnlyOptimal => "DEPTH_STENCIL_READ_ONLY_OPTIMAL",
            Self::ShaderReadOnlyOptimal => "SHADER_READ_ONLY_OPTIMAL",
            Self::TransferSrcOptimal => "TRANSFER_SRC_OPTIMAL",
            Self::TransferDstOptimal => "TRANSFER_DST_OPTIMAL",
            Self::PresentSrcKhr => "PRESENT_SRC_KHR",
        }
    }
}

/// Bitmask of Vulkan memory access flags (`VkAccessFlags`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct AccessFlags(pub u32);

impl AccessFlags {
    /// No memory access.
    pub const NONE: Self = Self(0);
    /// Indirect command read.
    pub const INDIRECT_COMMAND_READ: Self = Self(1 << 0);
    /// Index buffer read.
    pub const INDEX_READ: Self = Self(1 << 1);
    /// Vertex attribute read.
    pub const VERTEX_ATTRIBUTE_READ: Self = Self(1 << 2);
    /// Uniform buffer read.
    pub const UNIFORM_READ: Self = Self(1 << 3);
    /// Input attachment read.
    pub const INPUT_ATTACHMENT_READ: Self = Self(1 << 4);
    /// Shader sampled/storage read.
    pub const SHADER_READ: Self = Self(1 << 5);
    /// Shader storage write.
    pub const SHADER_WRITE: Self = Self(1 << 6);
    /// Color attachment read (blending/load).
    pub const COLOR_ATTACHMENT_READ: Self = Self(1 << 7);
    /// Color attachment write.
    pub const COLOR_ATTACHMENT_WRITE: Self = Self(1 << 8);
    /// Depth/stencil attachment read.
    pub const DEPTH_STENCIL_ATTACHMENT_READ: Self = Self(1 << 9);
    /// Depth/stencil attachment write.
    pub const DEPTH_STENCIL_ATTACHMENT_WRITE: Self = Self(1 << 10);
    /// Transfer copy/blit read.
    pub const TRANSFER_READ: Self = Self(1 << 11);
    /// Transfer copy/blit write.
    pub const TRANSFER_WRITE: Self = Self(1 << 12);
    /// Host read.
    pub const HOST_READ: Self = Self(1 << 13);
    /// Host write.
    pub const HOST_WRITE: Self = Self(1 << 14);
    /// Generic memory read.
    pub const MEMORY_READ: Self = Self(1 << 15);
    /// Generic memory write.
    pub const MEMORY_WRITE: Self = Self(1 << 16);

    const WRITE_MASK: u32 = Self::SHADER_WRITE.0
        | Self::COLOR_ATTACHMENT_WRITE.0
        | Self::DEPTH_STENCIL_ATTACHMENT_WRITE.0
        | Self::TRANSFER_WRITE.0
        | Self::HOST_WRITE.0
        | Self::MEMORY_WRITE.0;

    /// Returns the raw Vulkan bitmask.
    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns `true` if no flags are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if all bits in `other` are set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any write access bit is set.
    #[inline]
    pub const fn is_write(self) -> bool {
        (self.0 & Self::WRITE_MASK) != 0
    }

    /// Returns the bitwise union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOr for AccessFlags {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for AccessFlags {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for AccessFlags {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for AccessFlags {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// Bitmask of Vulkan pipeline stages (`VkPipelineStageFlags`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PipelineStage(pub u32);

impl PipelineStage {
    /// Top of pipe (no prior execution dependency).
    pub const TOP_OF_PIPE: Self = Self(1 << 0);
    /// Draw indirect command fetch.
    pub const DRAW_INDIRECT: Self = Self(1 << 1);
    /// Vertex input assembly.
    pub const VERTEX_INPUT: Self = Self(1 << 2);
    /// Vertex shader stage.
    pub const VERTEX_SHADER: Self = Self(1 << 3);
    /// Early fragment depth/stencil tests.
    pub const EARLY_FRAGMENT_TESTS: Self = Self(1 << 8);
    /// Fragment shader stage.
    pub const FRAGMENT_SHADER: Self = Self(1 << 7);
    /// Late fragment depth/stencil tests.
    pub const LATE_FRAGMENT_TESTS: Self = Self(1 << 9);
    /// Color attachment blending/output.
    pub const COLOR_ATTACHMENT_OUTPUT: Self = Self(1 << 10);
    /// Compute shader stage.
    pub const COMPUTE_SHADER: Self = Self(1 << 11);
    /// Transfer/DMA copy stage.
    pub const TRANSFER: Self = Self(1 << 12);
    /// Bottom of pipe (presentation / external sync).
    pub const BOTTOM_OF_PIPE: Self = Self(1 << 13);
    /// All graphics pipeline stages.
    pub const ALL_GRAPHICS: Self = Self(1 << 15);
    /// All command stages.
    pub const ALL_COMMANDS: Self = Self(1 << 16);

    /// Returns the raw Vulkan bitmask.
    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns `true` if no stages are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if all stages in `other` are set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the bitwise union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOr for PipelineStage {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for PipelineStage {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for PipelineStage {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for PipelineStage {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// GPU resource backing type (image or buffer) with VRAM size & alignment math.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    /// 2D GPU image (with optional mip chain, array layers, and MSAA samples).
    Image {
        /// Base mip width in texels.
        width: u32,
        /// Base mip height in texels.
        height: u32,
        /// Number of mipmap levels (`>= 1`).
        mip_levels: u32,
        /// Number of array layers (`>= 1`).
        array_layers: u32,
        /// MSAA sample count (`1`, `2`, `4`, `8`).
        samples: u32,
        /// Texel format.
        format: AtlasPixelFormat,
    },
    /// Linear GPU buffer.
    Buffer {
        /// Buffer size in bytes.
        size_bytes: u64,
        /// Vulkan usage bitmask.
        usage_flags: u32,
    },
}

impl ResourceKind {
    /// Computes the required VRAM allocation size in bytes (including mip chain,
    /// array layers, and MSAA samples).
    pub fn byte_size(self) -> u64 {
        match self {
            Self::Image {
                width,
                height,
                mip_levels,
                array_layers,
                samples,
                format,
            } => {
                let bpp = format.bytes_per_pixel() as u64;
                let layers = (array_layers.max(1)) as u64;
                let smp = (samples.max(1)) as u64;
                let mips = mip_levels.max(1);
                let mut total = 0u64;
                let mut mw = width.max(1) as u64;
                let mut mh = height.max(1) as u64;
                for _ in 0..mips {
                    total = total.saturating_add(mw.saturating_mul(mh).saturating_mul(bpp));
                    mw = (mw / 2).max(1);
                    mh = (mh / 2).max(1);
                }
                total.saturating_mul(layers).saturating_mul(smp)
            }
            Self::Buffer { size_bytes, .. } => size_bytes.max(1),
        }
    }

    /// Required Vulkan device memory alignment in bytes.
    #[inline]
    pub const fn alignment(self) -> u64 {
        match self {
            // 64 KiB alignment satisfies tiled GPU image / bufferImageGranularity rules.
            Self::Image { .. } => 65_536,
            // 256-byte alignment satisfies uniform/storage buffer offset alignment.
            Self::Buffer { .. } => 256,
        }
    }

    /// Returns `true` if this resource is an image.
    #[inline]
    pub const fn is_image(self) -> bool {
        matches!(self, Self::Image { .. })
    }
}

/// Lifetime persistence category of a render-graph resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourcePersistence {
    /// Graph-owned temporary resource eligible for transient VRAM heap aliasing.
    Transient,
    /// External persistent resource imported into the graph (e.g. swapchain, glyph atlas).
    Imported,
    /// Resource whose contents are exported/preserved past the end of the graph.
    Exported,
}

/// Descriptor for a registered resource in [`RenderGraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceDesc {
    /// Unique resource handle.
    pub handle: ResourceHandle,
    /// Debug label.
    pub name: String,
    /// Image or buffer geometry and format.
    pub kind: ResourceKind,
    /// Transient, imported, or exported persistence.
    pub persistence: ResourcePersistence,
    /// Initial image layout at graph entry (`Undefined` for transient images).
    pub initial_layout: ImageLayout,
    /// Optional target image layout to transition to at graph exit (e.g. `PresentSrcKhr`).
    pub final_layout: Option<ImageLayout>,
}

/// Declares how a pass accesses a specific resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceUsage {
    /// Target resource handle.
    pub resource: ResourceHandle,
    /// Required image layout during this pass (ignored for buffers).
    pub layout: ImageLayout,
    /// Vulkan memory access flags.
    pub access: AccessFlags,
    /// Vulkan pipeline stage where the access occurs.
    pub stage: PipelineStage,
    /// `true` if this usage mutates the resource.
    pub is_write: bool,
    /// `true` if this pass discards/clears previous contents (allows `Undefined` old_layout).
    pub clears_contents: bool,
}

/// Hardware queue family on which a pass executes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PassQueueType {
    /// Graphics / rasterization queue.
    #[default]
    Graphics,
    /// Async or general compute queue.
    Compute,
    /// Dedicated DMA transfer queue.
    Transfer,
}

/// A render, compute, or transfer pass node in [`RenderGraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderPassNode {
    /// Pass identifier assigned by [`RenderGraph`].
    pub id: PassId,
    /// Human-readable debug name.
    pub name: String,
    /// Queue type.
    pub queue: PassQueueType,
    /// Resources read by this pass.
    pub reads: Vec<ResourceUsage>,
    /// Resources written by this pass.
    pub writes: Vec<ResourceUsage>,
    /// Marks a pass as having external side effects so dead-pass culling retains it.
    pub has_side_effects: bool,
    /// Marks a pass as an explicit output/swapchain sink.
    pub is_sink: bool,
}

impl RenderPassNode {
    /// Creates a new pass node builder.
    pub fn new(id: PassId, name: impl Into<String>, queue: PassQueueType) -> Self {
        Self {
            id,
            name: name.into(),
            queue,
            reads: Vec::new(),
            writes: Vec::new(),
            has_side_effects: false,
            is_sink: false,
        }
    }

    /// Declares a sampled/shader read on an image resource.
    pub fn read_image(
        mut self,
        resource: ResourceHandle,
        layout: ImageLayout,
        stage: PipelineStage,
        access: AccessFlags,
    ) -> Self {
        self.reads.push(ResourceUsage {
            resource,
            layout,
            access,
            stage,
            is_write: false,
            clears_contents: false,
        });
        self
    }

    /// Declares a write (color/depth attachment, storage write, or transfer dst) on an image.
    pub fn write_image(
        mut self,
        resource: ResourceHandle,
        layout: ImageLayout,
        stage: PipelineStage,
        access: AccessFlags,
        clears_contents: bool,
    ) -> Self {
        self.writes.push(ResourceUsage {
            resource,
            layout,
            access,
            stage,
            is_write: true,
            clears_contents,
        });
        self
    }

    /// Declares a read on a buffer resource.
    pub fn read_buffer(
        mut self,
        resource: ResourceHandle,
        stage: PipelineStage,
        access: AccessFlags,
    ) -> Self {
        self.reads.push(ResourceUsage {
            resource,
            layout: ImageLayout::Undefined,
            access,
            stage,
            is_write: false,
            clears_contents: false,
        });
        self
    }

    /// Declares a write on a buffer resource.
    pub fn write_buffer(
        mut self,
        resource: ResourceHandle,
        stage: PipelineStage,
        access: AccessFlags,
    ) -> Self {
        self.writes.push(ResourceUsage {
            resource,
            layout: ImageLayout::Undefined,
            access,
            stage,
            is_write: true,
            clears_contents: false,
        });
        self
    }

    /// Marks this pass as having side effects (prevents dead-pass culling).
    #[inline]
    pub const fn with_side_effects(mut self) -> Self {
        self.has_side_effects = true;
        self
    }

    /// Marks this pass as an output sink (e.g. swapchain composite).
    #[inline]
    pub const fn as_sink(mut self) -> Self {
        self.is_sink = true;
        self
    }
}

/// Liveness interval `[first_pass, last_pass]` of a resource in compiled
/// topological execution order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLifetime {
    /// Resource handle.
    pub resource: ResourceHandle,
    /// First execution index where the resource is accessed.
    pub first_pass: usize,
    /// Last execution index where the resource is accessed (inclusive).
    pub last_pass: usize,
    /// Required VRAM size in bytes.
    pub size_bytes: u64,
    /// Required VRAM alignment in bytes.
    pub alignment: u64,
    /// Whether this resource is transient (eligible for aliasing).
    pub is_transient: bool,
}

impl ResourceLifetime {
    /// Returns `true` if the inclusive pass intervals `[first_pass, last_pass]` overlap.
    #[inline]
    pub const fn overlaps(&self, other: &Self) -> bool {
        self.first_pass <= other.last_pass && other.first_pass <= self.last_pass
    }

    /// Inclusive number of passes spanned by this lifetime.
    #[inline]
    pub const fn pass_span(&self) -> usize {
        self.last_pass.saturating_sub(self.first_pass).saturating_add(1)
    }
}

/// Placement of a transient resource inside an aliased VRAM heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransientHeapAllocation {
    /// Transient resource handle.
    pub resource: ResourceHandle,
    /// Backing transient heap ID.
    pub heap_id: HeapId,
    /// Aligned byte offset inside `heap_id`.
    pub offset_bytes: u64,
    /// Byte length of the allocation.
    pub size_bytes: u64,
    /// Alignment enforced for `offset_bytes`.
    pub alignment: u64,
    /// Inclusive first execution pass index.
    pub first_pass: usize,
    /// Inclusive last execution pass index.
    pub last_pass: usize,
}

impl TransientHeapAllocation {
    /// Exclusive end byte offset inside the heap.
    #[inline]
    pub const fn end_bytes(&self) -> u64 {
        self.offset_bytes.saturating_add(self.size_bytes)
    }

    /// Returns `true` if the byte ranges `[offset, end)` intersect.
    #[inline]
    pub const fn byte_range_overlaps(&self, other: &Self) -> bool {
        self.offset_bytes < other.end_bytes() && other.offset_bytes < self.end_bytes()
    }

    /// Returns `true` if the inclusive liveness intervals intersect.
    #[inline]
    pub const fn lifetime_overlaps(&self, other: &Self) -> bool {
        self.first_pass <= other.last_pass && other.first_pass <= self.last_pass
    }
}

/// Output of [`TransientHeapAliaser::alias_lifetimes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransientAliasingResult {
    /// Assigned heap placements for all transient resources.
    pub allocations: Vec<TransientHeapAllocation>,
    /// Final required byte size of each heap `(HeapId, bytes)`.
    pub heap_sizes: Vec<(HeapId, u64)>,
    /// Sum of aliased heap sizes in bytes.
    pub total_aliased_bytes: u64,
    /// Sum of individual transient resource sizes without aliasing.
    pub total_unaliased_bytes: u64,
}

impl TransientAliasingResult {
    /// Total VRAM bytes saved via transient aliasing.
    #[inline]
    pub const fn saved_bytes(&self) -> u64 {
        self.total_unaliased_bytes
            .saturating_sub(self.total_aliased_bytes)
    }

    /// Fraction of transient VRAM saved in `[0.0, 1.0]`.
    pub fn savings_ratio(&self) -> f32 {
        if self.total_unaliased_bytes == 0 {
            0.0
        } else {
            (self.saved_bytes() as f64 / self.total_unaliased_bytes as f64) as f32
        }
    }
}

/// Rounds `value` up to the next multiple of `alignment` (non-zero).
#[inline]
fn align_up_u64(value: u64, alignment: u64) -> u64 {
    let a = alignment.max(1);
    let rem = value % a;
    if rem == 0 {
        value
    } else {
        value.saturating_add(a - rem)
    }
}

/// Greedy interval-graph transient VRAM heap aliaser.
///
/// Packs non-overlapping resource lifetimes `[first_pass, last_pass]` onto
/// shared aligned byte offsets inside one or more Vulkan device-memory heaps,
/// guaranteeing that no two resources with overlapping lifetimes ever share
/// memory bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransientHeapAliaser {
    /// Maximum size of a single VRAM heap before spilling into a second heap.
    pub max_heap_size_bytes: u64,
}

impl Default for TransientHeapAliaser {
    fn default() -> Self {
        Self {
            // 512 MiB default single transient heap cap.
            max_heap_size_bytes: 512 * 1024 * 1024,
        }
    }
}

impl TransientHeapAliaser {
    /// Creates an aliaser with a custom per-heap byte cap.
    pub const fn with_max_heap_size(max_heap_size_bytes: u64) -> Self {
        Self {
            max_heap_size_bytes,
        }
    }

    /// Computes aliased heap offsets for all transient resources in `lifetimes`
    /// and mathematically verifies the zero-overlap invariant before returning.
    pub fn alias_lifetimes(
        &self,
        lifetimes: &[ResourceLifetime],
    ) -> Result<TransientAliasingResult, AtlasError> {
        let mut transient: Vec<ResourceLifetime> = lifetimes
            .iter()
            .copied()
            .filter(|lt| lt.is_transient && lt.size_bytes > 0)
            .collect();

        let total_unaliased_bytes: u64 = transient
            .iter()
            .map(|lt| align_up_u64(lt.size_bytes, lt.alignment))
            .sum();

        // Sort largest-first, then longest-lifetime-first, then handle for determinism.
        transient.sort_unstable_by(|a, b| {
            b.size_bytes
                .cmp(&a.size_bytes)
                .then_with(|| b.pass_span().cmp(&a.pass_span()))
                .then_with(|| a.resource.cmp(&b.resource))
        });

        let mut heaps: Vec<Vec<TransientHeapAllocation>> = Vec::new();
        let mut heap_high_water: Vec<u64> = Vec::new();

        for lt in transient {
            if lt.size_bytes > self.max_heap_size_bytes {
                return Err(AtlasError::TransientHeapExhausted {
                    requested_bytes: lt.size_bytes,
                    max_heap_bytes: self.max_heap_size_bytes,
                });
            }

            let mut placed = false;
            for (h_idx, existing) in heaps.iter_mut().enumerate() {
                if let Some(offset) = self.find_lowest_fit_offset(existing, &lt) {
                    let end = offset.saturating_add(lt.size_bytes);
                    if end <= self.max_heap_size_bytes {
                        existing.push(TransientHeapAllocation {
                            resource: lt.resource,
                            heap_id: HeapId(h_idx as u32),
                            offset_bytes: offset,
                            size_bytes: lt.size_bytes,
                            alignment: lt.alignment.max(1),
                            first_pass: lt.first_pass,
                            last_pass: lt.last_pass,
                        });
                        if end > heap_high_water[h_idx] {
                            heap_high_water[h_idx] = end;
                        }
                        placed = true;
                        break;
                    }
                }
            }

            if !placed {
                let h_idx = heaps.len();
                let alloc = TransientHeapAllocation {
                    resource: lt.resource,
                    heap_id: HeapId(h_idx as u32),
                    offset_bytes: 0,
                    size_bytes: lt.size_bytes,
                    alignment: lt.alignment.max(1),
                    first_pass: lt.first_pass,
                    last_pass: lt.last_pass,
                };
                heap_high_water.push(lt.size_bytes);
                heaps.push(vec![alloc]);
            }
        }

        let mut allocations: Vec<TransientHeapAllocation> = heaps.into_iter().flatten().collect();
        allocations.sort_unstable_by_key(|a| (a.heap_id, a.offset_bytes, a.first_pass));

        // Prove zero-overlap & alignment invariants.
        Self::verify_zero_overlap(&allocations)?;

        let heap_sizes: Vec<(HeapId, u64)> = heap_high_water
            .into_iter()
            .enumerate()
            .map(|(idx, sz)| (HeapId(idx as u32), sz))
            .collect();
        let total_aliased_bytes: u64 = heap_sizes.iter().map(|&(_, sz)| sz).sum();

        Ok(TransientAliasingResult {
            allocations,
            heap_sizes,
            total_aliased_bytes,
            total_unaliased_bytes,
        })
    }

    /// Finds the lowest aligned byte offset in `existing` that does not overlap
    /// any allocation whose lifetime intersects `candidate`.
    fn find_lowest_fit_offset(
        &self,
        existing: &[TransientHeapAllocation],
        candidate: &ResourceLifetime,
    ) -> Option<u64> {
        let mut blocking: Vec<(u64, u64)> = existing
            .iter()
            .filter(|a| a.first_pass <= candidate.last_pass && candidate.first_pass <= a.last_pass)
            .map(|a| (a.offset_bytes, a.end_bytes()))
            .collect();
        blocking.sort_unstable_by_key(|&(start, _)| start);

        let mut offset = 0u64;
        for (b_start, b_end) in blocking {
            let aligned = align_up_u64(offset, candidate.alignment);
            if aligned.saturating_add(candidate.size_bytes) <= b_start {
                return Some(aligned);
            }
            if b_end > offset {
                offset = b_end;
            }
        }

        let final_aligned = align_up_u64(offset, candidate.alignment);
        if final_aligned.saturating_add(candidate.size_bytes) <= self.max_heap_size_bytes {
            Some(final_aligned)
        } else {
            None
        }
    }

    /// Mathematically verifies that NO two allocations on the same heap with
    /// overlapping lifetimes `[first_pass, last_pass]` share any byte offset,
    /// and that every offset satisfies its alignment requirement.
    pub fn verify_zero_overlap(allocations: &[TransientHeapAllocation]) -> Result<(), AtlasError> {
        for (i, a) in allocations.iter().enumerate() {
            let align = a.alignment.max(1);
            if a.offset_bytes % align != 0 {
                return Err(AtlasError::InvariantViolation(format!(
                    "transient allocation {} offset {} not aligned to {align}",
                    a.resource, a.offset_bytes
                )));
            }
            for b in allocations.iter().skip(i + 1) {
                if a.heap_id == b.heap_id && a.lifetime_overlaps(b) && a.byte_range_overlaps(b) {
                    return Err(AtlasError::AliasOverlapViolation {
                        resource_a: a.resource,
                        resource_b: b.resource,
                        heap_id: a.heap_id,
                    });
                }
            }
        }
        Ok(())
    }

    /// Computes total live transient memory at each execution pass index `0..pass_count`.
    pub fn memory_timeline(
        allocations: &[TransientHeapAllocation],
        pass_count: usize,
    ) -> Vec<u64> {
        let mut timeline = vec![0u64; pass_count];
        for (pass_idx, slot) in timeline.iter_mut().enumerate() {
            let mut sum = 0u64;
            for a in allocations {
                if pass_idx >= a.first_pass && pass_idx <= a.last_pass {
                    sum = sum.saturating_add(a.size_bytes);
                }
            }
            *slot = sum;
        }
        timeline
    }
}

/// Automatically generated Vulkan pipeline / image-layout / memory barrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipelineBarrier {
    /// Resource synchronized by this barrier.
    pub resource: ResourceHandle,
    /// Producer pipeline stage(s).
    pub src_stage: PipelineStage,
    /// Consumer pipeline stage(s).
    pub dst_stage: PipelineStage,
    /// Producer memory access mask.
    pub src_access: AccessFlags,
    /// Consumer memory access mask.
    pub dst_access: AccessFlags,
    /// Previous image layout (`Undefined` for buffers or discard transitions).
    pub old_layout: ImageLayout,
    /// Target image layout (`Undefined` for buffers).
    pub new_layout: ImageLayout,
    /// `true` when emitted because a transient heap byte range changed owner.
    pub is_aliasing_barrier: bool,
}

impl PipelineBarrier {
    /// Returns `true` if this barrier performs an image layout transition.
    #[inline]
    pub const fn is_layout_transition(&self) -> bool {
        self.old_layout as u8 != self.new_layout as u8
    }

    /// Returns `true` if this barrier only synchronizes execution (no cache flush/invalidate).
    #[inline]
    pub const fn is_execution_only(&self) -> bool {
        self.src_access.is_empty() && self.dst_access.is_empty() && !self.is_layout_transition()
    }
}

/// All barriers associated with a single compiled render pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassBarrierBatch {
    /// Index in [`CompiledRenderGraph::execution_order`].
    pub pass_index: usize,
    /// Pass identifier.
    pub pass_id: PassId,
    /// Barriers that must execute immediately before this pass begins.
    pub pre_barriers: Vec<PipelineBarrier>,
}

/// Compiled, validated, dead-pass-culled, memory-aliased Vulkan render graph.
#[derive(Debug, Clone)]
pub struct CompiledRenderGraph {
    /// Topologically sorted live pass execution order.
    pub execution_order: Vec<PassId>,
    /// Unreachable passes eliminated by dead-pass culling.
    pub culled_passes: Vec<PassId>,
    /// Pass debug names by ID.
    pub pass_names: HashMap<PassId, String>,
    /// Resource liveness intervals across `execution_order`.
    pub lifetimes: HashMap<ResourceHandle, ResourceLifetime>,
    /// Aliased transient heap placements.
    pub transient_allocations: Vec<TransientHeapAllocation>,
    /// Required byte size per transient heap.
    pub heap_sizes: Vec<(HeapId, u64)>,
    /// Total aliased transient VRAM bytes.
    pub total_heap_bytes: u64,
    /// Total unaliased transient VRAM bytes (baseline without aliasing).
    pub unaliased_transient_bytes: u64,
    /// Per-pass Vulkan pipeline barriers.
    pub barrier_batches: Vec<PassBarrierBatch>,
    /// Graph-exit barriers (e.g. transitioning swapchain to `PresentSrcKhr`).
    pub final_barriers: Vec<PipelineBarrier>,
}

impl CompiledRenderGraph {
    /// Total transient VRAM bytes saved by aliasing.
    #[inline]
    pub const fn memory_savings_bytes(&self) -> u64 {
        self.unaliased_transient_bytes
            .saturating_sub(self.total_heap_bytes)
    }

    /// Fraction of transient VRAM saved in `[0.0, 1.0]`.
    pub fn memory_savings_ratio(&self) -> f32 {
        if self.unaliased_transient_bytes == 0 {
            0.0
        } else {
            (self.memory_savings_bytes() as f64 / self.unaliased_transient_bytes as f64) as f32
        }
    }

    /// Total number of pipeline barriers across all passes plus final barriers.
    pub fn total_barrier_count(&self) -> usize {
        let pass_barriers: usize = self
            .barrier_batches
            .iter()
            .map(|b| b.pre_barriers.len())
            .sum();
        pass_barriers + self.final_barriers.len()
    }

    /// Returns the pre-barriers scheduled for `pass_id`.
    pub fn barriers_for_pass(&self, pass_id: PassId) -> &[PipelineBarrier] {
        self.barrier_batches
            .iter()
            .find(|b| b.pass_id == pass_id)
            .map(|b| b.pre_barriers.as_slice())
            .unwrap_or(&[])
    }

    /// Returns the transient heap placement for `handle`, if transient and active.
    pub fn allocation_for(&self, handle: ResourceHandle) -> Option<TransientHeapAllocation> {
        self.transient_allocations
            .iter()
            .find(|a| a.resource == handle)
            .copied()
    }

    /// Returns the liveness interval of `handle`, if active.
    pub fn lifetime_of(&self, handle: ResourceHandle) -> Option<ResourceLifetime> {
        self.lifetimes.get(&handle).copied()
    }

    /// Verifies compiled invariants: unique passes, valid liveness bounds, and
    /// zero-overlap transient heap aliasing.
    pub fn verify_compiled_invariants(&self) -> Result<(), AtlasError> {
        let mut seen = HashSet::with_capacity(self.execution_order.len());
        for &pid in &self.execution_order {
            if !seen.insert(pid) {
                return Err(AtlasError::InvariantViolation(format!(
                    "duplicate pass {pid} in compiled execution order"
                )));
            }
        }
        let pass_count = self.execution_order.len();
        for (&res, lt) in &self.lifetimes {
            if lt.first_pass > lt.last_pass || lt.last_pass >= pass_count {
                return Err(AtlasError::InvariantViolation(format!(
                    "invalid lifetime [{}, {}] for {res} with {pass_count} passes",
                    lt.first_pass, lt.last_pass
                )));
            }
        }
        TransientHeapAliaser::verify_zero_overlap(&self.transient_allocations)?;
        Ok(())
    }

    /// Renders a Graphviz DOT representation of the compiled execution order
    /// and transient memory savings for debugging.
    pub fn format_dot_graph(&self) -> String {
        let mut out = String::from("digraph NirvanaRenderGraph {\n  rankdir=LR;\n");
        for (idx, &pid) in self.execution_order.iter().enumerate() {
            let name = self
                .pass_names
                .get(&pid)
                .map(String::as_str)
                .unwrap_or("unnamed");
            let bcount = self.barriers_for_pass(pid).len();
            out.push_str(&format!(
                "  p{} [label=\"#{idx}: {name}\\n({bcount} barriers)\"];\n",
                pid.raw()
            ));
        }
        for pair in self.execution_order.windows(2) {
            out.push_str(&format!("  p{} -> p{};\n", pair[0].raw(), pair[1].raw()));
        }
        out.push_str("}\n");
        out
    }
}

/// Per-resource tracking state during Vulkan barrier synthesis.
#[derive(Debug, Clone, Copy)]
struct ResourceSyncState {
    layout: ImageLayout,
    last_write_stage: PipelineStage,
    last_write_access: AccessFlags,
    pending_read_stages: PipelineStage,
    has_been_written: bool,
    has_pending_reads: bool,
}

/// Declarative Vulkan Render-Graph builder and compiler.
///
/// Compiles a set of render/compute/transfer passes and resources into a
/// topologically sorted, dead-pass-culled [`CompiledRenderGraph`] with greedy
/// transient VRAM heap aliasing and automatic [`PipelineBarrier`] insertion.
#[derive(Debug, Clone)]
pub struct RenderGraph {
    resources: Vec<ResourceDesc>,
    passes: Vec<RenderPassNode>,
    explicit_edges: Vec<(PassId, PassId)>,
    aliaser: TransientHeapAliaser,
}

impl RenderGraph {
    /// Creates an empty render graph with default transient heap settings.
    pub fn new() -> Self {
        Self {
            resources: Vec::new(),
            passes: Vec::new(),
            explicit_edges: Vec::new(),
            aliaser: TransientHeapAliaser::default(),
        }
    }

    /// Creates an empty render graph with a custom [`TransientHeapAliaser`].
    pub fn with_aliaser(aliaser: TransientHeapAliaser) -> Self {
        Self {
            resources: Vec::new(),
            passes: Vec::new(),
            explicit_edges: Vec::new(),
            aliaser,
        }
    }

    /// Registers a transient 2D image eligible for VRAM heap aliasing.
    pub fn create_transient_image(
        &mut self,
        name: impl Into<String>,
        width: u32,
        height: u32,
        format: AtlasPixelFormat,
    ) -> ResourceHandle {
        self.create_transient_image_full(name, width, height, 1, 1, 1, format)
    }

    /// Registers a transient 2D image with full mip/layer/MSAA parameters.
    #[allow(clippy::too_many_arguments)]
    pub fn create_transient_image_full(
        &mut self,
        name: impl Into<String>,
        width: u32,
        height: u32,
        mip_levels: u32,
        array_layers: u32,
        samples: u32,
        format: AtlasPixelFormat,
    ) -> ResourceHandle {
        let handle = ResourceHandle(self.resources.len() as u32);
        self.resources.push(ResourceDesc {
            handle,
            name: name.into(),
            kind: ResourceKind::Image {
                width,
                height,
                mip_levels,
                array_layers,
                samples,
                format,
            },
            persistence: ResourcePersistence::Transient,
            initial_layout: ImageLayout::Undefined,
            final_layout: None,
        });
        handle
    }

    /// Registers a transient GPU buffer eligible for VRAM heap aliasing.
    pub fn create_transient_buffer(
        &mut self,
        name: impl Into<String>,
        size_bytes: u64,
        usage_flags: u32,
    ) -> ResourceHandle {
        let handle = ResourceHandle(self.resources.len() as u32);
        self.resources.push(ResourceDesc {
            handle,
            name: name.into(),
            kind: ResourceKind::Buffer {
                size_bytes,
                usage_flags,
            },
            persistence: ResourcePersistence::Transient,
            initial_layout: ImageLayout::Undefined,
            final_layout: None,
        });
        handle
    }

    /// Imports an external persistent image (e.g. swapchain backbuffer or glyph atlas).
    pub fn import_image(
        &mut self,
        name: impl Into<String>,
        width: u32,
        height: u32,
        format: AtlasPixelFormat,
        initial_layout: ImageLayout,
        final_layout: Option<ImageLayout>,
    ) -> ResourceHandle {
        let handle = ResourceHandle(self.resources.len() as u32);
        self.resources.push(ResourceDesc {
            handle,
            name: name.into(),
            kind: ResourceKind::Image {
                width,
                height,
                mip_levels: 1,
                array_layers: 1,
                samples: 1,
                format,
            },
            persistence: ResourcePersistence::Imported,
            initial_layout,
            final_layout,
        });
        handle
    }

    /// Imports an external persistent buffer.
    pub fn import_buffer(
        &mut self,
        name: impl Into<String>,
        size_bytes: u64,
        usage_flags: u32,
    ) -> ResourceHandle {
        let handle = ResourceHandle(self.resources.len() as u32);
        self.resources.push(ResourceDesc {
            handle,
            name: name.into(),
            kind: ResourceKind::Buffer {
                size_bytes,
                usage_flags,
            },
            persistence: ResourcePersistence::Imported,
            initial_layout: ImageLayout::Undefined,
            final_layout: None,
        });
        handle
    }

    /// Marks an existing resource as exported with an optional final layout.
    pub fn mark_export(
        &mut self,
        handle: ResourceHandle,
        final_layout: Option<ImageLayout>,
    ) -> Result<(), AtlasError> {
        let desc = self
            .resources
            .get_mut(handle.raw() as usize)
            .ok_or(AtlasError::UnknownResource(handle))?;
        desc.persistence = ResourcePersistence::Exported;
        desc.final_layout = final_layout;
        Ok(())
    }

    /// Adds a pass to the graph using a builder closure and returns its [`PassId`].
    pub fn add_pass<F>(&mut self, name: impl Into<String>, queue: PassQueueType, build: F) -> PassId
    where
        F: FnOnce(RenderPassNode) -> RenderPassNode,
    {
        let id = PassId(self.passes.len() as u32);
        let node = build(RenderPassNode::new(id, name, queue));
        self.passes.push(node);
        id
    }

    /// Adds an explicit ordering edge `before -> after`.
    pub fn add_dependency(&mut self, before: PassId, after: PassId) -> Result<(), AtlasError> {
        if (before.raw() as usize) >= self.passes.len() {
            return Err(AtlasError::UnknownPass(before));
        }
        if (after.raw() as usize) >= self.passes.len() {
            return Err(AtlasError::UnknownPass(after));
        }
        self.explicit_edges.push((before, after));
        Ok(())
    }

    /// Compiles the render graph: validates handles, builds hazard DAG, detects
    /// cycles, culls dead passes, topologically sorts, computes liveness,
    /// aliases transient heaps, and inserts Vulkan [`PipelineBarrier`]s.
    pub fn compile(&self) -> Result<CompiledRenderGraph, AtlasError> {
        self.validate_handles()?;

        let pass_count = self.passes.len();
        let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); pass_count];
        let mut rev_adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); pass_count];

        // 1. Build dependency DAG from resource hazards (RAW, WAW, WAR).
        // Track last writer and readers since last write for each resource in submission order.
        let mut last_writer: HashMap<ResourceHandle, usize> = HashMap::new();
        let mut readers_since_write: HashMap<ResourceHandle, Vec<usize>> = HashMap::new();

        for (p_idx, pass) in self.passes.iter().enumerate() {
            // Reads depend on the latest writer (RAW).
            for r in &pass.reads {
                if let Some(&w_idx) = last_writer.get(&r.resource)
                    && w_idx != p_idx
                {
                    adj[w_idx].insert(p_idx);
                    rev_adj[p_idx].insert(w_idx);
                }
            }
            // Writes depend on the latest writer (WAW) and all readers since that write (WAR).
            for w in &pass.writes {
                if let Some(&w_idx) = last_writer.get(&w.resource)
                    && w_idx != p_idx
                {
                    adj[w_idx].insert(p_idx);
                    rev_adj[p_idx].insert(w_idx);
                }
                if let Some(readers) = readers_since_write.get(&w.resource) {
                    for &r_idx in readers {
                        if r_idx != p_idx {
                            adj[r_idx].insert(p_idx);
                            rev_adj[p_idx].insert(r_idx);
                        }
                    }
                }
            }
            // Update tracking state after recording edges for this pass.
            for r in &pass.reads {
                readers_since_write
                    .entry(r.resource)
                    .or_default()
                    .push(p_idx);
            }
            for w in &pass.writes {
                last_writer.insert(w.resource, p_idx);
                readers_since_write.remove(&w.resource);
            }
        }

        // Add explicit ordering edges.
        for &(before, after) in &self.explicit_edges {
            let u = before.raw() as usize;
            let v = after.raw() as usize;
            if u == v {
                return Err(AtlasError::GraphCycleDetected {
                    cycle_passes: vec![before],
                });
            }
            adj[u].insert(v);
            rev_adj[v].insert(u);
        }

        // 2. Cycle detection across the entire graph via Kahn's algorithm.
        let full_order = self.topological_sort_indices(&adj)?;
        let _ = full_order; // Verified acyclic!

        // 3. Dead-pass culling: reverse reachability from sinks / side effects / exports.
        let mut alive = vec![false; pass_count];
        let mut queue = VecDeque::new();
        for (idx, pass) in self.passes.iter().enumerate() {
            let writes_persistent = pass.writes.iter().any(|w| {
                self.resources
                    .get(w.resource.raw() as usize)
                    .is_some_and(|d| d.persistence != ResourcePersistence::Transient)
            });
            if pass.is_sink || pass.has_side_effects || writes_persistent {
                alive[idx] = true;
                queue.push_back(idx);
            }
        }
        while let Some(v) = queue.pop_front() {
            for &u in &rev_adj[v] {
                if !alive[u] {
                    alive[u] = true;
                    queue.push_back(u);
                }
            }
        }

        let mut culled_passes = Vec::new();
        for (idx, &is_alive) in alive.iter().enumerate() {
            if !is_alive {
                culled_passes.push(self.passes[idx].id);
            }
        }

        // 4. Deterministic topological sort restricted to alive passes.
        let mut live_adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); pass_count];
        let mut in_degree = vec![0usize; pass_count];
        for u in 0..pass_count {
            if !alive[u] {
                continue;
            }
            for &v in &adj[u] {
                if alive[v] {
                    live_adj[u].insert(v);
                    in_degree[v] += 1;
                }
            }
        }

        let mut ready: BTreeSet<usize> = BTreeSet::new();
        for (idx, &deg) in in_degree.iter().enumerate() {
            if alive[idx] && deg == 0 {
                ready.insert(idx);
            }
        }

        let mut execution_indices = Vec::with_capacity(pass_count);
        while let Some(u) = ready.pop_first() {
            execution_indices.push(u);
            for &v in &live_adj[u] {
                in_degree[v] -= 1;
                if in_degree[v] == 0 {
                    ready.insert(v);
                }
            }
        }

        let execution_order: Vec<PassId> = execution_indices
            .iter()
            .map(|&idx| self.passes[idx].id)
            .collect();

        // 5. Compute resource liveness intervals `[first_pass, last_pass]`.
        let mut lifetimes: HashMap<ResourceHandle, ResourceLifetime> = HashMap::new();
        for (exec_idx, &p_idx) in execution_indices.iter().enumerate() {
            let pass = &self.passes[p_idx];
            for usage in pass.reads.iter().chain(pass.writes.iter()) {
                let desc = &self.resources[usage.resource.raw() as usize];
                lifetimes
                    .entry(usage.resource)
                    .and_modify(|lt| {
                        lt.first_pass = lt.first_pass.min(exec_idx);
                        lt.last_pass = lt.last_pass.max(exec_idx);
                    })
                    .or_insert(ResourceLifetime {
                        resource: usage.resource,
                        first_pass: exec_idx,
                        last_pass: exec_idx,
                        size_bytes: desc.kind.byte_size(),
                        alignment: desc.kind.alignment(),
                        is_transient: desc.persistence == ResourcePersistence::Transient,
                    });
            }
        }

        // 6. Transient VRAM heap aliasing.
        let lifetime_list: Vec<ResourceLifetime> = lifetimes.values().copied().collect();
        let aliasing = self.aliaser.alias_lifetimes(&lifetime_list)?;

        // 7. Automatic Vulkan PipelineBarrier generation (hazards, layouts, and aliasing).
        let (barrier_batches, final_barriers) =
            self.generate_barriers(&execution_indices, &aliasing.allocations);

        let mut pass_names = HashMap::with_capacity(self.passes.len());
        for p in &self.passes {
            pass_names.insert(p.id, p.name.clone());
        }

        let compiled = CompiledRenderGraph {
            execution_order,
            culled_passes,
            pass_names,
            lifetimes,
            transient_allocations: aliasing.allocations,
            heap_sizes: aliasing.heap_sizes,
            total_heap_bytes: aliasing.total_aliased_bytes,
            unaliased_transient_bytes: aliasing.total_unaliased_bytes,
            barrier_batches,
            final_barriers,
        };
        compiled.verify_compiled_invariants()?;
        Ok(compiled)
    }

    fn validate_handles(&self) -> Result<(), AtlasError> {
        let res_len = self.resources.len();
        for pass in &self.passes {
            for u in pass.reads.iter().chain(pass.writes.iter()) {
                if (u.resource.raw() as usize) >= res_len {
                    return Err(AtlasError::UnknownResource(u.resource));
                }
            }
        }
        Ok(())
    }

    fn topological_sort_indices(&self, adj: &[BTreeSet<usize>]) -> Result<Vec<usize>, AtlasError> {
        let n = adj.len();
        let mut in_deg = vec![0usize; n];
        for edges in adj {
            for &v in edges {
                in_deg[v] += 1;
            }
        }
        let mut ready: BTreeSet<usize> = BTreeSet::new();
        for (i, &d) in in_deg.iter().enumerate() {
            if d == 0 {
                ready.insert(i);
            }
        }
        let mut order = Vec::with_capacity(n);
        while let Some(u) = ready.pop_first() {
            order.push(u);
            for &v in &adj[u] {
                in_deg[v] -= 1;
                if in_deg[v] == 0 {
                    ready.insert(v);
                }
            }
        }
        if order.len() != n {
            let cycle_passes: Vec<PassId> = in_deg
                .iter()
                .enumerate()
                .filter_map(|(i, &d)| if d > 0 { Some(self.passes[i].id) } else { None })
                .collect();
            return Err(AtlasError::GraphCycleDetected { cycle_passes });
        }
        Ok(order)
    }

    /// Synthesizes Vulkan [`PipelineBarrier`]s across `execution_indices`,
    /// including RAW/WAW/WAR barriers, image layout transitions, transient
    /// heap aliasing barriers, and final exit layout transitions.
    fn generate_barriers(
        &self,
        execution_indices: &[usize],
        transient_allocs: &[TransientHeapAllocation],
    ) -> (Vec<PassBarrierBatch>, Vec<PipelineBarrier>) {
        let mut sync_state: HashMap<ResourceHandle, ResourceSyncState> =
            HashMap::with_capacity(self.resources.len());
        for desc in &self.resources {
            sync_state.insert(
                desc.handle,
                ResourceSyncState {
                    layout: desc.initial_layout,
                    last_write_stage: PipelineStage::TOP_OF_PIPE,
                    last_write_access: AccessFlags::NONE,
                    pending_read_stages: PipelineStage::TOP_OF_PIPE,
                    has_been_written: false,
                    has_pending_reads: false,
                },
            );
        }

        // Index transient allocations by resource handle for aliasing barrier checks.
        let alloc_by_res: HashMap<ResourceHandle, TransientHeapAllocation> = transient_allocs
            .iter()
            .map(|&a| (a.resource, a))
            .collect();

        // Track previously finished transient allocations per heap so we emit an
        // aliasing barrier whenever a new resource begins reusing their memory.
        let mut retired_allocs: Vec<TransientHeapAllocation> = Vec::new();
        let mut batches = Vec::with_capacity(execution_indices.len());

        for (exec_idx, &p_idx) in execution_indices.iter().enumerate() {
            let pass = &self.passes[p_idx];
            let mut pre_barriers = Vec::new();

            // First retire any transient allocations whose lifetime ended before `exec_idx`.
            for &alloc in transient_allocs {
                if alloc.last_pass + 1 == exec_idx {
                    retired_allocs.push(alloc);
                }
            }

            // Emit aliasing barriers for transient resources starting at `exec_idx`
            // that overlap byte ranges of previously retired allocations on the same heap.
            let mut aliased_started: HashSet<ResourceHandle> = HashSet::new();
            for usage in pass.reads.iter().chain(pass.writes.iter()) {
                if let Some(&alloc) = alloc_by_res.get(&usage.resource)
                    && alloc.first_pass == exec_idx
                    && aliased_started.insert(usage.resource)
                {
                    let mut prev_stages = PipelineStage(0);
                    let mut prev_access = AccessFlags::NONE;
                    for prev in &retired_allocs {
                        if prev.heap_id == alloc.heap_id
                            && prev.byte_range_overlaps(&alloc)
                            && let Some(prev_st) = sync_state.get(&prev.resource)
                        {
                            if prev_st.has_been_written {
                                prev_stages |= prev_st.last_write_stage;
                                prev_access |= prev_st.last_write_access;
                            }
                            if prev_st.has_pending_reads {
                                prev_stages |= prev_st.pending_read_stages;
                            }
                        }
                    }
                    if !prev_stages.is_empty() {
                        pre_barriers.push(PipelineBarrier {
                            resource: usage.resource,
                            src_stage: prev_stages,
                            dst_stage: usage.stage,
                            src_access: prev_access,
                            dst_access: usage.access,
                            old_layout: ImageLayout::Undefined,
                            new_layout: usage.layout,
                            is_aliasing_barrier: true,
                        });
                        if let Some(st) = sync_state.get_mut(&usage.resource) {
                            st.layout = usage.layout;
                        }
                    }
                }
            }

            // Process all resource usages (reads then writes) for layout & hazard barriers.
            for usage in pass.reads.iter().chain(pass.writes.iter()) {
                let desc = &self.resources[usage.resource.raw() as usize];
                let is_image = desc.kind.is_image();
                let state = sync_state
                    .get_mut(&usage.resource)
                    .expect("all resources initialized in sync_state");

                let old_layout = if is_image {
                    if usage.clears_contents {
                        ImageLayout::Undefined
                    } else {
                        state.layout
                    }
                } else {
                    ImageLayout::Undefined
                };
                let new_layout = if is_image {
                    usage.layout
                } else {
                    ImageLayout::Undefined
                };
                let layout_changed = is_image && state.layout != new_layout;

                if usage.is_write {
                    // WAW / WAR / layout transition into write.
                    let needs_barrier =
                        state.has_been_written || state.has_pending_reads || layout_changed;
                    if needs_barrier {
                        let mut src_stage = PipelineStage(0);
                        let mut src_access = AccessFlags::NONE;
                        if state.has_been_written {
                            src_stage |= state.last_write_stage;
                            src_access |= state.last_write_access;
                        }
                        if state.has_pending_reads {
                            src_stage |= state.pending_read_stages;
                        }
                        if src_stage.is_empty() {
                            src_stage = PipelineStage::TOP_OF_PIPE;
                        }
                        pre_barriers.push(PipelineBarrier {
                            resource: usage.resource,
                            src_stage,
                            dst_stage: usage.stage,
                            src_access,
                            dst_access: usage.access,
                            old_layout,
                            new_layout,
                            is_aliasing_barrier: false,
                        });
                    }
                    state.layout = new_layout;
                    state.last_write_stage = usage.stage;
                    state.last_write_access = usage.access;
                    state.has_been_written = true;
                    state.has_pending_reads = false;
                    state.pending_read_stages = PipelineStage::TOP_OF_PIPE;
                } else {
                    // RAW or layout transition into read.
                    let needs_barrier = state.has_been_written || layout_changed;
                    if needs_barrier {
                        let src_stage = if state.has_been_written {
                            state.last_write_stage
                        } else {
                            PipelineStage::TOP_OF_PIPE
                        };
                        let src_access = if state.has_been_written {
                            state.last_write_access
                        } else {
                            AccessFlags::NONE
                        };
                        pre_barriers.push(PipelineBarrier {
                            resource: usage.resource,
                            src_stage,
                            dst_stage: usage.stage,
                            src_access,
                            dst_access: usage.access,
                            old_layout,
                            new_layout,
                            is_aliasing_barrier: false,
                        });
                        // After flushing write to read, subsequent reads don't need to re-flush the same write.
                        state.has_been_written = false;
                        state.last_write_access = AccessFlags::NONE;
                    }
                    state.layout = new_layout;
                    if state.has_pending_reads {
                        state.pending_read_stages |= usage.stage;
                    } else {
                        state.pending_read_stages = usage.stage;
                        state.has_pending_reads = true;
                    }
                }
            }

            batches.push(PassBarrierBatch {
                pass_index: exec_idx,
                pass_id: pass.id,
                pre_barriers,
            });
        }

        // Emit final layout transitions (e.g. swapchain -> PresentSrcKhr).
        let mut final_barriers = Vec::new();
        for desc in &self.resources {
            if let Some(target_layout) = desc.final_layout
                && desc.kind.is_image()
                && let Some(state) = sync_state.get(&desc.handle)
                && state.layout != target_layout
            {
                let src_stage = if state.has_been_written {
                    state.last_write_stage
                } else if state.has_pending_reads {
                    state.pending_read_stages
                } else {
                    PipelineStage::TOP_OF_PIPE
                };
                let src_access = if state.has_been_written {
                    state.last_write_access
                } else {
                    AccessFlags::NONE
                };
                final_barriers.push(PipelineBarrier {
                    resource: desc.handle,
                    src_stage,
                    dst_stage: PipelineStage::BOTTOM_OF_PIPE,
                    src_access,
                    dst_access: AccessFlags::NONE,
                    old_layout: state.layout,
                    new_layout: target_layout,
                    is_aliasing_barrier: false,
                });
            }
        }

        (batches, final_barriers)
    }
}

impl Default for RenderGraph {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Section 7: Subpixel LCD Filter, Emoji Resampler & Frame Orchestrator
// ============================================================================

/// 5-tap FIR intra-pixel LCD subpixel filter (FreeType default weights) that
/// eliminates color fringing when converting 3× horizontally oversampled alpha
/// coverage bitmaps into `LcdRgb8` (4-byte RGBA8) atlas texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LcdSubpixelFilter {
    /// 5 integer weights summing to 256 (default: `[0x08, 0x4D, 0x56, 0x4D, 0x08]`).
    pub weights: [u32; 5],
}

impl Default for LcdSubpixelFilter {
    fn default() -> Self {
        Self {
            weights: [8, 77, 86, 77, 8],
        }
    }
}

impl LcdSubpixelFilter {
    /// Filters a `3 * width × height` horizontally oversampled 8-bit coverage
    /// bitmap into a tightly-packed `width × height` RGBA8 (`LcdRgb8`) buffer
    /// where `R, G, B` store filtered subpixel coverage and `A = max(R, G, B)`.
    pub fn filter_oversampled_3x(
        &self,
        oversampled: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, AtlasError> {
        if width == 0 || height == 0 {
            return Err(AtlasError::InvalidDimensions { width, height });
        }
        let sub_w = (width as usize) * 3;
        let expected = sub_w * (height as usize);
        if oversampled.len() != expected {
            return Err(AtlasError::PixelBufferSizeMismatch {
                expected,
                actual: oversampled.len(),
            });
        }

        let weight_sum: u32 = self.weights.iter().sum::<u32>().max(1);
        let mut out = vec![0u8; (width as usize) * (height as usize) * 4];

        for y in 0..(height as usize) {
            let src_row = &oversampled[y * sub_w..(y + 1) * sub_w];
            for x in 0..(width as usize) {
                let mut rgb = [0u8; 3];
                for (ch, slot) in rgb.iter_mut().enumerate() {
                    let center = (x * 3 + ch) as isize;
                    let mut acc = 0u32;
                    for (tap, &w) in self.weights.iter().enumerate() {
                        let idx = center + (tap as isize) - 2;
                        if idx >= 0 && (idx as usize) < sub_w {
                            acc += (src_row[idx as usize] as u32) * w;
                        }
                    }
                    *slot = ((acc + weight_sum / 2) / weight_sum).min(255) as u8;
                }
                let dst = (y * (width as usize) + x) * 4;
                out[dst] = rgb[0];
                out[dst + 1] = rgb[1];
                out[dst + 2] = rgb[2];
                out[dst + 3] = rgb[0].max(rgb[1]).max(rgb[2]);
            }
        }
        Ok(out)
    }
}

/// Premultiplication and area-box downsampling helpers for RGBA8 color emoji bitmaps.
pub struct EmojiBitmapProcessor;

impl EmojiBitmapProcessor {
    /// Converts straight-alpha RGBA8 pixels to premultiplied-alpha RGBA8 in place.
    pub fn premultiply_rgba8_in_place(pixels: &mut [u8]) {
        for px in pixels.as_chunks_mut::<4>().0 {
            let a = px[3] as u32;
            px[0] = (((px[0] as u32) * a + 127) / 255) as u8;
            px[1] = (((px[1] as u32) * a + 127) / 255) as u8;
            px[2] = (((px[2] as u32) * a + 127) / 255) as u8;
        }
    }

    /// Downsamples an RGBA8 bitmap from `(src_w, src_h)` to `(dst_w, dst_h)` using
    /// area-weighted box filtering for crisp high-DPI emoji atlas insertion.
    pub fn downsample_rgba8(
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<Vec<u8>, AtlasError> {
        if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
            return Err(AtlasError::InvalidDimensions {
                width: dst_w,
                height: dst_h,
            });
        }
        let expected = (src_w as usize) * (src_h as usize) * 4;
        if src.len() != expected {
            return Err(AtlasError::PixelBufferSizeMismatch {
                expected,
                actual: src.len(),
            });
        }

        let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
        let scale_x = (src_w as f32) / (dst_w as f32);
        let scale_y = (src_h as f32) / (dst_h as f32);

        for dy in 0..dst_h {
            let y0 = ((dy as f32) * scale_y).floor() as u32;
            let y1 = (((dy + 1) as f32) * scale_y)
                .ceil()
                .min(src_h as f32) as u32;
            let y1 = y1.max(y0 + 1).min(src_h);

            for dx in 0..dst_w {
                let x0 = ((dx as f32) * scale_x).floor() as u32;
                let x1 = (((dx + 1) as f32) * scale_x)
                    .ceil()
                    .min(src_w as f32) as u32;
                let x1 = x1.max(x0 + 1).min(src_w);

                let mut sum = [0u64; 4];
                let mut count = 0u64;
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let off = ((sy as usize) * (src_w as usize) + (sx as usize)) * 4;
                        sum[0] += src[off] as u64;
                        sum[1] += src[off + 1] as u64;
                        sum[2] += src[off + 2] as u64;
                        sum[3] += src[off + 3] as u64;
                        count += 1;
                    }
                }
                let count = count.max(1);
                let dst_off = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
                dst[dst_off] = ((sum[0] + count / 2) / count).min(255) as u8;
                dst[dst_off + 1] = ((sum[1] + count / 2) / count).min(255) as u8;
                dst[dst_off + 2] = ((sum[2] + count / 2) / count).min(255) as u8;
                dst[dst_off + 3] = ((sum[3] + count / 2) / count).min(255) as u8;
            }
        }
        Ok(dst)
    }
}

/// High-level frame orchestrator combining [`GpuGlyphCache`], a general RGBA8
/// icon/image [`MultiPageAtlasManager`], and standard frame [`RenderGraph`]
/// construction.
#[derive(Debug, Clone)]
pub struct GpuAtlasFrameOrchestrator {
    /// Dedicated 4-pool glyph cache.
    pub glyph_cache: GpuGlyphCache,
    /// General RGBA8 texture atlas for icons, borders, and small sprites.
    pub image_atlas: MultiPageAtlasManager,
    current_frame: FrameIndex,
}

impl GpuAtlasFrameOrchestrator {
    /// Creates a new frame orchestrator with default glyph and image atlas budgets.
    pub fn new(
        glyph_config: GlyphCacheConfig,
        image_atlas_config: AtlasManagerConfig,
    ) -> Result<Self, AtlasError> {
        Ok(Self {
            glyph_cache: GpuGlyphCache::new(glyph_config)?,
            image_atlas: MultiPageAtlasManager::new(image_atlas_config)?,
            current_frame: FrameIndex(0),
        })
    }

    /// Begins a new frame across both the glyph cache and image atlas.
    pub fn begin_frame(&mut self, frame: FrameIndex) {
        self.current_frame = frame;
        self.glyph_cache.begin_frame(frame);
        self.image_atlas.begin_frame(frame);
    }

    /// Returns the current frame index.
    #[inline]
    pub const fn current_frame(&self) -> FrameIndex {
        self.current_frame
    }

    /// Builds and compiles a standard Nirvana browser frame render graph:
    ///
    /// `AtlasUpload (Transfer)` → `ScenePass (Graphics, Color+Depth)` →
    /// `BackdropBlurH (Compute)` → `BackdropBlurV (Compute)` →
    /// `CompositeAndText (Graphics -> Swapchain PresentSrcKhr)`.
    pub fn build_standard_frame_graph(
        viewport_width: u32,
        viewport_height: u32,
        has_atlas_uploads: bool,
    ) -> Result<CompiledRenderGraph, AtlasError> {
        let mut graph = RenderGraph::new();

        let glyph_atlas = graph.import_image(
            "glyph_atlas",
            2048,
            2048,
            AtlasPixelFormat::Alpha8,
            ImageLayout::ShaderReadOnlyOptimal,
            Some(ImageLayout::ShaderReadOnlyOptimal),
        );
        let swapchain = graph.import_image(
            "swapchain_backbuffer",
            viewport_width,
            viewport_height,
            AtlasPixelFormat::ColorRgba8,
            ImageLayout::Undefined,
            Some(ImageLayout::PresentSrcKhr),
        );

        let scene_color = graph.create_transient_image(
            "scene_color",
            viewport_width,
            viewport_height,
            AtlasPixelFormat::ColorRgba8,
        );
        let scene_depth = graph.create_transient_image(
            "scene_depth",
            viewport_width,
            viewport_height,
            AtlasPixelFormat::Depth24Stencil8,
        );
        let blur_temp = graph.create_transient_image(
            "backdrop_blur_temp",
            (viewport_width / 2).max(1),
            (viewport_height / 2).max(1),
            AtlasPixelFormat::ColorRgba8,
        );
        let blur_final = graph.create_transient_image(
            "backdrop_blur_final",
            (viewport_width / 2).max(1),
            (viewport_height / 2).max(1),
            AtlasPixelFormat::ColorRgba8,
        );

        if has_atlas_uploads {
            graph.add_pass("atlas_upload", PassQueueType::Transfer, |p| {
                p.write_image(
                    glyph_atlas,
                    ImageLayout::TransferDstOptimal,
                    PipelineStage::TRANSFER,
                    AccessFlags::TRANSFER_WRITE,
                    false,
                )
            });
        }

        graph.add_pass("scene_geometry", PassQueueType::Graphics, |p| {
            p.write_image(
                scene_color,
                ImageLayout::ColorAttachmentOptimal,
                PipelineStage::COLOR_ATTACHMENT_OUTPUT,
                AccessFlags::COLOR_ATTACHMENT_WRITE,
                true,
            )
            .write_image(
                scene_depth,
                ImageLayout::DepthStencilAttachmentOptimal,
                PipelineStage::EARLY_FRAGMENT_TESTS | PipelineStage::LATE_FRAGMENT_TESTS,
                AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
                true,
            )
        });

        graph.add_pass("backdrop_blur_h", PassQueueType::Compute, |p| {
            p.read_image(
                scene_color,
                ImageLayout::ShaderReadOnlyOptimal,
                PipelineStage::COMPUTE_SHADER,
                AccessFlags::SHADER_READ,
            )
            .write_image(
                blur_temp,
                ImageLayout::General,
                PipelineStage::COMPUTE_SHADER,
                AccessFlags::SHADER_WRITE,
                true,
            )
        });

        graph.add_pass("backdrop_blur_v", PassQueueType::Compute, |p| {
            p.read_image(
                blur_temp,
                ImageLayout::ShaderReadOnlyOptimal,
                PipelineStage::COMPUTE_SHADER,
                AccessFlags::SHADER_READ,
            )
            .write_image(
                blur_final,
                ImageLayout::General,
                PipelineStage::COMPUTE_SHADER,
                AccessFlags::SHADER_WRITE,
                true,
            )
        });

        graph.add_pass("composite_and_text", PassQueueType::Graphics, |p| {
            p.read_image(
                scene_color,
                ImageLayout::ShaderReadOnlyOptimal,
                PipelineStage::FRAGMENT_SHADER,
                AccessFlags::SHADER_READ,
            )
            .read_image(
                blur_final,
                ImageLayout::ShaderReadOnlyOptimal,
                PipelineStage::FRAGMENT_SHADER,
                AccessFlags::SHADER_READ,
            )
            .read_image(
                glyph_atlas,
                ImageLayout::ShaderReadOnlyOptimal,
                PipelineStage::FRAGMENT_SHADER,
                AccessFlags::SHADER_READ,
            )
            .write_image(
                swapchain,
                ImageLayout::ColorAttachmentOptimal,
                PipelineStage::COLOR_ATTACHMENT_OUTPUT,
                AccessFlags::COLOR_ATTACHMENT_WRITE,
                true,
            )
            .as_sink()
        });

        graph.compile()
    }
}
