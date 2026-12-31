//! GPU Tile Compositor, Backdrop Blur Cache, Compositor-Thread Animator,
//! Tile Upload Scheduler, and VSync Frame Pacer (`#![forbid(unsafe_code)]`).
//!
//! Subsystems implemented in this module:
//! - **S-02 / M-04**: [`TileGrid`] & [`TileCache`] — 256×256px tile grid with
//!   damage-rect invalidation, viewport visible-tile + prefetch-ring discovery,
//!   solid-color/RLE tile compression, and strict LRU byte-budget eviction.
//! - **S-03**: [`BackdropBlurCache`] — downsampled backdrop blur cache keyed by
//!   `(layer_id, rect, radius_q8, content_epoch)` to eliminate CPU readback on
//!   scroll frames.
//! - **S-13**: [`CompositorAnimator`] — compositor-thread-only evaluation of
//!   `transform`, `opacity`, and `filter` keyframe animations with `cubic-bezier`,
//!   `linear`, and `steps` easing at arbitrary `vsync_ms`.
//! - **S-14**: [`TileUploadScheduler`] — priority queue that schedules visible
//!   tiles before prefetch-ring tiles within a strict per-frame upload byte budget.
//! - **S-15**: [`FramePacer`] — 60/90/120Hz VSync cadence tracker, frame deadline
//!   prediction, adaptive prefetch backpressure, and jank/dropped-frame counters.
#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap, VecDeque};
use std::f32::consts::PI;
use std::fmt;

// ─────────────────────────────────────────────────────────────────────────────
// 1. Core Constants, Identifiers, Geometry & Damage Tracking
// ─────────────────────────────────────────────────────────────────────────────

/// Width and height of a square compositor tile in pixels (S-02).
pub const TILE_SIZE: u32 = 256;

/// Total number of pixels in one full 256×256 tile.
pub const TILE_PIXEL_COUNT: usize = (TILE_SIZE as usize) * (TILE_SIZE as usize);

/// Uncompressed RGBA8 byte size of one full 256×256 tile (256 KiB).
pub const TILE_BYTE_SIZE: usize = TILE_PIXEL_COUNT * 4;

/// Default maximum number of damage rectangles coalesced before collapsing
/// to a single bounding rectangle.
pub const DEFAULT_MAX_DAMAGE_RECTS: usize = 32;

/// Unique identifier for a composited layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LayerId(pub u64);

impl LayerId {
    /// Root document layer identifier.
    pub const ROOT: Self = Self(0);

    /// Returns the raw numeric identifier.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for LayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Layer({})", self.0)
    }
}

/// Monotonically increasing content revision for a layer or tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ContentEpoch(pub u64);

impl ContentEpoch {
    /// Initial epoch before any paint.
    pub const ZERO: Self = Self(0);

    /// Returns the next sequential epoch.
    #[inline]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// Returns the raw epoch counter.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Logical tile coordinate `(layer_id, col, row)` in 256×256 tile space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TileCoord {
    pub layer_id: LayerId,
    pub col: i32,
    pub row: i32,
}

impl TileCoord {
    /// Creates a new tile coordinate.
    #[inline]
    pub const fn new(layer_id: LayerId, col: i32, row: i32) -> Self {
        Self { layer_id, col, row }
    }

    /// Maps a pixel coordinate `(px, py)` to its enclosing tile coordinate.
    #[inline]
    pub const fn from_pixel(layer_id: LayerId, px: i32, py: i32) -> Self {
        let size = TILE_SIZE as i32;
        Self {
            layer_id,
            col: px.div_euclid(size),
            row: py.div_euclid(size),
        }
    }

    /// Returns the pixel-space rectangle covered by this tile.
    #[inline]
    pub const fn to_pixel_rect(self) -> TileRect {
        let size = TILE_SIZE as i32;
        TileRect {
            x: self.col.saturating_mul(size),
            y: self.row.saturating_mul(size),
            width: TILE_SIZE,
            height: TILE_SIZE,
        }
    }

    /// Returns the pixel-space rectangle clipped to a layer's bounds `(layer_w, layer_h)`.
    #[inline]
    pub fn to_clipped_pixel_rect(self, layer_w: u32, layer_h: u32) -> TileRect {
        let bounds = TileRect::new(0, 0, layer_w, layer_h);
        self.to_pixel_rect().intersect(&bounds)
    }

    /// Returns the squared Euclidean distance in tile units to another coordinate.
    #[inline]
    pub const fn distance_sq(self, other: Self) -> u64 {
        let dx = (self.col as i64) - (other.col as i64);
        let dy = (self.row as i64) - (other.row as i64);
        (dx * dx + dy * dy) as u64
    }

    /// Returns the Manhattan distance in tile units to another coordinate.
    #[inline]
    pub const fn manhattan_distance(self, other: Self) -> u32 {
        self.col.abs_diff(other.col) + self.row.abs_diff(other.row)
    }
}

/// Axis-aligned integer pixel rectangle `[x, x + width) × [y, y + height)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TileRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl TileRect {
    /// Empty rectangle at the origin.
    pub const EMPTY: Self = Self {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };

    /// Constructs a rectangle from origin and dimensions.
    #[inline]
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Constructs a rectangle from inclusive-exclusive corner coordinates.
    #[inline]
    pub const fn from_xyxy(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        if x1 <= x0 || y1 <= y0 {
            return Self::EMPTY;
        }
        Self {
            x: x0,
            y: y0,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        }
    }

    /// Exclusive right edge in pixels (clamped to `i32::MAX` on overflow).
    #[inline]
    pub const fn right(self) -> i32 {
        self.x.saturating_add_unsigned(self.width)
    }

    /// Exclusive bottom edge in pixels (clamped to `i32::MAX` on overflow).
    #[inline]
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add_unsigned(self.height)
    }

    /// Returns `true` if the rectangle has zero area.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Total pixel area as `u64`.
    #[inline]
    pub const fn area(self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Center point in floating-point pixel coordinates.
    #[inline]
    pub fn center(self) -> (f32, f32) {
        (
            self.x as f32 + (self.width as f32) * 0.5,
            self.y as f32 + (self.height as f32) * 0.5,
        )
    }

    /// Returns `true` if `(px, py)` lies inside `[x, right) × [y, bottom)`.
    #[inline]
    pub const fn contains_point(self, px: i32, py: i32) -> bool {
        !self.is_empty() && px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    /// Returns `true` if `self` and `other` share at least one pixel.
    #[inline]
    pub const fn intersects(self, other: &Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    /// Returns the intersection of `self` and `other`, or [`TileRect::EMPTY`].
    #[inline]
    pub fn intersect(self, other: &Self) -> Self {
        if !self.intersects(other) {
            return Self::EMPTY;
        }
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        Self::from_xyxy(x0, y0, x1, y1)
    }

    /// Returns the smallest bounding rectangle covering both `self` and `other`.
    #[inline]
    pub fn union(self, other: &Self) -> Self {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::from_xyxy(x0, y0, x1, y1)
    }

    /// Expands all four sides outward by `pad` pixels.
    #[inline]
    pub fn expand(self, pad: i32) -> Self {
        if self.is_empty() {
            return Self::EMPTY;
        }
        let x0 = self.x.saturating_sub(pad);
        let y0 = self.y.saturating_sub(pad);
        let x1 = self.right().saturating_add(pad);
        let y1 = self.bottom().saturating_add(pad);
        Self::from_xyxy(x0, y0, x1, y1)
    }

    /// Translates the rectangle by `(dx, dy)`.
    #[inline]
    pub const fn translate(self, dx: i32, dy: i32) -> Self {
        Self {
            x: self.x.saturating_add(dx),
            y: self.y.saturating_add(dy),
            width: self.width,
            height: self.height,
        }
    }

    /// Computes the inclusive tile coordinate range covered by this rectangle.
    pub fn to_tile_range(self) -> TileRange {
        if self.is_empty() {
            return TileRange::EMPTY;
        }
        let size = TILE_SIZE as i32;
        let col_min = self.x.div_euclid(size);
        let row_min = self.y.div_euclid(size);
        let col_max = (self.right() - 1).div_euclid(size);
        let row_max = (self.bottom() - 1).div_euclid(size);
        TileRange {
            col_min,
            col_max,
            row_min,
            row_max,
        }
    }
}

/// Inclusive range of tile indices `[col_min..=col_max] × [row_min..=row_max]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileRange {
    pub col_min: i32,
    pub col_max: i32,
    pub row_min: i32,
    pub row_max: i32,
}

impl TileRange {
    /// Empty tile range.
    pub const EMPTY: Self = Self {
        col_min: 1,
        col_max: 0,
        row_min: 1,
        row_max: 0,
    };

    /// Returns `true` if no tiles are covered.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.col_max < self.col_min || self.row_max < self.row_min
    }

    /// Expands the range by `ring` tiles in all directions.
    #[inline]
    pub const fn expand(self, ring: i32) -> Self {
        if self.is_empty() {
            return Self::EMPTY;
        }
        Self {
            col_min: self.col_min.saturating_sub(ring),
            col_max: self.col_max.saturating_add(ring),
            row_min: self.row_min.saturating_sub(ring),
            row_max: self.row_max.saturating_add(ring),
        }
    }

    /// Clamps this tile range to valid tiles for a layer of `(layer_w, layer_h)` pixels.
    pub fn clamp_to_layer(self, layer_w: u32, layer_h: u32) -> Self {
        if self.is_empty() || layer_w == 0 || layer_h == 0 {
            return Self::EMPTY;
        }
        let max_col = ((layer_w - 1) / TILE_SIZE) as i32;
        let max_row = ((layer_h - 1) / TILE_SIZE) as i32;
        let clamped = Self {
            col_min: self.col_min.max(0),
            col_max: self.col_max.min(max_col),
            row_min: self.row_min.max(0),
            row_max: self.row_max.min(max_row),
        };
        if clamped.is_empty() {
            Self::EMPTY
        } else {
            clamped
        }
    }

    /// Returns `true` if `(col, row)` is inside the range.
    #[inline]
    pub const fn contains(self, col: i32, row: i32) -> bool {
        !self.is_empty()
            && col >= self.col_min
            && col <= self.col_max
            && row >= self.row_min
            && row <= self.row_max
    }

    /// Total number of tiles in the range.
    #[inline]
    pub fn tile_count(self) -> usize {
        if self.is_empty() {
            return 0;
        }
        let cols = (self.col_max - self.col_min + 1) as usize;
        let rows = (self.row_max - self.row_min + 1) as usize;
        cols.saturating_mul(rows)
    }

    /// Iterates over all [`TileCoord`]s in row-major order.
    pub fn iter_coords(self, layer_id: LayerId) -> TileRangeIter {
        TileRangeIter {
            layer_id,
            range: self,
            col: self.col_min,
            row: self.row_min,
        }
    }
}

/// Row-major iterator over a [`TileRange`].
pub struct TileRangeIter {
    layer_id: LayerId,
    range: TileRange,
    col: i32,
    row: i32,
}

impl Iterator for TileRangeIter {
    type Item = TileCoord;

    fn next(&mut self) -> Option<Self::Item> {
        if self.range.is_empty() || self.row > self.range.row_max {
            return None;
        }
        let coord = TileCoord::new(self.layer_id, self.col, self.row);
        if self.col < self.range.col_max {
            self.col += 1;
        } else {
            self.col = self.range.col_min;
            self.row += 1;
        }
        Some(coord)
    }
}

/// Coalescing damage-rectangle tracker for a layer or surface.
#[derive(Debug, Clone)]
pub struct DamageTracker {
    rects: Vec<TileRect>,
    bounding: TileRect,
    max_rects: usize,
}

impl DamageTracker {
    /// Creates a new tracker with the given coalescing cap.
    pub fn new(max_rects: usize) -> Self {
        Self {
            rects: Vec::new(),
            bounding: TileRect::EMPTY,
            max_rects: max_rects.max(1),
        }
    }

    /// Records a dirty rectangle, coalescing overlaps or collapsing to the
    /// bounding union if `max_rects` would be exceeded.
    pub fn add_damage(&mut self, rect: TileRect) {
        if rect.is_empty() {
            return;
        }
        self.bounding = self.bounding.union(&rect);

        // Merge with an existing overlapping or contained rectangle if possible.
        for existing in &mut self.rects {
            if existing.intersects(&rect) {
                *existing = existing.union(&rect);
                self.coalesce_pass();
                return;
            }
        }

        if self.rects.len() >= self.max_rects {
            self.rects.clear();
            self.rects.push(self.bounding);
        } else {
            self.rects.push(rect);
        }
    }

    fn coalesce_pass(&mut self) {
        let mut merged = true;
        while merged {
            merged = false;
            let len = self.rects.len();
            'outer: for i in 0..len {
                for j in (i + 1)..len {
                    if self.rects[i].intersects(&self.rects[j]) {
                        let u = self.rects[i].union(&self.rects[j]);
                        self.rects[i] = u;
                        self.rects.swap_remove(j);
                        merged = true;
                        break 'outer;
                    }
                }
            }
        }
    }

    /// Returns `true` if no damage has been recorded.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Returns the slice of coalesced damage rectangles.
    #[inline]
    pub fn rects(&self) -> &[TileRect] {
        &self.rects
    }

    /// Returns the overall bounding rectangle of all recorded damage.
    #[inline]
    pub const fn bounding_rect(&self) -> TileRect {
        self.bounding
    }

    /// Returns `true` if any recorded damage rectangle intersects `rect`.
    pub fn intersects_rect(&self, rect: &TileRect) -> bool {
        if self.bounding.is_empty() || !self.bounding.intersects(rect) {
            return false;
        }
        self.rects.iter().any(|r| r.intersects(rect))
    }

    /// Clears all recorded damage.
    pub fn clear(&mut self) {
        self.rects.clear();
        self.bounding = TileRect::EMPTY;
    }

    /// Consumes and returns all coalesced damage rectangles, resetting the tracker.
    pub fn take_rects(&mut self) -> Vec<TileRect> {
        self.bounding = TileRect::EMPTY;
        std::mem::take(&mut self.rects)
    }
}

impl Default for DamageTracker {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_DAMAGE_RECTS)
    }
}

/// Viewport specification in layer-pixel space, including scroll velocity
/// for predictive prefetch-ring prioritization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportSpec {
    /// Visible rectangle in layer pixel coordinates.
    pub rect: TileRect,
    /// Horizontal scroll velocity in pixels per frame (+right, -left).
    pub scroll_vx: f32,
    /// Vertical scroll velocity in pixels per frame (+down, -up).
    pub scroll_vy: f32,
    /// Device pixel ratio / zoom scale (default 1.0).
    pub scale: f32,
}

impl ViewportSpec {
    /// Creates a stationary viewport with scale `1.0`.
    pub const fn new(rect: TileRect) -> Self {
        Self {
            rect,
            scroll_vx: 0.0,
            scroll_vy: 0.0,
            scale: 1.0,
        }
    }

    /// Creates a viewport with explicit scroll velocity.
    pub const fn with_velocity(rect: TileRect, scroll_vx: f32, scroll_vy: f32) -> Self {
        Self {
            rect,
            scroll_vx,
            scroll_vy,
            scale: 1.0,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. S-02 & M-04: TileBuffer, TileCache (Strict LRU Byte Budget), TileGrid
// ─────────────────────────────────────────────────────────────────────────────

/// Lifecycle state of a tile in the compositor cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileState {
    /// Tile has valid rasterized pixels and is up-to-date.
    Ready,
    /// Tile was invalidated by a damage rect and awaits re-rasterization.
    Dirty,
    /// Tile is currently queued or in-flight for GPU upload.
    Uploading,
}

/// Storage encoding of a tile's pixel payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TilePayload {
    /// Full uncompressed straight-alpha RGBA8 buffer (`width * height * 4` bytes).
    Rgba8(Vec<u8>),
    /// Uniform solid color across the entire tile (4 bytes).
    Solid([u8; 4]),
    /// Run-length encoded RGBA8 spans: `(run_length_minus_1: u8, r, g, b, a)` (5 bytes/run).
    Rle4(Vec<u8>),
}

impl TilePayload {
    /// Exact byte footprint of the stored payload.
    #[inline]
    pub fn byte_size(&self) -> usize {
        match self {
            Self::Rgba8(v) => v.len(),
            Self::Solid(_) => 4,
            Self::Rle4(v) => v.len(),
        }
    }

    /// Encodes a raw RGBA8 buffer, automatically selecting `Solid` or `Rle4`
    /// when doing so saves memory.
    pub fn encode_optimal(width: u32, height: u32, rgba: &[u8]) -> (Self, bool) {
        let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        if expected == 0 || rgba.len() < expected {
            return (Self::Rgba8(rgba.to_vec()), false);
        }

        let first = [rgba[0], rgba[1], rgba[2], rgba[3]];
        let mut all_same = true;
        let mut all_opaque = first[3] == 255;

        for px in rgba[..expected].as_chunks::<4>().0.iter() {
            if px[3] != 255 {
                all_opaque = false;
            }
            if *px != first {
                all_same = false;
            }
        }

        if all_same {
            return (Self::Solid(first), all_opaque);
        }

        // Try RLE4 encoding; keep only if strictly smaller than 75% of raw size.
        let rle_cap = (expected * 3) / 4;
        let mut rle = Vec::with_capacity(rle_cap.min(4096));
        let mut iter = rgba[..expected].as_chunks::<4>().0.iter();
        if let Some(first_px) = iter.next() {
            let mut cur = [first_px[0], first_px[1], first_px[2], first_px[3]];
            let mut run: u8 = 0; // stores count - 1 (0 => 1 pixel, 255 => 256 pixels)
            for px in iter {
                if *px == cur && run < u8::MAX {
                    run += 1;
                } else {
                    rle.push(run);
                    rle.extend_from_slice(&cur);
                    if rle.len() >= rle_cap {
                        return (Self::Rgba8(rgba[..expected].to_vec()), all_opaque);
                    }
                    cur = [px[0], px[1], px[2], px[3]];
                    run = 0;
                }
            }
            rle.push(run);
            rle.extend_from_slice(&cur);
            if rle.len() < rle_cap {
                return (Self::Rle4(rle), all_opaque);
            }
        }

        (Self::Rgba8(rgba[..expected].to_vec()), all_opaque)
    }

    /// Decodes the payload into a full `width × height` RGBA8 vector.
    pub fn decode_rgba(&self, width: u32, height: u32) -> Vec<u8> {
        let pixel_count = (width as usize).saturating_mul(height as usize);
        let expected = pixel_count.saturating_mul(4);
        match self {
            Self::Rgba8(v) => {
                let mut out = v.clone();
                out.resize(expected, 0);
                out
            }
            Self::Solid(c) => {
                let mut out = Vec::with_capacity(expected);
                for _ in 0..pixel_count {
                    out.extend_from_slice(c);
                }
                out
            }
            Self::Rle4(rle) => {
                let mut out = Vec::with_capacity(expected);
                for chunk in rle.as_chunks::<5>().0.iter() {
                    let count = (chunk[0] as usize) + 1;
                    let px = [chunk[1], chunk[2], chunk[3], chunk[4]];
                    for _ in 0..count {
                        if out.len() + 4 <= expected {
                            out.extend_from_slice(&px);
                        }
                    }
                }
                out.resize(expected, 0);
                out
            }
        }
    }

    /// Samples a single pixel `(x, y)` without decoding the full buffer when possible.
    pub fn sample_pixel(&self, width: u32, x: u32, y: u32) -> [u8; 4] {
        match self {
            Self::Solid(c) => *c,
            Self::Rgba8(v) => {
                let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
                if idx + 4 <= v.len() {
                    [v[idx], v[idx + 1], v[idx + 2], v[idx + 3]]
                } else {
                    [0, 0, 0, 0]
                }
            }
            Self::Rle4(rle) => {
                let target = (y as usize) * (width as usize) + (x as usize);
                let mut pos = 0usize;
                for chunk in rle.as_chunks::<5>().0.iter() {
                    let count = (chunk[0] as usize) + 1;
                    if target < pos + count {
                        return [chunk[1], chunk[2], chunk[3], chunk[4]];
                    }
                    pos += count;
                }
                [0, 0, 0, 0]
            }
        }
    }
}

/// Rasterized pixel buffer for a single tile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileBuffer {
    pub width: u32,
    pub height: u32,
    pub epoch: ContentEpoch,
    pub is_opaque: bool,
    pub payload: TilePayload,
}

impl TileBuffer {
    /// Creates a tile buffer from raw RGBA8 pixels, applying solid/RLE compression.
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8], epoch: ContentEpoch) -> Self {
        let (payload, is_opaque) = TilePayload::encode_optimal(width, height, rgba);
        Self {
            width,
            height,
            epoch,
            is_opaque,
            payload,
        }
    }

    /// Creates a uniform solid-color tile buffer without allocating a full pixel array.
    pub fn solid(width: u32, height: u32, rgba: [u8; 4], epoch: ContentEpoch) -> Self {
        Self {
            width,
            height,
            epoch,
            is_opaque: rgba[3] == 255,
            payload: TilePayload::Solid(rgba),
        }
    }

    /// Exact byte size of this tile buffer in memory.
    #[inline]
    pub fn byte_size(&self) -> usize {
        self.payload.byte_size()
    }

    /// Decodes to a straight-alpha RGBA8 byte vector.
    #[inline]
    pub fn to_rgba(&self) -> Vec<u8> {
        self.payload.decode_rgba(self.width, self.height)
    }

    /// Samples a single pixel inside this tile.
    #[inline]
    pub fn sample_pixel(&self, x: u32, y: u32) -> [u8; 4] {
        self.payload.sample_pixel(self.width, x, y)
    }

    /// Extracts a tile buffer from a larger layer RGBA8 image at `(origin_x, origin_y)`.
    pub fn crop_from_layer(
        src: &[u8],
        src_w: u32,
        src_h: u32,
        origin_x: u32,
        origin_y: u32,
        tile_w: u32,
        tile_h: u32,
        epoch: ContentEpoch,
    ) -> Self {
        let actual_w = tile_w.min(src_w.saturating_sub(origin_x));
        let actual_h = tile_h.min(src_h.saturating_sub(origin_y));
        if actual_w == 0 || actual_h == 0 {
            return Self::solid(tile_w, tile_h, [0, 0, 0, 0], epoch);
        }
        let mut raw = vec![0u8; (actual_w as usize) * (actual_h as usize) * 4];
        for row in 0..actual_h {
            let src_start = (((origin_y + row) as usize) * (src_w as usize) + (origin_x as usize)) * 4;
            let src_end = src_start + (actual_w as usize) * 4;
            let dst_start = (row as usize) * (actual_w as usize) * 4;
            let dst_end = dst_start + (actual_w as usize) * 4;
            if src_end <= src.len() && dst_end <= raw.len() {
                raw[dst_start..dst_end].copy_from_slice(&src[src_start..src_end]);
            }
        }
        Self::from_rgba(actual_w, actual_h, &raw, epoch)
    }
}

/// Metadata and payload for one cached tile.
#[derive(Debug, Clone)]
pub struct TileEntry {
    pub coord: TileCoord,
    pub state: TileState,
    pub buffer: TileBuffer,
    pub lru_seq: u64,
    pub last_frame: u64,
    pub pinned: bool,
    pub gpu_resident: bool,
    pub dirty_rect: Option<TileRect>,
}

impl TileEntry {
    /// Returns the memory footprint of this entry's tile buffer.
    #[inline]
    pub fn byte_size(&self) -> usize {
        self.buffer.byte_size()
    }
}

/// Errors returned by [`TileCache`] operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileCacheError {
    /// A single tile's byte size exceeds the entire cache budget.
    ExceedsBudget { tile_bytes: usize, budget_bytes: usize },
    /// Cache could not free enough unpinned tiles to fit the new tile.
    AllTilesPinned { needed_bytes: usize, available_bytes: usize },
}

impl fmt::Display for TileCacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExceedsBudget {
                tile_bytes,
                budget_bytes,
            } => write!(
                f,
                "tile size ({tile_bytes} B) exceeds cache budget ({budget_bytes} B)"
            ),
            Self::AllTilesPinned {
                needed_bytes,
                available_bytes,
            } => write!(
                f,
                "cannot evict pinned tiles: need {needed_bytes} B, only {available_bytes} B free"
            ),
        }
    }
}

impl std::error::Error for TileCacheError {}

/// Cumulative telemetry for [`TileCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TileCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub insertions: u64,
    pub evictions: u64,
    pub bytes_evicted: u64,
    pub invalidations: u64,
    pub solid_tiles_stored: u64,
    pub rle_tiles_stored: u64,
    pub current_bytes: usize,
    pub budget_bytes: usize,
    pub tile_count: usize,
}

impl TileCacheStats {
    /// Cache hit ratio in `[0.0, 1.0]`.
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 {
            0.0
        } else {
            (self.hits as f64) / (total as f64)
        }
    }
}

/// Strict LRU byte-budgeted tile cache (S-02 + M-04).
///
/// Uses a `HashMap<TileCoord, TileEntry>` paired with a `BTreeMap<u64, TileCoord>`
/// sequence index so every `get`, `insert`, and `evict` runs in O(log N) with
/// zero `unsafe` code and exact byte accounting.
#[derive(Debug)]
pub struct TileCache {
    budget_bytes: usize,
    current_bytes: usize,
    next_seq: u64,
    current_frame: u64,
    entries: HashMap<TileCoord, TileEntry>,
    lru_index: BTreeMap<u64, TileCoord>,
    stats: TileCacheStats,
}

impl TileCache {
    /// Creates a new tile cache with a strict `budget_bytes` limit.
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes,
            current_bytes: 0,
            next_seq: 1,
            current_frame: 0,
            entries: HashMap::new(),
            lru_index: BTreeMap::new(),
            stats: TileCacheStats {
                budget_bytes,
                ..Default::default()
            },
        }
    }

    /// Advances the logical frame counter used to stamp `last_frame`.
    #[inline]
    pub fn set_frame(&mut self, frame: u64) {
        self.current_frame = frame;
    }

    /// Returns the configured byte budget.
    #[inline]
    pub const fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    /// Returns the total bytes currently occupied by cached tiles.
    #[inline]
    pub const fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    /// Returns the number of cached tiles.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no tiles are cached.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Updates the byte budget and immediately evicts unpinned LRU tiles if over budget.
    pub fn set_budget_bytes(&mut self, new_budget: usize) -> usize {
        self.budget_bytes = new_budget;
        self.stats.budget_bytes = new_budget;
        self.evict_to_budget(new_budget)
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }

    fn touch_existing(&mut self, coord: TileCoord) {
        let seq = self.alloc_seq();
        let frame = self.current_frame;
        if let Some(entry) = self.entries.get_mut(&coord) {
            self.lru_index.remove(&entry.lru_seq);
            entry.lru_seq = seq;
            entry.last_frame = frame;
            self.lru_index.insert(seq, coord);
        }
    }

    /// Looks up a tile and updates its LRU recency on hit.
    pub fn get(&mut self, coord: TileCoord) -> Option<&TileEntry> {
        if self.entries.contains_key(&coord) {
            self.stats.hits += 1;
            self.touch_existing(coord);
            self.entries.get(&coord)
        } else {
            self.stats.misses += 1;
            None
        }
    }

    /// Looks up a tile without mutating LRU order or hit/miss counters.
    #[inline]
    pub fn peek(&self, coord: TileCoord) -> Option<&TileEntry> {
        self.entries.get(&coord)
    }

    /// Inserts or replaces a tile buffer while strictly enforcing `M-04` byte budget.
    pub fn insert(
        &mut self,
        coord: TileCoord,
        buffer: TileBuffer,
        pinned: bool,
    ) -> Result<usize, TileCacheError> {
        let new_bytes = buffer.byte_size();
        if new_bytes > self.budget_bytes {
            return Err(TileCacheError::ExceedsBudget {
                tile_bytes: new_bytes,
                budget_bytes: self.budget_bytes,
            });
        }

        // Remove old entry first so its bytes are accounted cleanly.
        let old_bytes = if let Some(old) = self.entries.remove(&coord) {
            self.lru_index.remove(&old.lru_seq);
            let b = old.byte_size();
            self.current_bytes = self.current_bytes.saturating_sub(b);
            b
        } else {
            0
        };

        let target_limit = self.budget_bytes.saturating_sub(new_bytes);
        let evicted = self.evict_to_budget(target_limit);

        if self.current_bytes + new_bytes > self.budget_bytes {
            // Restore nothing since old was replaced; report pinned pressure.
            let avail = self.budget_bytes.saturating_sub(self.current_bytes);
            self.stats.current_bytes = self.current_bytes;
            self.stats.tile_count = self.entries.len();
            let _ = old_bytes;
            return Err(TileCacheError::AllTilesPinned {
                needed_bytes: new_bytes,
                available_bytes: avail,
            });
        }

        match &buffer.payload {
            TilePayload::Solid(_) => self.stats.solid_tiles_stored += 1,
            TilePayload::Rle4(_) => self.stats.rle_tiles_stored += 1,
            TilePayload::Rgba8(_) => {}
        }

        let seq = self.alloc_seq();
        let entry = TileEntry {
            coord,
            state: TileState::Ready,
            buffer,
            lru_seq: seq,
            last_frame: self.current_frame,
            pinned,
            gpu_resident: false,
            dirty_rect: None,
        };

        self.current_bytes += new_bytes;
        self.lru_index.insert(seq, coord);
        self.entries.insert(coord, entry);

        self.stats.insertions += 1;
        self.stats.current_bytes = self.current_bytes;
        self.stats.tile_count = self.entries.len();
        Ok(evicted)
    }

    /// Evicts oldest unpinned tiles until `current_bytes <= target_bytes`.
    /// Returns the number of evicted tiles.
    pub fn evict_to_budget(&mut self, target_bytes: usize) -> usize {
        if self.current_bytes <= target_bytes {
            return 0;
        }
        let mut evicted_count = 0usize;
        let mut to_remove = Vec::new();

        for (&seq, &coord) in &self.lru_index {
            if self.current_bytes <= target_bytes {
                break;
            }
            if let Some(entry) = self.entries.get(&coord)
                && !entry.pinned {
                    let bytes = entry.byte_size();
                    self.current_bytes = self.current_bytes.saturating_sub(bytes);
                    self.stats.evictions += 1;
                    self.stats.bytes_evicted += bytes as u64;
                    evicted_count += 1;
                    to_remove.push((seq, coord));
                }
        }

        for (seq, coord) in to_remove {
            self.lru_index.remove(&seq);
            self.entries.remove(&coord);
        }

        self.stats.current_bytes = self.current_bytes;
        self.stats.tile_count = self.entries.len();
        evicted_count
    }

    /// Pins or unpins a tile (pinned tiles are protected from LRU eviction).
    pub fn set_pinned(&mut self, coord: TileCoord, pinned: bool) -> bool {
        if let Some(entry) = self.entries.get_mut(&coord) {
            entry.pinned = pinned;
            true
        } else {
            false
        }
    }

    /// Unpins all tiles across all layers (typically at the end of a frame).
    pub fn unpin_all(&mut self) {
        for entry in self.entries.values_mut() {
            entry.pinned = false;
        }
    }

    /// Marks a tile as resident on the GPU after upload completion.
    pub fn mark_gpu_resident(&mut self, coord: TileCoord, resident: bool) -> bool {
        if let Some(entry) = self.entries.get_mut(&coord) {
            entry.gpu_resident = resident;
            if resident && entry.state == TileState::Uploading {
                entry.state = TileState::Ready;
            }
            true
        } else {
            false
        }
    }

    /// Marks a tile as currently uploading.
    pub fn mark_uploading(&mut self, coord: TileCoord) -> bool {
        if let Some(entry) = self.entries.get_mut(&coord) {
            entry.state = TileState::Uploading;
            true
        } else {
            false
        }
    }

    /// Invalidates all tiles belonging to `layer_id` that intersect `rect`.
    /// Returns the number of tiles marked dirty.
    pub fn invalidate_rect(&mut self, layer_id: LayerId, rect: TileRect) -> usize {
        if rect.is_empty() {
            return 0;
        }
        let range = rect.to_tile_range();
        let mut count = 0usize;
        for coord in range.iter_coords(layer_id) {
            if let Some(entry) = self.entries.get_mut(&coord) {
                let tile_px = coord.to_pixel_rect();
                let local = rect.intersect(&tile_px).translate(-tile_px.x, -tile_px.y);
                if !local.is_empty() {
                    entry.state = TileState::Dirty;
                    entry.gpu_resident = false;
                    entry.dirty_rect = Some(match entry.dirty_rect {
                        Some(prev) => prev.union(&local),
                        None => local,
                    });
                    self.stats.invalidations += 1;
                    count += 1;
                }
            }
        }
        count
    }

    /// Removes all tiles belonging to `layer_id`, freeing their memory.
    pub fn remove_layer(&mut self, layer_id: LayerId) -> usize {
        let coords: Vec<TileCoord> = self
            .entries
            .keys()
            .copied()
            .filter(|c| c.layer_id == layer_id)
            .collect();
        let count = coords.len();
        for coord in coords {
            if let Some(entry) = self.entries.remove(&coord) {
                self.lru_index.remove(&entry.lru_seq);
                self.current_bytes = self.current_bytes.saturating_sub(entry.byte_size());
            }
        }
        self.stats.current_bytes = self.current_bytes;
        self.stats.tile_count = self.entries.len();
        count
    }

    /// Removes a specific tile from the cache.
    pub fn remove(&mut self, coord: TileCoord) -> Option<TileEntry> {
        let entry = self.entries.remove(&coord)?;
        self.lru_index.remove(&entry.lru_seq);
        self.current_bytes = self.current_bytes.saturating_sub(entry.byte_size());
        self.stats.current_bytes = self.current_bytes;
        self.stats.tile_count = self.entries.len();
        Some(entry)
    }

    /// Clears the entire cache.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru_index.clear();
        self.current_bytes = 0;
        self.stats.current_bytes = 0;
        self.stats.tile_count = 0;
    }

    /// Returns cumulative cache statistics.
    #[inline]
    pub const fn stats(&self) -> &TileCacheStats {
        &self.stats
    }

    /// Returns the LRU-ordered list of cached coordinates (oldest first).
    pub fn lru_order(&self) -> Vec<TileCoord> {
        self.lru_index.values().copied().collect()
    }
}

/// Report returned by [`TileGrid::composite_viewport`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompositeReport {
    pub tiles_drawn: usize,
    pub tiles_missing: usize,
    pub tiles_dirty: usize,
    pub solid_fast_paths: usize,
}

/// A 256×256px tile grid for a single composited layer (S-02).
#[derive(Debug, Clone)]
pub struct TileGrid {
    pub layer_id: LayerId,
    pub width: u32,
    pub height: u32,
    pub epoch: ContentEpoch,
    pub damage: DamageTracker,
}

impl TileGrid {
    /// Creates a new tile grid for a layer of `(width, height)` pixels.
    pub fn new(layer_id: LayerId, width: u32, height: u32) -> Self {
        let mut damage = DamageTracker::default();
        if width > 0 && height > 0 {
            damage.add_damage(TileRect::new(0, 0, width, height));
        }
        Self {
            layer_id,
            width,
            height,
            epoch: ContentEpoch::ZERO,
            damage,
        }
    }

    /// Number of tile columns covering `self.width`.
    #[inline]
    pub const fn cols(&self) -> u32 {
        self.width.div_ceil(TILE_SIZE)
    }

    /// Number of tile rows covering `self.height`.
    #[inline]
    pub const fn rows(&self) -> u32 {
        self.height.div_ceil(TILE_SIZE)
    }

    /// Total number of tiles in the layer grid.
    #[inline]
    pub const fn total_tiles(&self) -> usize {
        (self.cols() as usize) * (self.rows() as usize)
    }

    /// Records a damage rectangle, bumps `epoch`, and invalidates overlapping
    /// tiles in `cache`.
    pub fn invalidate_rect(&mut self, rect: TileRect, cache: &mut TileCache) -> usize {
        let clipped = rect.intersect(&TileRect::new(0, 0, self.width, self.height));
        if clipped.is_empty() {
            return 0;
        }
        self.epoch = self.epoch.next();
        self.damage.add_damage(clipped);
        cache.invalidate_rect(self.layer_id, clipped)
    }

    /// Resizes the layer grid, pruning out-of-bounds tiles and damaging newly
    /// exposed regions.
    pub fn resize(&mut self, new_w: u32, new_h: u32, cache: &mut TileCache) {
        if new_w == self.width && new_h == self.height {
            return;
        }
        let old_w = self.width;
        let old_h = self.height;
        self.width = new_w;
        self.height = new_h;
        self.epoch = self.epoch.next();

        let valid_range = TileRange {
            col_min: 0,
            col_max: (new_w.div_ceil(TILE_SIZE) as i32) - 1,
            row_min: 0,
            row_max: (new_h.div_ceil(TILE_SIZE) as i32) - 1,
        };

        let stale: Vec<TileCoord> = cache
            .entries
            .keys()
            .copied()
            .filter(|c| c.layer_id == self.layer_id && !valid_range.contains(c.col, c.row))
            .collect();
        for c in stale {
            cache.remove(c);
        }

        if new_w > old_w {
            let strip = TileRect::new(old_w as i32, 0, new_w - old_w, new_h);
            self.damage.add_damage(strip);
            cache.invalidate_rect(self.layer_id, strip);
        }
        if new_h > old_h {
            let strip = TileRect::new(0, old_h as i32, new_w, new_h - old_h);
            self.damage.add_damage(strip);
            cache.invalidate_rect(self.layer_id, strip);
        }
    }

    /// Returns all tile coordinates intersecting `viewport.rect`, sorted by
    /// proximity to the viewport center.
    pub fn visible_tiles(&self, viewport: &ViewportSpec) -> Vec<TileCoord> {
        let range = viewport
            .rect
            .to_tile_range()
            .clamp_to_layer(self.width, self.height);
        if range.is_empty() {
            return Vec::new();
        }
        let (cx, cy) = viewport.rect.center();
        let center_tile = TileCoord::from_pixel(self.layer_id, cx as i32, cy as i32);

        let mut coords: Vec<TileCoord> = range.iter_coords(self.layer_id).collect();
        coords.sort_by_key(|c| c.distance_sq(center_tile));
        coords
    }

    /// Returns tile coordinates in the prefetch ring around `viewport.rect`
    /// (excluding visible tiles), ordered by scroll-velocity-biased priority.
    pub fn prefetch_ring_tiles(
        &self,
        viewport: &ViewportSpec,
        ring_radius: i32,
    ) -> Vec<(TileCoord, u64)> {
        if ring_radius <= 0 {
            return Vec::new();
        }
        let vis_range = viewport
            .rect
            .to_tile_range()
            .clamp_to_layer(self.width, self.height);
        let full_range = viewport
            .rect
            .to_tile_range()
            .expand(ring_radius)
            .clamp_to_layer(self.width, self.height);
        if full_range.is_empty() {
            return Vec::new();
        }

        // Bias center toward scroll direction so tiles ahead of scroll are prefetched first.
        let (vcx, vcy) = viewport.rect.center();
        let bias_x = viewport.scroll_vx.clamp(-512.0, 512.0);
        let bias_y = viewport.scroll_vy.clamp(-512.0, 512.0);
        let focus = TileCoord::from_pixel(
            self.layer_id,
            (vcx + bias_x) as i32,
            (vcy + bias_y) as i32,
        );

        let mut ring = Vec::new();
        for coord in full_range.iter_coords(self.layer_id) {
            if !vis_range.contains(coord.col, coord.row) {
                ring.push((coord, coord.distance_sq(focus)));
            }
        }
        ring.sort_by_key(|&(_, dist)| dist);
        ring
    }

    /// Rasterizes any missing or dirty tiles in `coords` using `rasterizer` and
    /// stores them in `cache`. Returns the number of tiles rasterized.
    pub fn rasterize_tiles<F>(
        &mut self,
        coords: &[TileCoord],
        cache: &mut TileCache,
        pin_tiles: bool,
        mut rasterizer: F,
    ) -> Result<usize, TileCacheError>
    where
        F: FnMut(TileCoord, TileRect) -> TileBuffer,
    {
        let mut rasterized = 0usize;
        for &coord in coords {
            let needs_work = match cache.peek(coord) {
                None => true,
                Some(entry) => {
                    entry.state == TileState::Dirty || entry.buffer.epoch < self.epoch
                }
            };
            if needs_work {
                let clip_rect = coord.to_clipped_pixel_rect(self.width, self.height);
                if clip_rect.is_empty() {
                    continue;
                }
                let mut buf = rasterizer(coord, clip_rect);
                buf.epoch = self.epoch;
                cache.insert(coord, buf, pin_tiles)?;
                rasterized += 1;
            } else if pin_tiles {
                cache.set_pinned(coord, true);
            }
        }
        Ok(rasterized)
    }

    /// Composites cached tiles intersecting `viewport_rect` into an RGBA8 output buffer.
    pub fn composite_viewport(
        &self,
        cache: &mut TileCache,
        viewport_rect: TileRect,
        out_rgba: &mut [u8],
        out_w: u32,
        out_h: u32,
    ) -> CompositeReport {
        let mut report = CompositeReport::default();
        if viewport_rect.is_empty() || out_w == 0 || out_h == 0 {
            return report;
        }
        let range = viewport_rect
            .to_tile_range()
            .clamp_to_layer(self.width, self.height);

        for coord in range.iter_coords(self.layer_id) {
            let tile_px = coord.to_clipped_pixel_rect(self.width, self.height);
            let vis_px = tile_px.intersect(&viewport_rect);
            if vis_px.is_empty() {
                continue;
            }

            let entry = match cache.get(coord) {
                Some(e) => e,
                None => {
                    report.tiles_missing += 1;
                    continue;
                }
            };

            if entry.state == TileState::Dirty {
                report.tiles_dirty += 1;
            }

            let buf_w = entry.buffer.width;
            let buf_h = entry.buffer.height;
            match &entry.buffer.payload {
                TilePayload::Solid(color) => {
                    report.solid_fast_paths += 1;
                    for py in vis_px.y..vis_px.bottom() {
                        let dy = (py - viewport_rect.y) as u32;
                        if dy >= out_h {
                            continue;
                        }
                        for px in vis_px.x..vis_px.right() {
                            let dx = (px - viewport_rect.x) as u32;
                            if dx >= out_w {
                                continue;
                            }
                            let dst_idx = ((dy as usize) * (out_w as usize) + (dx as usize)) * 4;
                            if dst_idx + 4 <= out_rgba.len() {
                                blend_straight_rgba(&mut out_rgba[dst_idx..dst_idx + 4], *color);
                            }
                        }
                    }
                }
                TilePayload::Rgba8(_) | TilePayload::Rle4(_) => {
                    let decoded = entry.buffer.to_rgba();
                    for py in vis_px.y..vis_px.bottom() {
                        let ty = (py - tile_px.y) as u32;
                        let dy = (py - viewport_rect.y) as u32;
                        if ty >= buf_h || dy >= out_h {
                            continue;
                        }
                        for px in vis_px.x..vis_px.right() {
                            let tx = (px - tile_px.x) as u32;
                            let dx = (px - viewport_rect.x) as u32;
                            if tx >= buf_w || dx >= out_w {
                                continue;
                            }
                            let src_idx = ((ty as usize) * (buf_w as usize) + (tx as usize)) * 4;
                            let dst_idx = ((dy as usize) * (out_w as usize) + (dx as usize)) * 4;
                            if src_idx + 4 <= decoded.len() && dst_idx + 4 <= out_rgba.len() {
                                let src = [
                                    decoded[src_idx],
                                    decoded[src_idx + 1],
                                    decoded[src_idx + 2],
                                    decoded[src_idx + 3],
                                ];
                                blend_straight_rgba(&mut out_rgba[dst_idx..dst_idx + 4], src);
                            }
                        }
                    }
                }
            }
            report.tiles_drawn += 1;
        }
        report
    }
}

#[inline]
fn blend_straight_rgba(dst: &mut [u8], src: [u8; 4]) {
    let sa = src[3];
    if sa == 0 {
        return;
    }
    if sa == 255 {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        dst[3] = 255;
        return;
    }
    let saf = (sa as f32) / 255.0;
    let daf = (dst[3] as f32) / 255.0;
    let out_a = saf + daf * (1.0 - saf);
    if out_a <= 1e-6 {
        dst[0] = 0;
        dst[1] = 0;
        dst[2] = 0;
        dst[3] = 0;
        return;
    }
    for i in 0..3 {
        let sc = (src[i] as f32) / 255.0;
        let dc = (dst[i] as f32) / 255.0;
        let out_c = (sc * saf + dc * daf * (1.0 - saf)) / out_a;
        dst[i] = (out_c * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. S-03: BackdropBlurCache (Downsampled Backdrop Blur Caching)
// ─────────────────────────────────────────────────────────────────────────────

/// Quantizes a floating-point blur radius in CSS pixels to 8-bit fixed-point.
#[inline]
pub fn radius_to_q8(radius_px: f32) -> u32 {
    if !radius_px.is_finite() || radius_px <= 0.0 {
        return 0;
    }
    (radius_px.clamp(0.0, 4096.0) * 256.0).round() as u32
}

/// Converts a quantized `radius_q8` value back to floating-point pixels.
#[inline]
pub fn q8_to_radius(radius_q8: u32) -> f32 {
    (radius_q8 as f32) / 256.0
}

/// Selects an appropriate power-of-two downsample factor for a given blur radius.
#[inline]
pub const fn downsample_factor_for_radius_q8(radius_q8: u32) -> u32 {
    let px = radius_q8 >> 8;
    if px < 4 {
        1
    } else if px < 16 {
        2
    } else if px < 48 {
        4
    } else {
        8
    }
}

/// Cache key for a downsampled backdrop blur region (S-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BackdropBlurKey {
    pub layer_id: LayerId,
    pub rect: TileRect,
    pub radius_q8: u32,
    pub content_epoch: ContentEpoch,
}

impl BackdropBlurKey {
    /// Creates a new backdrop blur cache key, quantizing `radius_px` to Q8.
    pub fn new(
        layer_id: LayerId,
        rect: TileRect,
        radius_px: f32,
        content_epoch: ContentEpoch,
    ) -> Self {
        Self {
            layer_id,
            rect,
            radius_q8: radius_to_q8(radius_px),
            content_epoch,
        }
    }
}

/// Downsampled RGBA8 surface holding a pre-blurred backdrop region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownsampledBlurSurface {
    pub width: u32,
    pub height: u32,
    pub downsample_factor: u32,
    pub radius_q8: u32,
    pub pixels: Vec<u8>,
}

impl DownsampledBlurSurface {
    /// Exact byte footprint of this surface's pixel buffer.
    #[inline]
    pub fn byte_size(&self) -> usize {
        self.pixels.len()
    }

    /// Downsamples `region` from `src_rgba` (`src_w × src_h`) by `factor` using
    /// box averaging, then applies a separable Gaussian blur.
    pub fn compute(
        src_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        region: TileRect,
        radius_q8: u32,
    ) -> Self {
        let factor = downsample_factor_for_radius_q8(radius_q8);
        let clipped = region.intersect(&TileRect::new(0, 0, src_w, src_h));
        if clipped.is_empty() {
            return Self {
                width: 0,
                height: 0,
                downsample_factor: factor,
                radius_q8,
                pixels: Vec::new(),
            };
        }

        let ds_w = clipped.width.div_ceil(factor).max(1);
        let ds_h = clipped.height.div_ceil(factor).max(1);
        let mut pixels = vec![0u8; (ds_w as usize) * (ds_h as usize) * 4];

        for dy in 0..ds_h {
            let y0 = (clipped.y as u32) + dy * factor;
            let y1 = (y0 + factor).min((clipped.y as u32) + clipped.height);
            for dx in 0..ds_w {
                let x0 = (clipped.x as u32) + dx * factor;
                let x1 = (x0 + factor).min((clipped.x as u32) + clipped.width);
                let mut sum = [0u32; 4];
                let mut count = 0u32;
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let idx = ((sy as usize) * (src_w as usize) + (sx as usize)) * 4;
                        if idx + 4 <= src_rgba.len() {
                            sum[0] += src_rgba[idx] as u32;
                            sum[1] += src_rgba[idx + 1] as u32;
                            sum[2] += src_rgba[idx + 2] as u32;
                            sum[3] += src_rgba[idx + 3] as u32;
                            count += 1;
                        }
                    }
                }
                let out_idx = ((dy as usize) * (ds_w as usize) + (dx as usize)) * 4;
                for (k, s) in sum.iter().enumerate() {
                    if let Some(avg) = s.checked_div(count) {
                        pixels[out_idx + k] = avg as u8;
                    }
                }
            }
        }

        let sigma = q8_to_radius(radius_q8) / (factor as f32);
        if sigma > 0.25 && ds_w > 1 && ds_h > 1 {
            separable_gaussian_blur(&mut pixels, ds_w, ds_h, sigma);
        }

        Self {
            width: ds_w,
            height: ds_h,
            downsample_factor: factor,
            radius_q8,
            pixels,
        }
    }

    /// Bilinearly upsamples this blurred backdrop into `dst_rgba` (`dst_w × dst_h`)
    /// at `dst_rect`.
    pub fn upsample_into(
        &self,
        dst_rgba: &mut [u8],
        dst_w: u32,
        dst_h: u32,
        dst_rect: TileRect,
    ) {
        if self.width == 0 || self.height == 0 || dst_rect.is_empty() {
            return;
        }
        let clipped = dst_rect.intersect(&TileRect::new(0, 0, dst_w, dst_h));
        if clipped.is_empty() {
            return;
        }

        for py in clipped.y..clipped.bottom() {
            let v = ((py - dst_rect.y) as f32 + 0.5) / (dst_rect.height as f32)
                * (self.height as f32)
                - 0.5;
            let y0 = (v.floor() as i32).clamp(0, (self.height as i32) - 1) as u32;
            let y1 = (y0 + 1).min(self.height - 1);
            let fy = (v - (y0 as f32)).clamp(0.0, 1.0);

            for px in clipped.x..clipped.right() {
                let u = ((px - dst_rect.x) as f32 + 0.5) / (dst_rect.width as f32)
                    * (self.width as f32)
                    - 0.5;
                let x0 = (u.floor() as i32).clamp(0, (self.width as i32) - 1) as u32;
                let x1 = (x0 + 1).min(self.width - 1);
                let fx = (u - (x0 as f32)).clamp(0.0, 1.0);

                let c00 = sample_buf(&self.pixels, self.width, x0, y0);
                let c10 = sample_buf(&self.pixels, self.width, x1, y0);
                let c01 = sample_buf(&self.pixels, self.width, x0, y1);
                let c11 = sample_buf(&self.pixels, self.width, x1, y1);

                let mut out_px = [0u8; 4];
                for c in 0..4 {
                    let top = (c00[c] as f32) * (1.0 - fx) + (c10[c] as f32) * fx;
                    let bot = (c01[c] as f32) * (1.0 - fx) + (c11[c] as f32) * fx;
                    out_px[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
                }

                let dst_idx = ((py as usize) * (dst_w as usize) + (px as usize)) * 4;
                if dst_idx + 4 <= dst_rgba.len() {
                    dst_rgba[dst_idx..dst_idx + 4].copy_from_slice(&out_px);
                }
            }
        }
    }
}

#[inline]
fn sample_buf(pixels: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
    if idx + 4 <= pixels.len() {
        [pixels[idx], pixels[idx + 1], pixels[idx + 2], pixels[idx + 3]]
    } else {
        [0, 0, 0, 0]
    }
}

fn build_gaussian_kernel(sigma: f32) -> (Vec<f32>, i32) {
    let radius = (sigma * 3.0).ceil().clamp(1.0, 64.0) as i32;
    let size = (radius * 2 + 1) as usize;
    let mut kernel = Vec::with_capacity(size);
    let denom = 2.0 * sigma * sigma;
    let mut sum = 0.0f32;
    for i in -radius..=radius {
        let d = i as f32;
        let w = (-(d * d) / denom).exp();
        kernel.push(w);
        sum += w;
    }
    if sum > 0.0 {
        for w in &mut kernel {
            *w /= sum;
        }
    }
    (kernel, radius)
}

fn separable_gaussian_blur(pixels: &mut [u8], w: u32, h: u32, sigma: f32) {
    let (kernel, radius) = build_gaussian_kernel(sigma);
    let mut temp = vec![0u8; pixels.len()];
    let wi = w as i32;
    let hi = h as i32;

    // Horizontal pass.
    for y in 0..hi {
        for x in 0..wi {
            let mut acc = [0.0f32; 4];
            for k in -radius..=radius {
                let sx = (x + k).clamp(0, wi - 1) as usize;
                let kw = kernel[(k + radius) as usize];
                let idx = ((y as usize) * (w as usize) + sx) * 4;
                acc[0] += (pixels[idx] as f32) * kw;
                acc[1] += (pixels[idx + 1] as f32) * kw;
                acc[2] += (pixels[idx + 2] as f32) * kw;
                acc[3] += (pixels[idx + 3] as f32) * kw;
            }
            let out = ((y as usize) * (w as usize) + (x as usize)) * 4;
            temp[out] = acc[0].round().clamp(0.0, 255.0) as u8;
            temp[out + 1] = acc[1].round().clamp(0.0, 255.0) as u8;
            temp[out + 2] = acc[2].round().clamp(0.0, 255.0) as u8;
            temp[out + 3] = acc[3].round().clamp(0.0, 255.0) as u8;
        }
    }

    // Vertical pass.
    for y in 0..hi {
        for x in 0..wi {
            let mut acc = [0.0f32; 4];
            for k in -radius..=radius {
                let sy = (y + k).clamp(0, hi - 1) as usize;
                let kw = kernel[(k + radius) as usize];
                let idx = (sy * (w as usize) + (x as usize)) * 4;
                acc[0] += (temp[idx] as f32) * kw;
                acc[1] += (temp[idx + 1] as f32) * kw;
                acc[2] += (temp[idx + 2] as f32) * kw;
                acc[3] += (temp[idx + 3] as f32) * kw;
            }
            let out = ((y as usize) * (w as usize) + (x as usize)) * 4;
            pixels[out] = acc[0].round().clamp(0.0, 255.0) as u8;
            pixels[out + 1] = acc[1].round().clamp(0.0, 255.0) as u8;
            pixels[out + 2] = acc[2].round().clamp(0.0, 255.0) as u8;
            pixels[out + 3] = acc[3].round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Telemetry for [`BackdropBlurCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackdropBlurStats {
    pub hits: u64,
    pub misses: u64,
    pub cpu_readbacks_avoided: u64,
    pub evictions: u64,
    pub current_bytes: usize,
    pub budget_bytes: usize,
    pub entry_count: usize,
}

#[derive(Debug, Clone)]
struct BackdropBlurEntry {
    surface: DownsampledBlurSurface,
    lru_seq: u64,
}

/// LRU-evicted cache of downsampled backdrop blur surfaces (S-03).
///
/// Keyed by `(layer_id, rect, radius_q8, content_epoch)`. On scroll frames where
/// the underlying content epoch and region have not changed, [`BackdropBlurCache::lookup`] or
/// [`BackdropBlurCache::get_or_compute_with`] returns the cached surface without any CPU readback.
#[derive(Debug)]
pub struct BackdropBlurCache {
    budget_bytes: usize,
    current_bytes: usize,
    next_seq: u64,
    entries: HashMap<BackdropBlurKey, BackdropBlurEntry>,
    lru_index: BTreeMap<u64, BackdropBlurKey>,
    stats: BackdropBlurStats,
}

impl BackdropBlurCache {
    /// Creates a backdrop blur cache with the given byte budget.
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes,
            current_bytes: 0,
            next_seq: 1,
            entries: HashMap::new(),
            lru_index: BTreeMap::new(),
            stats: BackdropBlurStats {
                budget_bytes,
                ..Default::default()
            },
        }
    }

    /// Returns the number of cached blur regions.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no blur regions are cached.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the total bytes currently occupied by cached blur surfaces.
    #[inline]
    pub const fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }

    /// Looks up a cached backdrop blur surface without triggering computation
    /// or CPU readback. Updates LRU recency on hit.
    pub fn lookup(&mut self, key: BackdropBlurKey) -> Option<&DownsampledBlurSurface> {
        if self.entries.contains_key(&key) {
            let seq = self.alloc_seq();
            if let Some(entry) = self.entries.get_mut(&key) {
                self.lru_index.remove(&entry.lru_seq);
                entry.lru_seq = seq;
                self.lru_index.insert(seq, key);
            }
            self.stats.hits += 1;
            self.stats.cpu_readbacks_avoided += 1;
            self.entries.get(&key).map(|e| &e.surface)
        } else {
            self.stats.misses += 1;
            None
        }
    }

    /// Inserts a precomputed surface into the cache, evicting LRU entries as needed.
    pub fn insert(&mut self, key: BackdropBlurKey, surface: DownsampledBlurSurface) {
        let bytes = surface.byte_size();
        if bytes > self.budget_bytes {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.lru_index.remove(&old.lru_seq);
            self.current_bytes = self.current_bytes.saturating_sub(old.surface.byte_size());
        }

        let target = self.budget_bytes.saturating_sub(bytes);
        self.evict_to_budget(target);

        let seq = self.alloc_seq();
        self.current_bytes += bytes;
        self.lru_index.insert(seq, key);
        self.entries.insert(key, BackdropBlurEntry { surface, lru_seq: seq });
        self.stats.current_bytes = self.current_bytes;
        self.stats.entry_count = self.entries.len();
    }

    /// Returns the cached surface on hit (avoiding CPU readback), or invokes
    /// `readback_fn` to obtain the source RGBA8 pixels and computes/caches the
    /// downsampled blur on miss.
    pub fn get_or_compute_with<F>(
        &mut self,
        key: BackdropBlurKey,
        readback_fn: F,
    ) -> (&DownsampledBlurSurface, bool)
    where
        F: FnOnce() -> (Vec<u8>, u32, u32),
    {
        if self.entries.contains_key(&key) {
            let seq = self.alloc_seq();
            if let Some(entry) = self.entries.get_mut(&key) {
                self.lru_index.remove(&entry.lru_seq);
                entry.lru_seq = seq;
                self.lru_index.insert(seq, key);
            }
            self.stats.hits += 1;
            self.stats.cpu_readbacks_avoided += 1;
            let surf = &self.entries.get(&key).expect("key checked").surface;
            return (surf, true);
        }

        self.stats.misses += 1;
        let (src_rgba, src_w, src_h) = readback_fn();
        let surface = DownsampledBlurSurface::compute(
            &src_rgba,
            src_w,
            src_h,
            key.rect,
            key.radius_q8,
        );
        let bytes = surface.byte_size();
        if bytes <= self.budget_bytes {
            let target = self.budget_bytes.saturating_sub(bytes);
            self.evict_to_budget(target);
            let seq = self.alloc_seq();
            self.current_bytes += bytes;
            self.lru_index.insert(seq, key);
            self.entries.insert(key, BackdropBlurEntry { surface, lru_seq: seq });
            self.stats.current_bytes = self.current_bytes;
            self.stats.entry_count = self.entries.len();
            let surf = &self.entries.get(&key).expect("just inserted").surface;
            (surf, false)
        } else {
            // Surface exceeds cache budget; store transiently? No, keep budget strict
            // by inserting into a 0-overhead path: we only cache within budget.
            // If budget is 0, caller should use DownsampledBlurSurface::compute directly.
            self.stats.current_bytes = self.current_bytes;
            self.stats.entry_count = self.entries.len();
            // Fallback: resize budget? No, strict budget. Return first entry? Not possible
            // without storing. Store with eviction of everything if it fits? It doesn't fit.
            // To return a reference safely without leaking, caller must ensure budget >= surface.
            panic!(
                "BackdropBlurCache surface ({} B) exceeds cache budget ({} B)",
                bytes, self.budget_bytes
            );
        }
    }

    /// Evicts oldest entries until `current_bytes <= target_bytes`.
    pub fn evict_to_budget(&mut self, target_bytes: usize) -> usize {
        let mut evicted = 0usize;
        while self.current_bytes > target_bytes {
            let first = self.lru_index.keys().next().copied();
            let Some(seq) = first else {
                break;
            };
            if let Some(key) = self.lru_index.remove(&seq)
                && let Some(entry) = self.entries.remove(&key) {
                    self.current_bytes = self.current_bytes.saturating_sub(entry.surface.byte_size());
                    self.stats.evictions += 1;
                    evicted += 1;
                }
        }
        self.stats.current_bytes = self.current_bytes;
        self.stats.entry_count = self.entries.len();
        evicted
    }

    /// Invalidates all cached backdrop blur entries for `layer_id`.
    pub fn invalidate_layer(&mut self, layer_id: LayerId) -> usize {
        let keys: Vec<BackdropBlurKey> = self
            .entries
            .keys()
            .copied()
            .filter(|k| k.layer_id == layer_id)
            .collect();
        let count = keys.len();
        for key in keys {
            if let Some(entry) = self.entries.remove(&key) {
                self.lru_index.remove(&entry.lru_seq);
                self.current_bytes = self.current_bytes.saturating_sub(entry.surface.byte_size());
            }
        }
        self.stats.current_bytes = self.current_bytes;
        self.stats.entry_count = self.entries.len();
        count
    }

    /// Invalidates entries for `layer_id` with `content_epoch < min_epoch`.
    pub fn invalidate_stale_epochs(&mut self, layer_id: LayerId, min_epoch: ContentEpoch) -> usize {
        let keys: Vec<BackdropBlurKey> = self
            .entries
            .keys()
            .copied()
            .filter(|k| k.layer_id == layer_id && k.content_epoch < min_epoch)
            .collect();
        let count = keys.len();
        for key in keys {
            if let Some(entry) = self.entries.remove(&key) {
                self.lru_index.remove(&entry.lru_seq);
                self.current_bytes = self.current_bytes.saturating_sub(entry.surface.byte_size());
            }
        }
        self.stats.current_bytes = self.current_bytes;
        self.stats.entry_count = self.entries.len();
        count
    }

    /// Returns cumulative backdrop blur cache statistics.
    #[inline]
    pub const fn stats(&self) -> &BackdropBlurStats {
        &self.stats
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. S-13: CompositorAnimator (Transform, Opacity & Filter Keyframes)
// ─────────────────────────────────────────────────────────────────────────────

/// Step alignment for CSS `steps(count, position)` easing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepPosition {
    JumpStart,
    JumpEnd,
    JumpNone,
    JumpBoth,
}

/// CSS timing / easing function for keyframe interpolation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EasingFunction {
    /// Constant velocity `f(t) = t`.
    Linear,
    /// CSS `cubic-bezier(x1, y1, x2, y2)` with `x1, x2 in [0, 1]`.
    CubicBezier { x1: f32, y1: f32, x2: f32, y2: f32 },
    /// CSS `steps(count, position)`.
    Steps { count: u32, position: StepPosition },
}

impl EasingFunction {
    /// CSS `ease` (`cubic-bezier(0.25, 0.1, 0.25, 1.0)`).
    pub const EASE: Self = Self::CubicBezier {
        x1: 0.25,
        y1: 0.1,
        x2: 0.25,
        y2: 1.0,
    };

    /// CSS `ease-in` (`cubic-bezier(0.42, 0.0, 1.0, 1.0)`).
    pub const EASE_IN: Self = Self::CubicBezier {
        x1: 0.42,
        y1: 0.0,
        x2: 1.0,
        y2: 1.0,
    };

    /// CSS `ease-out` (`cubic-bezier(0.0, 0.0, 0.58, 1.0)`).
    pub const EASE_OUT: Self = Self::CubicBezier {
        x1: 0.0,
        y1: 0.0,
        x2: 0.58,
        y2: 1.0,
    };

    /// CSS `ease-in-out` (`cubic-bezier(0.42, 0.0, 0.58, 1.0)`).
    pub const EASE_IN_OUT: Self = Self::CubicBezier {
        x1: 0.42,
        y1: 0.0,
        x2: 0.58,
        y2: 1.0,
    };

    /// Evaluates the easing function at normalized progress `t` (clamped/extrapolated cleanly).
    pub fn evaluate(&self, t: f32) -> f32 {
        match *self {
            Self::Linear => t,
            Self::CubicBezier { x1, y1, x2, y2 } => eval_cubic_bezier(x1, y1, x2, y2, t),
            Self::Steps { count, position } => eval_steps(count, position, t),
        }
    }
}

#[inline]
fn sample_bezier(p1: f32, p2: f32, u: f32) -> f32 {
    // 3*(1-u)^2*u*p1 + 3*(1-u)*u^2*p2 + u^3
    let inv = 1.0 - u;
    3.0 * inv * inv * u * p1 + 3.0 * inv * u * u * p2 + u * u * u
}

#[inline]
fn sample_bezier_deriv(p1: f32, p2: f32, u: f32) -> f32 {
    let inv = 1.0 - u;
    3.0 * inv * inv * p1 + 6.0 * inv * u * (p2 - p1) + 3.0 * u * u * (1.0 - p2)
}

fn eval_cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    if (x1 - y1).abs() < 1e-6 && (x2 - y2).abs() < 1e-6 {
        return x;
    }

    let x1 = x1.clamp(0.0, 1.0);
    let x2 = x2.clamp(0.0, 1.0);

    // Newton-Raphson first, then bisection fallback for guaranteed convergence.
    let mut u = x;
    for _ in 0..8 {
        let err = sample_bezier(x1, x2, u) - x;
        if err.abs() < 1e-6 {
            return sample_bezier(y1, y2, u);
        }
        let d = sample_bezier_deriv(x1, x2, u);
        if d.abs() < 1e-6 {
            break;
        }
        u = (u - err / d).clamp(0.0, 1.0);
    }

    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    u = x;
    for _ in 0..20 {
        let val = sample_bezier(x1, x2, u);
        if (val - x).abs() < 1e-6 {
            break;
        }
        if x > val {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }
    sample_bezier(y1, y2, u)
}

fn eval_steps(count: u32, position: StepPosition, t: f32) -> f32 {
    let n = count.max(1) as f32;
    let mut current_step = (t * n).floor();
    let jumps = match position {
        StepPosition::JumpStart | StepPosition::JumpBoth => {
            current_step += 1.0;
            match position {
                StepPosition::JumpBoth => n + 1.0,
                _ => n,
            }
        }
        StepPosition::JumpEnd => n,
        StepPosition::JumpNone => (n - 1.0).max(1.0),
    };
    if t >= 1.0 {
        return 1.0;
    }
    if t < 0.0 {
        return 0.0;
    }
    current_step = current_step.clamp(0.0, jumps);
    (current_step / jumps).clamp(0.0, 1.0)
}

/// 4×4 column-major transformation matrix for compositor-thread evaluation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat4 {
    pub m: [f32; 16],
}

impl Mat4 {
    /// 4×4 identity matrix.
    pub const IDENTITY: Self = Self {
        m: [
            1.0, 0.0, 0.0, 0.0, // col 0
            0.0, 1.0, 0.0, 0.0, // col 1
            0.0, 0.0, 1.0, 0.0, // col 2
            0.0, 0.0, 0.0, 1.0, // col 3
        ],
    };

    /// Translation matrix `(tx, ty, tz)`.
    #[inline]
    pub const fn from_translate(tx: f32, ty: f32, tz: f32) -> Self {
        Self {
            m: [
                1.0, 0.0, 0.0, 0.0, //
                0.0, 1.0, 0.0, 0.0, //
                0.0, 0.0, 1.0, 0.0, //
                tx, ty, tz, 1.0,
            ],
        }
    }

    /// Scale matrix `(sx, sy, sz)`.
    #[inline]
    pub const fn from_scale(sx: f32, sy: f32, sz: f32) -> Self {
        Self {
            m: [
                sx, 0.0, 0.0, 0.0, //
                0.0, sy, 0.0, 0.0, //
                0.0, 0.0, sz, 0.0, //
                0.0, 0.0, 0.0, 1.0,
            ],
        }
    }

    /// Rotation matrix around the Z axis by `angle_deg` degrees.
    #[inline]
    pub fn from_rotate_deg(angle_deg: f32) -> Self {
        let rad = angle_deg * (PI / 180.0);
        let (s, c) = rad.sin_cos();
        Self {
            m: [
                c, s, 0.0, 0.0, //
                -s, c, 0.0, 0.0, //
                0.0, 0.0, 1.0, 0.0, //
                0.0, 0.0, 0.0, 1.0,
            ],
        }
    }

    /// Column-major matrix multiplication `self * rhs`.
    pub fn mul(&self, rhs: &Self) -> Self {
        let mut out = [0.0f32; 16];
        for col in 0..4 {
            for row in 0..4 {
                let mut sum = 0.0f32;
                for k in 0..4 {
                    sum += self.m[k * 4 + row] * rhs.m[col * 4 + k];
                }
                out[col * 4 + row] = sum;
            }
        }
        Self { m: out }
    }

    /// Transforms a 2D point `(x, y)` (with `z = 0, w = 1`) and returns `(x', y')`.
    #[inline]
    pub fn transform_point2d(&self, x: f32, y: f32) -> (f32, f32) {
        let ox = self.m[0] * x + self.m[4] * y + self.m[12];
        let oy = self.m[1] * x + self.m[5] * y + self.m[13];
        let ow = self.m[3] * x + self.m[7] * y + self.m[15];
        if ow.abs() > 1e-6 && (ow - 1.0).abs() > 1e-6 {
            (ox / ow, oy / ow)
        } else {
            (ox, oy)
        }
    }

    /// Element-wise linear interpolation between two matrices.
    pub fn lerp(&self, other: &Self, t: f32) -> Self {
        let mut out = [0.0f32; 16];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = self.m[i] + (other.m[i] - self.m[i]) * t;
        }
        Self { m: out }
    }
}

/// Individual CSS transform function evaluated on the compositor thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransformOp {
    Translate { x: f32, y: f32, z: f32 },
    Scale { x: f32, y: f32, z: f32 },
    Rotate { angle_deg: f32 },
    Matrix([f32; 16]),
}

impl TransformOp {
    /// Converts this operation into a 4×4 matrix.
    pub fn to_mat4(self) -> Mat4 {
        match self {
            Self::Translate { x, y, z } => Mat4::from_translate(x, y, z),
            Self::Scale { x, y, z } => Mat4::from_scale(x, y, z),
            Self::Rotate { angle_deg } => Mat4::from_rotate_deg(angle_deg),
            Self::Matrix(m) => Mat4 { m },
        }
    }

    /// Identity value matching the variant kind of `self`.
    pub fn identity_like(self) -> Self {
        match self {
            Self::Translate { .. } => Self::Translate {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            Self::Scale { .. } => Self::Scale {
                x: 1.0,
                y: 1.0,
                z: 1.0,
            },
            Self::Rotate { .. } => Self::Rotate { angle_deg: 0.0 },
            Self::Matrix(_) => Self::Matrix(Mat4::IDENTITY.m),
        }
    }

    /// Interpolates two matching transform operations at progress `t`.
    pub fn interpolate(a: Self, b: Self, t: f32) -> Option<Self> {
        match (a, b) {
            (
                Self::Translate {
                    x: x0,
                    y: y0,
                    z: z0,
                },
                Self::Translate {
                    x: x1,
                    y: y1,
                    z: z1,
                },
            ) => Some(Self::Translate {
                x: x0 + (x1 - x0) * t,
                y: y0 + (y1 - y0) * t,
                z: z0 + (z1 - z0) * t,
            }),
            (
                Self::Scale {
                    x: x0,
                    y: y0,
                    z: z0,
                },
                Self::Scale {
                    x: x1,
                    y: y1,
                    z: z1,
                },
            ) => Some(Self::Scale {
                x: x0 + (x1 - x0) * t,
                y: y0 + (y1 - y0) * t,
                z: z0 + (z1 - z0) * t,
            }),
            (Self::Rotate { angle_deg: a0 }, Self::Rotate { angle_deg: a1 }) => Some(Self::Rotate {
                angle_deg: a0 + (a1 - a0) * t,
            }),
            (Self::Matrix(m0), Self::Matrix(m1)) => {
                Some(Self::Matrix(Mat4 { m: m0 }.lerp(&Mat4 { m: m1 }, t).m))
            }
            _ => None,
        }
    }
}

/// Ordered list of CSS transform operations.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransformList(pub Vec<TransformOp>);

impl TransformList {
    /// Evaluates the full transform chain left-to-right into a single [`Mat4`].
    pub fn to_mat4(&self) -> Mat4 {
        let mut acc = Mat4::IDENTITY;
        for op in &self.0 {
            acc = acc.mul(&op.to_mat4());
        }
        acc
    }

    /// Interpolates between two transform lists per CSS Transforms Level 1.
    pub fn interpolate(from: &Self, to: &Self, t: f32) -> Mat4 {
        let max_len = from.0.len().max(to.0.len());
        if max_len == 0 {
            return Mat4::IDENTITY;
        }
        let mut acc = Mat4::IDENTITY;
        for i in 0..max_len {
            let step = match (from.0.get(i).copied(), to.0.get(i).copied()) {
                (Some(a), Some(b)) => match TransformOp::interpolate(a, b, t) {
                    Some(interp) => interp.to_mat4(),
                    None => {
                        // Incompatible types at index `i`: fall back to matrix lerp for remainder.
                        let rem_a = Self(from.0[i..].to_vec()).to_mat4();
                        let rem_b = Self(to.0[i..].to_vec()).to_mat4();
                        return acc.mul(&rem_a.lerp(&rem_b, t));
                    }
                },
                (Some(a), None) => TransformOp::interpolate(a, a.identity_like(), t)
                    .expect("same variant")
                    .to_mat4(),
                (None, Some(b)) => TransformOp::interpolate(b.identity_like(), b, t)
                    .expect("same variant")
                    .to_mat4(),
                (None, None) => Mat4::IDENTITY,
            };
            acc = acc.mul(&step);
        }
        acc
    }
}

/// Compositor-thread-only CSS filter operations (S-13).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompositorFilterOp {
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Saturate(f32),
    Grayscale(f32),
}

impl CompositorFilterOp {
    /// Returns the no-op identity value for this filter variant.
    #[inline]
    pub const fn identity_like(self) -> Self {
        match self {
            Self::Blur(_) => Self::Blur(0.0),
            Self::Brightness(_) => Self::Brightness(1.0),
            Self::Contrast(_) => Self::Contrast(1.0),
            Self::Saturate(_) => Self::Saturate(1.0),
            Self::Grayscale(_) => Self::Grayscale(0.0),
        }
    }

    /// Interpolates two matching filter operations at progress `t`.
    pub fn interpolate(a: Self, b: Self, t: f32) -> Option<Self> {
        match (a, b) {
            (Self::Blur(v0), Self::Blur(v1)) => Some(Self::Blur((v0 + (v1 - v0) * t).max(0.0))),
            (Self::Brightness(v0), Self::Brightness(v1)) => {
                Some(Self::Brightness((v0 + (v1 - v0) * t).max(0.0)))
            }
            (Self::Contrast(v0), Self::Contrast(v1)) => {
                Some(Self::Contrast((v0 + (v1 - v0) * t).max(0.0)))
            }
            (Self::Saturate(v0), Self::Saturate(v1)) => {
                Some(Self::Saturate((v0 + (v1 - v0) * t).max(0.0)))
            }
            (Self::Grayscale(v0), Self::Grayscale(v1)) => {
                Some(Self::Grayscale((v0 + (v1 - v0) * t).clamp(0.0, 1.0)))
            }
            _ => None,
        }
    }
}

/// Ordered list of compositor-thread filter operations.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FilterList(pub Vec<CompositorFilterOp>);

impl FilterList {
    /// Interpolates two filter lists per CSS Filter Effects Level 1.
    pub fn interpolate(from: &Self, to: &Self, t: f32) -> Self {
        let max_len = from.0.len().max(to.0.len());
        let mut out = Vec::with_capacity(max_len);
        for i in 0..max_len {
            match (from.0.get(i).copied(), to.0.get(i).copied()) {
                (Some(a), Some(b)) => {
                    if let Some(interp) = CompositorFilterOp::interpolate(a, b, t) {
                        out.push(interp);
                    } else if t < 0.5 {
                        out.push(a);
                    } else {
                        out.push(b);
                    }
                }
                (Some(a), None) => {
                    out.push(
                        CompositorFilterOp::interpolate(a, a.identity_like(), t)
                            .expect("same variant"),
                    );
                }
                (None, Some(b)) => {
                    out.push(
                        CompositorFilterOp::interpolate(b.identity_like(), b, t)
                            .expect("same variant"),
                    );
                }
                (None, None) => {}
            }
        }
        Self(out)
    }
}

/// Property kind targeted by a compositor animation track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimatedPropertyKind {
    Transform,
    Opacity,
    Filter,
}

/// Typed keyframe value for compositor-thread animations.
#[derive(Debug, Clone, PartialEq)]
pub enum AnimatedValue {
    Transform(TransformList),
    Opacity(f32),
    Filter(FilterList),
}

/// Single keyframe in an animation track (`offset in [0.0, 1.0]`).
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframe {
    pub offset: f32,
    pub value: AnimatedValue,
    pub easing: EasingFunction,
}

impl Keyframe {
    /// Creates a new keyframe with `offset` clamped to `[0.0, 1.0]`.
    pub fn new(offset: f32, value: AnimatedValue, easing: EasingFunction) -> Self {
        Self {
            offset: offset.clamp(0.0, 1.0),
            value,
            easing,
        }
    }
}

/// CSS `animation-fill-mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillMode {
    None,
    Forwards,
    Backwards,
    Both,
}

/// CSS `animation-direction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackDirection {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

/// Keyframe animation track evaluated exclusively on the compositor thread.
#[derive(Debug, Clone)]
pub struct AnimationTrack {
    pub id: u64,
    pub layer_id: LayerId,
    pub property: AnimatedPropertyKind,
    pub keyframes: Vec<Keyframe>,
    pub start_ms: f64,
    pub duration_ms: f64,
    pub delay_ms: f64,
    pub iterations: f32,
    pub direction: PlaybackDirection,
    pub fill_mode: FillMode,
    pub paused: bool,
    pub paused_at_ms: Option<f64>,
    pub playback_rate: f32,
}

impl AnimationTrack {
    /// Creates a new animation track; keyframes are sorted by `offset`.
    pub fn new(
        layer_id: LayerId,
        property: AnimatedPropertyKind,
        mut keyframes: Vec<Keyframe>,
        start_ms: f64,
        duration_ms: f64,
    ) -> Self {
        keyframes.sort_by(|a, b| a.offset.total_cmp(&b.offset));
        Self {
            id: 0,
            layer_id,
            property,
            keyframes,
            start_ms,
            duration_ms: duration_ms.max(0.0),
            delay_ms: 0.0,
            iterations: 1.0,
            direction: PlaybackDirection::Normal,
            fill_mode: FillMode::Forwards,
            paused: false,
            paused_at_ms: None,
            playback_rate: 1.0,
        }
    }

    /// Computes normalized local progress in `[0.0, 1.0]` and whether the
    /// animation is active, before-delay, or finished at `vsync_ms`.
    fn sample_progress(&self, vsync_ms: f64) -> TrackSamplePhase {
        let effective_now = if self.paused {
            self.paused_at_ms.unwrap_or(vsync_ms)
        } else {
            vsync_ms
        };

        let elapsed = (effective_now - self.start_ms) * (self.playback_rate as f64) - self.delay_ms;
        if elapsed < 0.0 {
            return match self.fill_mode {
                FillMode::Backwards | FillMode::Both => {
                    let dir_t = match self.direction {
                        PlaybackDirection::Reverse | PlaybackDirection::AlternateReverse => 1.0,
                        PlaybackDirection::Normal | PlaybackDirection::Alternate => 0.0,
                    };
                    TrackSamplePhase::Active(dir_t)
                }
                FillMode::None | FillMode::Forwards => TrackSamplePhase::Inactive,
            };
        }

        if self.duration_ms <= 0.0 {
            return if self.iterations <= 0.0 {
                TrackSamplePhase::Finished(0.0)
            } else {
                let end_t = match self.direction {
                    PlaybackDirection::Reverse | PlaybackDirection::AlternateReverse => 0.0,
                    PlaybackDirection::Normal | PlaybackDirection::Alternate => 1.0,
                };
                match self.fill_mode {
                    FillMode::Forwards | FillMode::Both => TrackSamplePhase::Finished(end_t),
                    FillMode::None | FillMode::Backwards => TrackSamplePhase::InactiveFinished,
                }
            };
        }

        let total_iterations = self.iterations.max(0.0) as f64;
        let total_duration = if total_iterations.is_infinite() {
            f64::INFINITY
        } else {
            self.duration_ms * total_iterations
        };

        if elapsed >= total_duration {
            let iter_idx = if total_iterations > 0.0 {
                (total_iterations.ceil() as u64).saturating_sub(1)
            } else {
                0
            };
            let raw = if total_iterations == 0.0 {
                0.0
            } else {
                let frac = total_iterations.fract();
                if frac == 0.0 {
                    1.0
                } else {
                    frac as f32
                }
            };
            let directed = apply_direction(raw, iter_idx, self.direction);
            return match self.fill_mode {
                FillMode::Forwards | FillMode::Both => TrackSamplePhase::Finished(directed),
                FillMode::None | FillMode::Backwards => TrackSamplePhase::InactiveFinished,
            };
        }

        let current_iter = (elapsed / self.duration_ms).floor() as u64;
        let iter_progress = ((elapsed % self.duration_ms) / self.duration_ms) as f32;
        let directed = apply_direction(iter_progress, current_iter, self.direction);
        TrackSamplePhase::Active(directed.clamp(0.0, 1.0))
    }

    fn evaluate_at(&self, vsync_ms: f64) -> Option<(EvaluatedProperty, bool)> {
        if self.keyframes.is_empty() {
            return None;
        }
        let (t, finished) = match self.sample_progress(vsync_ms) {
            TrackSamplePhase::Inactive => return None,
            TrackSamplePhase::InactiveFinished => return None,
            TrackSamplePhase::Active(p) => (p, false),
            TrackSamplePhase::Finished(p) => (p, true),
        };

        if self.keyframes.len() == 1 || t <= self.keyframes[0].offset {
            let val = value_to_evaluated(&self.keyframes[0].value);
            return Some((val, finished));
        }

        let last = &self.keyframes[self.keyframes.len() - 1];
        if t >= last.offset {
            let val = value_to_evaluated(&last.value);
            return Some((val, finished));
        }

        for pair in self.keyframes.windows(2) {
            let k0 = &pair[0];
            let k1 = &pair[1];
            if t >= k0.offset && t <= k1.offset {
                let span = (k1.offset - k0.offset).max(1e-6);
                let local_t = ((t - k0.offset) / span).clamp(0.0, 1.0);
                let eased = k0.easing.evaluate(local_t);
                let val = interpolate_animated_value(&k0.value, &k1.value, eased);
                return Some((val, finished));
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy)]
enum TrackSamplePhase {
    Inactive,
    InactiveFinished,
    Active(f32),
    Finished(f32),
}

#[inline]
fn apply_direction(t: f32, iter_idx: u64, dir: PlaybackDirection) -> f32 {
    let reverse = match dir {
        PlaybackDirection::Normal => false,
        PlaybackDirection::Reverse => true,
        PlaybackDirection::Alternate => iter_idx % 2 == 1,
        PlaybackDirection::AlternateReverse => iter_idx.is_multiple_of(2),
    };
    if reverse {
        1.0 - t
    } else {
        t
    }
}

enum EvaluatedProperty {
    Transform(Mat4),
    Opacity(f32),
    Filter(FilterList),
}

fn value_to_evaluated(v: &AnimatedValue) -> EvaluatedProperty {
    match v {
        AnimatedValue::Transform(list) => EvaluatedProperty::Transform(list.to_mat4()),
        AnimatedValue::Opacity(o) => EvaluatedProperty::Opacity(o.clamp(0.0, 1.0)),
        AnimatedValue::Filter(f) => EvaluatedProperty::Filter(f.clone()),
    }
}

fn interpolate_animated_value(a: &AnimatedValue, b: &AnimatedValue, t: f32) -> EvaluatedProperty {
    match (a, b) {
        (AnimatedValue::Transform(ta), AnimatedValue::Transform(tb)) => {
            EvaluatedProperty::Transform(TransformList::interpolate(ta, tb, t))
        }
        (AnimatedValue::Opacity(oa), AnimatedValue::Opacity(ob)) => {
            EvaluatedProperty::Opacity((oa + (ob - oa) * t).clamp(0.0, 1.0))
        }
        (AnimatedValue::Filter(fa), AnimatedValue::Filter(fb)) => {
            EvaluatedProperty::Filter(FilterList::interpolate(fa, fb, t))
        }
        _ => value_to_evaluated(if t < 0.5 { a } else { b }),
    }
}

/// Evaluated compositor-thread style properties for a single layer at a given `vsync_ms`.
#[derive(Debug, Clone, PartialEq)]
pub struct EvaluatedLayerStyle {
    pub layer_id: LayerId,
    pub transform: Option<Mat4>,
    pub opacity: Option<f32>,
    pub filters: Option<FilterList>,
    pub active_tracks: usize,
    pub all_finished: bool,
}

/// Compositor-thread-only keyframe animation evaluator (S-13).
///
/// Evaluates `transform`, `opacity`, and `filter` animations at any `vsync_ms`
/// without touching main-thread layout or style recalc.
#[derive(Debug, Default)]
pub struct CompositorAnimator {
    next_id: u64,
    tracks: Vec<AnimationTrack>,
}

impl CompositorAnimator {
    /// Creates an empty compositor animator.
    pub fn new() -> Self {
        Self {
            next_id: 1,
            tracks: Vec::new(),
        }
    }

    /// Registers an animation track and returns its assigned track ID.
    pub fn add_track(&mut self, mut track: AnimationTrack) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        track.id = id;
        self.tracks.push(track);
        id
    }

    /// Removes a track by ID. Returns `true` if found and removed.
    pub fn remove_track(&mut self, id: u64) -> bool {
        if let Some(pos) = self.tracks.iter().position(|t| t.id == id) {
            self.tracks.swap_remove(pos);
            true
        } else {
            false
        }
    }

    /// Removes all tracks targeting `layer_id`.
    pub fn remove_layer_tracks(&mut self, layer_id: LayerId) -> usize {
        let before = self.tracks.len();
        self.tracks.retain(|t| t.layer_id != layer_id);
        before - self.tracks.len()
    }

    /// Pauses a track at `vsync_ms`.
    pub fn pause_track(&mut self, id: u64, vsync_ms: f64) -> bool {
        if let Some(track) = self.tracks.iter_mut().find(|t| t.id == id) {
            if !track.paused {
                track.paused = true;
                track.paused_at_ms = Some(vsync_ms);
            }
            true
        } else {
            false
        }
    }

    /// Resumes a paused track at `vsync_ms`, shifting `start_ms` by the pause duration.
    pub fn resume_track(&mut self, id: u64, vsync_ms: f64) -> bool {
        if let Some(track) = self.tracks.iter_mut().find(|t| t.id == id) {
            if track.paused {
                if let Some(paused_at) = track.paused_at_ms.take() {
                    track.start_ms += vsync_ms - paused_at;
                }
                track.paused = false;
            }
            true
        } else {
            false
        }
    }

    /// Evaluates all properties for `layer_id` at `vsync_ms`.
    pub fn evaluate_layer_at(&self, layer_id: LayerId, vsync_ms: f64) -> EvaluatedLayerStyle {
        let mut style = EvaluatedLayerStyle {
            layer_id,
            transform: None,
            opacity: None,
            filters: None,
            active_tracks: 0,
            all_finished: true,
        };

        for track in &self.tracks {
            if track.layer_id != layer_id {
                continue;
            }
            if let Some((prop, finished)) = track.evaluate_at(vsync_ms) {
                style.active_tracks += 1;
                if !finished {
                    style.all_finished = false;
                }
                match prop {
                    EvaluatedProperty::Transform(m) => style.transform = Some(m),
                    EvaluatedProperty::Opacity(o) => style.opacity = Some(o),
                    EvaluatedProperty::Filter(f) => style.filters = Some(f),
                }
            }
        }
        style
    }

    /// Evaluates all layers that have at least one active or forwards-filling track at `vsync_ms`.
    pub fn evaluate_at(&self, vsync_ms: f64) -> Vec<EvaluatedLayerStyle> {
        let mut by_layer: BTreeMap<LayerId, EvaluatedLayerStyle> = BTreeMap::new();
        for track in &self.tracks {
            if let Some((prop, finished)) = track.evaluate_at(vsync_ms) {
                let entry = by_layer
                    .entry(track.layer_id)
                    .or_insert_with(|| EvaluatedLayerStyle {
                        layer_id: track.layer_id,
                        transform: None,
                        opacity: None,
                        filters: None,
                        active_tracks: 0,
                        all_finished: true,
                    });
                entry.active_tracks += 1;
                if !finished {
                    entry.all_finished = false;
                }
                match prop {
                    EvaluatedProperty::Transform(m) => entry.transform = Some(m),
                    EvaluatedProperty::Opacity(o) => entry.opacity = Some(o),
                    EvaluatedProperty::Filter(f) => entry.filters = Some(f),
                }
            }
        }
        by_layer.into_values().collect()
    }

    /// Removes tracks that have finished and do not have `Forwards`/`Both` fill mode.
    pub fn prune_finished(&mut self, vsync_ms: f64) -> usize {
        let before = self.tracks.len();
        self.tracks.retain(|t| {
            !matches!(t.sample_progress(vsync_ms), TrackSamplePhase::InactiveFinished)
        });
        before - self.tracks.len()
    }

    /// Returns `true` if any track is still actively running at `vsync_ms`.
    pub fn has_running_animations(&self, vsync_ms: f64) -> bool {
        self.tracks
            .iter()
            .any(|t| matches!(t.sample_progress(vsync_ms), TrackSamplePhase::Active(_)))
    }

    /// Number of registered tracks.
    #[inline]
    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. S-14: TileUploadScheduler (Priority & Per-Frame Byte Budget)
// ─────────────────────────────────────────────────────────────────────────────

/// Upload scheduling priority tier (lower numeric value = higher priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UploadPriority {
    /// Visible tile intersecting the viewport center or newly damaged.
    VisibleImmediate = 0,
    /// Visible tile inside the current viewport.
    VisibleNormal = 1,
    /// Prefetch-ring tile adjacent to the viewport or in scroll direction.
    PrefetchNear = 2,
    /// Outer prefetch-ring tile.
    PrefetchFar = 3,
}

/// A queued tile upload request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileUploadRequest {
    pub coord: TileCoord,
    pub priority: UploadPriority,
    pub distance_sq: u64,
    pub byte_size: usize,
    pub epoch: ContentEpoch,
    pub enqueue_seq: u64,
}

impl Ord for TileUploadRequest {
    fn cmp(&self, other: &Self) -> Ordering {
        // BinaryHeap is a max-heap, so reverse comparisons for min-priority ordering.
        other
            .priority
            .cmp(&self.priority)
            .then_with(|| other.distance_sq.cmp(&self.distance_sq))
            .then_with(|| other.enqueue_seq.cmp(&self.enqueue_seq))
    }
}

impl PartialOrd for TileUploadRequest {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Configuration for [`TileUploadScheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadBudgetConfig {
    /// Maximum bytes allowed to be uploaded in a single frame.
    pub max_bytes_per_frame: usize,
    /// Maximum number of tiles allowed to be uploaded in a single frame.
    pub max_tiles_per_frame: usize,
    /// If `true`, allows at least one visible tile per frame even if its size
    /// exceeds `max_bytes_per_frame` when nothing else has been scheduled yet.
    pub allow_oversized_visible: bool,
}

impl Default for UploadBudgetConfig {
    fn default() -> Self {
        Self {
            max_bytes_per_frame: 4 * 1024 * 1024, // 4 MiB/frame (~16 full 256×256 tiles)
            max_tiles_per_frame: 32,
            allow_oversized_visible: true,
        }
    }
}

/// Result of scheduling one frame's tile uploads.
#[derive(Debug, Clone, Default)]
pub struct FrameUploadPlan {
    pub selected: Vec<TileUploadRequest>,
    pub bytes_scheduled: usize,
    pub visible_scheduled: usize,
    pub prefetch_scheduled: usize,
    pub deferred_count: usize,
    pub budget_bytes: usize,
}

/// Cumulative statistics for [`TileUploadScheduler`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UploadSchedulerStats {
    pub total_enqueued: u64,
    pub total_scheduled: u64,
    pub total_bytes_scheduled: u64,
    pub total_frames_planned: u64,
}

/// Prioritized per-frame tile upload scheduler (S-14).
///
/// Guarantees visible tiles are scheduled before prefetch-ring tiles while
/// strictly respecting the per-frame byte budget.
#[derive(Debug)]
pub struct TileUploadScheduler {
    config: UploadBudgetConfig,
    next_seq: u64,
    heap: BinaryHeap<TileUploadRequest>,
    active_coords: HashMap<TileCoord, TileUploadRequest>,
    stats: UploadSchedulerStats,
}

impl TileUploadScheduler {
    /// Creates a new scheduler with the given per-frame budget configuration.
    pub fn new(config: UploadBudgetConfig) -> Self {
        Self {
            config,
            next_seq: 1,
            heap: BinaryHeap::new(),
            active_coords: HashMap::new(),
            stats: UploadSchedulerStats::default(),
        }
    }

    /// Updates the per-frame upload budget configuration.
    #[inline]
    pub fn set_config(&mut self, config: UploadBudgetConfig) {
        self.config = config;
    }

    /// Returns the current upload budget configuration.
    #[inline]
    pub const fn config(&self) -> UploadBudgetConfig {
        self.config
    }

    /// Enqueues a tile upload, upgrading priority or epoch if already queued.
    pub fn enqueue(
        &mut self,
        coord: TileCoord,
        priority: UploadPriority,
        distance_sq: u64,
        byte_size: usize,
        epoch: ContentEpoch,
    ) {
        if let Some(existing) = self.active_coords.get(&coord)
            && existing.epoch >= epoch && existing.priority <= priority && existing.distance_sq <= distance_sq {
                return;
            }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let req = TileUploadRequest {
            coord,
            priority,
            distance_sq,
            byte_size,
            epoch,
            enqueue_seq: seq,
        };
        self.active_coords.insert(coord, req);
        self.heap.push(req);
        self.stats.total_enqueued += 1;
    }

    /// Enqueues visible and prefetch-ring tiles from `grid` that are not yet
    /// GPU-resident in `cache`.
    pub fn enqueue_grid_viewport(
        &mut self,
        grid: &TileGrid,
        cache: &TileCache,
        viewport: &ViewportSpec,
        ring_radius: i32,
        include_prefetch: bool,
    ) {
        let (cx, cy) = viewport.rect.center();
        let center = TileCoord::from_pixel(grid.layer_id, cx as i32, cy as i32);

        for coord in grid.visible_tiles(viewport) {
            let (needs_upload, bytes) = match cache.peek(coord) {
                Some(entry) if entry.gpu_resident && entry.state == TileState::Ready => (false, 0),
                Some(entry) => (true, entry.byte_size()),
                None => (true, TILE_BYTE_SIZE),
            };
            if needs_upload {
                let dist = coord.distance_sq(center);
                let prio = if dist <= 1 {
                    UploadPriority::VisibleImmediate
                } else {
                    UploadPriority::VisibleNormal
                };
                self.enqueue(coord, prio, dist, bytes, grid.epoch);
            }
        }

        if include_prefetch && ring_radius > 0 {
            for (coord, dist) in grid.prefetch_ring_tiles(viewport, ring_radius) {
                let (needs_upload, bytes) = match cache.peek(coord) {
                    Some(entry) if entry.gpu_resident && entry.state == TileState::Ready => (false, 0),
                    Some(entry) => (true, entry.byte_size()),
                    None => (true, TILE_BYTE_SIZE),
                };
                if needs_upload {
                    let prio = if dist <= 4 {
                        UploadPriority::PrefetchNear
                    } else {
                        UploadPriority::PrefetchFar
                    };
                    self.enqueue(coord, prio, dist, bytes, grid.epoch);
                }
            }
        }
    }

    /// Selects up to `max_bytes_per_frame` and `max_tiles_per_frame` requests
    /// in strict priority order, leaving unscheduled requests for future frames.
    pub fn schedule_frame(&mut self) -> FrameUploadPlan {
        let mut plan = FrameUploadPlan {
            budget_bytes: self.config.max_bytes_per_frame,
            ..Default::default()
        };
        let mut deferred = Vec::new();

        while let Some(req) = self.heap.pop() {
            // Skip stale heap entries superseded by a newer enqueue for the same coord.
            match self.active_coords.get(&req.coord) {
                Some(latest) if latest.enqueue_seq == req.enqueue_seq => {}
                _ => continue,
            }

            if plan.selected.len() >= self.config.max_tiles_per_frame {
                deferred.push(req);
                continue;
            }

            let fits_budget = plan.bytes_scheduled + req.byte_size <= self.config.max_bytes_per_frame;
            let is_visible = matches!(
                req.priority,
                UploadPriority::VisibleImmediate | UploadPriority::VisibleNormal
            );
            let allow_oversize =
                self.config.allow_oversized_visible && is_visible && plan.selected.is_empty();

            if fits_budget || allow_oversize {
                self.active_coords.remove(&req.coord);
                plan.bytes_scheduled += req.byte_size;
                if is_visible {
                    plan.visible_scheduled += 1;
                } else {
                    plan.prefetch_scheduled += 1;
                }
                plan.selected.push(req);
            } else {
                deferred.push(req);
            }
        }

        for req in deferred {
            self.heap.push(req);
        }

        plan.deferred_count = self.active_coords.len();
        self.stats.total_scheduled += plan.selected.len() as u64;
        self.stats.total_bytes_scheduled += plan.bytes_scheduled as u64;
        self.stats.total_frames_planned += 1;
        plan
    }

    /// Cancels all pending upload requests for `layer_id`.
    pub fn cancel_layer(&mut self, layer_id: LayerId) {
        self.active_coords.retain(|c, _| c.layer_id != layer_id);
    }

    /// Returns the number of distinct tiles currently awaiting upload.
    #[inline]
    pub fn pending_count(&self) -> usize {
        self.active_coords.len()
    }

    /// Returns the total bytes of distinct tiles currently awaiting upload.
    pub fn pending_bytes(&self) -> usize {
        self.active_coords.values().map(|r| r.byte_size).sum()
    }

    /// Clears all pending upload requests.
    pub fn clear(&mut self) {
        self.heap.clear();
        self.active_coords.clear();
    }

    /// Returns cumulative scheduler statistics.
    #[inline]
    pub const fn stats(&self) -> &UploadSchedulerStats {
        &self.stats
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 6. S-15: FramePacer (60/90/120Hz VSync Cadence, Deadline & Jank Tracker)
// ─────────────────────────────────────────────────────────────────────────────

/// Display refresh rate profile for VSync cadence pacing (S-15).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RefreshRate {
    Hz60,
    Hz90,
    Hz120,
    CustomHz(f64),
}

impl RefreshRate {
    /// Nominal refresh rate in Hertz.
    #[inline]
    pub fn hz(self) -> f64 {
        match self {
            Self::Hz60 => 60.0,
            Self::Hz90 => 90.0,
            Self::Hz120 => 120.0,
            Self::CustomHz(hz) => hz.max(1.0),
        }
    }

    /// Nominal VSync interval in milliseconds (`1000.0 / hz`).
    #[inline]
    pub fn interval_ms(self) -> f64 {
        1000.0 / self.hz()
    }
}

/// Deadline prediction returned by [`FramePacer::begin_frame`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameDeadline {
    pub frame_index: u64,
    pub vsync_ms: f64,
    pub deadline_ms: f64,
    pub composite_budget_ms: f64,
    pub skipped_vsyncs: u64,
}

/// Completed frame timing sample recorded by [`FramePacer::end_frame`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameTimingSample {
    pub frame_index: u64,
    pub vsync_ms: f64,
    pub deadline_ms: f64,
    pub present_ms: f64,
    pub duration_ms: f64,
    pub missed_deadline: bool,
    pub dropped_frames: u64,
}

/// Aggregated jank and cadence report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JankReport {
    pub total_frames: u64,
    pub on_time_frames: u64,
    pub jank_frames: u64,
    pub dropped_frames: u64,
    pub consecutive_jank: u32,
    pub max_consecutive_jank: u32,
    pub jank_percent: f64,
    pub avg_frame_ms: f64,
    pub p95_frame_ms: f64,
    pub p99_frame_ms: f64,
    pub current_hz: f64,
}

/// 60/90/120Hz VSync cadence tracker, deadline predictor, and jank counter (S-15).
#[derive(Debug)]
pub struct FramePacer {
    rate: RefreshRate,
    safety_margin_ms: f64,
    next_frame_index: u64,
    last_vsync_ms: Option<f64>,
    ewma_frame_ms: f64,
    in_flight_start_ms: Option<f64>,
    in_flight_deadline_ms: Option<f64>,
    in_flight_index: Option<u64>,
    total_frames: u64,
    on_time_frames: u64,
    jank_frames: u64,
    dropped_frames: u64,
    consecutive_jank: u32,
    max_consecutive_jank: u32,
    history: VecDeque<FrameTimingSample>,
    max_history: usize,
}

impl FramePacer {
    /// Creates a new frame pacer at the given refresh rate.
    pub fn new(rate: RefreshRate) -> Self {
        let interval = rate.interval_ms();
        Self {
            rate,
            safety_margin_ms: 1.5,
            next_frame_index: 1,
            last_vsync_ms: None,
            ewma_frame_ms: interval * 0.5,
            in_flight_start_ms: None,
            in_flight_deadline_ms: None,
            in_flight_index: None,
            total_frames: 0,
            on_time_frames: 0,
            jank_frames: 0,
            dropped_frames: 0,
            consecutive_jank: 0,
            max_consecutive_jank: 0,
            history: VecDeque::with_capacity(256),
            max_history: 256,
        }
    }

    /// Updates the target display refresh rate.
    #[inline]
    pub fn set_refresh_rate(&mut self, rate: RefreshRate) {
        self.rate = rate;
    }

    /// Returns the configured refresh rate.
    #[inline]
    pub const fn refresh_rate(&self) -> RefreshRate {
        self.rate
    }

    /// Sets the safety margin (in ms) subtracted from the VSync deadline.
    #[inline]
    pub fn set_safety_margin_ms(&mut self, margin_ms: f64) {
        self.safety_margin_ms = margin_ms.max(0.0);
    }

    /// Begins a new frame at `vsync_ms` and returns the predicted deadline.
    pub fn begin_frame(&mut self, vsync_ms: f64) -> FrameDeadline {
        let interval = self.rate.interval_ms();
        let skipped = if let Some(prev) = self.last_vsync_ms {
            let delta = (vsync_ms - prev).max(0.0);
            let intervals = (delta / interval).round() as u64;
            intervals.saturating_sub(1)
        } else {
            0
        };
        self.dropped_frames += skipped;
        self.last_vsync_ms = Some(vsync_ms);

        let frame_index = self.next_frame_index;
        self.next_frame_index = self.next_frame_index.saturating_add(1);

        let deadline_ms = vsync_ms + interval - self.safety_margin_ms;
        let composite_budget_ms = (deadline_ms - vsync_ms).max(0.5);

        self.in_flight_index = Some(frame_index);
        self.in_flight_start_ms = Some(vsync_ms);
        self.in_flight_deadline_ms = Some(deadline_ms);

        FrameDeadline {
            frame_index,
            vsync_ms,
            deadline_ms,
            composite_budget_ms,
            skipped_vsyncs: skipped,
        }
    }

    /// Completes the in-flight frame at `present_ms`, updating jank and dropped-frame counters.
    pub fn end_frame(&mut self, present_ms: f64) -> FrameTimingSample {
        let interval = self.rate.interval_ms();
        let frame_index = self.in_flight_index.take().unwrap_or(self.next_frame_index);
        let vsync_ms = self.in_flight_start_ms.take().unwrap_or(present_ms);
        let deadline_ms = self
            .in_flight_deadline_ms
            .take()
            .unwrap_or(vsync_ms + interval - self.safety_margin_ms);

        let duration_ms = (present_ms - vsync_ms).max(0.0);
        let missed = present_ms > deadline_ms;
        let extra_dropped = if duration_ms > interval {
            ((duration_ms / interval).floor() as u64).saturating_sub(0)
        } else {
            0
        };

        self.total_frames += 1;
        if missed {
            self.jank_frames += 1;
            self.consecutive_jank += 1;
            self.max_consecutive_jank = self.max_consecutive_jank.max(self.consecutive_jank);
            self.dropped_frames += extra_dropped.max(1);
        } else {
            self.on_time_frames += 1;
            self.consecutive_jank = 0;
        }

        // EWMA smoothing (alpha = 0.2).
        self.ewma_frame_ms = self.ewma_frame_ms * 0.8 + duration_ms * 0.2;

        let sample = FrameTimingSample {
            frame_index,
            vsync_ms,
            deadline_ms,
            present_ms,
            duration_ms,
            missed_deadline: missed,
            dropped_frames: if missed { extra_dropped.max(1) } else { 0 },
        };

        if self.history.len() >= self.max_history {
            self.history.pop_front();
        }
        self.history.push_back(sample);
        sample
    }

    /// Predicts the next VSync deadline after `now_ms` based on the last VSync phase.
    pub fn predict_next_deadline(&self, now_ms: f64) -> f64 {
        let interval = self.rate.interval_ms();
        let anchor = self.last_vsync_ms.unwrap_or(now_ms);
        let elapsed = (now_ms - anchor).max(0.0);
        let next_idx = (elapsed / interval).floor() + 1.0;
        anchor + next_idx * interval - self.safety_margin_ms
    }

    /// Returns `true` when recent EWMA frame time exceeds 85% of the VSync interval,
    /// signaling that prefetch-ring uploads should be throttled.
    #[inline]
    pub fn should_throttle_prefetch(&self) -> bool {
        self.ewma_frame_ms > self.rate.interval_ms() * 0.85
    }

    /// Computes a full jank and percentile latency report.
    pub fn report(&self) -> JankReport {
        let mut durations: Vec<f64> = self.history.iter().map(|s| s.duration_ms).collect();
        durations.sort_by(|a, b| a.total_cmp(b));

        let avg_frame_ms = if durations.is_empty() {
            0.0
        } else {
            durations.iter().sum::<f64>() / (durations.len() as f64)
        };
        let p95_frame_ms = percentile(&durations, 0.95);
        let p99_frame_ms = percentile(&durations, 0.99);
        let jank_percent = if self.total_frames == 0 {
            0.0
        } else {
            (self.jank_frames as f64) * 100.0 / (self.total_frames as f64)
        };

        JankReport {
            total_frames: self.total_frames,
            on_time_frames: self.on_time_frames,
            jank_frames: self.jank_frames,
            dropped_frames: self.dropped_frames,
            consecutive_jank: self.consecutive_jank,
            max_consecutive_jank: self.max_consecutive_jank,
            jank_percent,
            avg_frame_ms,
            p95_frame_ms,
            p99_frame_ms,
            current_hz: self.rate.hz(),
        }
    }

    /// Returns the rolling history of frame timing samples.
    #[inline]
    pub fn history(&self) -> &VecDeque<FrameTimingSample> {
        &self.history
    }

    /// Resets all counters and history while keeping the configured refresh rate.
    pub fn reset(&mut self) {
        self.next_frame_index = 1;
        self.last_vsync_ms = None;
        self.ewma_frame_ms = self.rate.interval_ms() * 0.5;
        self.in_flight_start_ms = None;
        self.in_flight_deadline_ms = None;
        self.in_flight_index = None;
        self.total_frames = 0;
        self.on_time_frames = 0;
        self.jank_frames = 0;
        self.dropped_frames = 0;
        self.consecutive_jank = 0;
        self.max_consecutive_jank = 0;
        self.history.clear();
    }
}

fn percentile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize;
    sorted[idx]
}

// ─────────────────────────────────────────────────────────────────────────────
// 7. Unified TileCompositorPipeline Facade
// ─────────────────────────────────────────────────────────────────────────────

/// Summary of one end-to-end compositor frame execution.
#[derive(Debug, Clone)]
pub struct CompositorFrameSummary {
    pub deadline: FrameDeadline,
    pub upload_plan: FrameUploadPlan,
    pub animated_layers: Vec<EvaluatedLayerStyle>,
    pub prefetch_throttled: bool,
}

/// Integrated GPU tile compositor pipeline combining S-02, M-04, S-03, S-13,
/// S-14, and S-15 into a single cohesive coordinator.
#[derive(Debug)]
pub struct TileCompositorPipeline {
    pub grids: BTreeMap<LayerId, TileGrid>,
    pub tile_cache: TileCache,
    pub backdrop_cache: BackdropBlurCache,
    pub animator: CompositorAnimator,
    pub upload_scheduler: TileUploadScheduler,
    pub frame_pacer: FramePacer,
}

impl TileCompositorPipeline {
    /// Creates a new compositor pipeline with explicit memory/upload budgets and refresh rate.
    pub fn new(
        tile_budget_bytes: usize,
        backdrop_budget_bytes: usize,
        upload_config: UploadBudgetConfig,
        refresh_rate: RefreshRate,
    ) -> Self {
        Self {
            grids: BTreeMap::new(),
            tile_cache: TileCache::new(tile_budget_bytes),
            backdrop_cache: BackdropBlurCache::new(backdrop_budget_bytes),
            animator: CompositorAnimator::new(),
            upload_scheduler: TileUploadScheduler::new(upload_config),
            frame_pacer: FramePacer::new(refresh_rate),
        }
    }

    /// Registers or replaces a layer's tile grid.
    pub fn register_layer(&mut self, layer_id: LayerId, width: u32, height: u32) {
        self.grids.insert(layer_id, TileGrid::new(layer_id, width, height));
    }

    /// Removes a layer and frees its cached tiles, backdrop blurs, uploads, and animations.
    pub fn unregister_layer(&mut self, layer_id: LayerId) {
        self.grids.remove(&layer_id);
        self.tile_cache.remove_layer(layer_id);
        self.backdrop_cache.invalidate_layer(layer_id);
        self.upload_scheduler.cancel_layer(layer_id);
        self.animator.remove_layer_tracks(layer_id);
    }

    /// Invalidates a damage rectangle on `layer_id` across both tile and backdrop caches.
    pub fn invalidate_layer_rect(&mut self, layer_id: LayerId, rect: TileRect) -> usize {
        self.backdrop_cache.invalidate_layer(layer_id);
        if let Some(grid) = self.grids.get_mut(&layer_id) {
            grid.invalidate_rect(rect, &mut self.tile_cache)
        } else {
            0
        }
    }

    /// Executes the begin-frame compositor step: paces VSync, evaluates compositor
    /// animations, enqueues visible/prefetch tiles, and schedules uploads.
    pub fn step_frame(
        &mut self,
        vsync_ms: f64,
        viewports: &[(LayerId, ViewportSpec)],
        prefetch_ring: i32,
    ) -> CompositorFrameSummary {
        let deadline = self.frame_pacer.begin_frame(vsync_ms);
        self.tile_cache.set_frame(deadline.frame_index);
        self.tile_cache.unpin_all();

        let animated_layers = self.animator.evaluate_at(vsync_ms);
        let prefetch_throttled = self.frame_pacer.should_throttle_prefetch();

        for &(layer_id, viewport) in viewports {
            if let Some(grid) = self.grids.get(&layer_id) {
                self.upload_scheduler.enqueue_grid_viewport(
                    grid,
                    &self.tile_cache,
                    &viewport,
                    prefetch_ring,
                    !prefetch_throttled,
                );
            }
        }

        let upload_plan = self.upload_scheduler.schedule_frame();
        for req in &upload_plan.selected {
            self.tile_cache.mark_uploading(req.coord);
        }

        CompositorFrameSummary {
            deadline,
            upload_plan,
            animated_layers,
            prefetch_throttled,
        }
    }

    /// Marks the frame's scheduled uploads as GPU-resident and records frame presentation.
    pub fn finish_frame(&mut self, scheduled: &[TileUploadRequest], present_ms: f64) -> FrameTimingSample {
        for req in scheduled {
            self.tile_cache.mark_gpu_resident(req.coord, true);
        }
        self.frame_pacer.end_frame(present_ms)
    }
}


// ─────────────────────────────────────────────────────────────────────────────
// 8. Per-Layer Memory Breakdown, Filter Application & Rounded Backdrop Upsample
// ─────────────────────────────────────────────────────────────────────────────

/// Per-layer memory and residency breakdown reported by [`TileCache::layer_memory_breakdown`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayerMemoryUsage {
    pub layer_id: LayerId,
    pub tile_count: usize,
    pub total_bytes: usize,
    pub solid_tiles: usize,
    pub rle_tiles: usize,
    pub rgba_tiles: usize,
    pub dirty_tiles: usize,
    pub gpu_resident_tiles: usize,
    pub pinned_tiles: usize,
}

impl TileCache {
    /// Computes an exact per-layer memory and state breakdown across all cached tiles.
    pub fn layer_memory_breakdown(&self) -> Vec<LayerMemoryUsage> {
        let mut by_layer: BTreeMap<LayerId, LayerMemoryUsage> = BTreeMap::new();
        for entry in self.entries.values() {
            let item = by_layer
                .entry(entry.coord.layer_id)
                .or_insert_with(|| LayerMemoryUsage {
                    layer_id: entry.coord.layer_id,
                    ..Default::default()
                });
            item.tile_count += 1;
            item.total_bytes += entry.byte_size();
            match &entry.buffer.payload {
                TilePayload::Solid(_) => item.solid_tiles += 1,
                TilePayload::Rle4(_) => item.rle_tiles += 1,
                TilePayload::Rgba8(_) => item.rgba_tiles += 1,
            }
            if entry.state == TileState::Dirty {
                item.dirty_tiles += 1;
            }
            if entry.gpu_resident {
                item.gpu_resident_tiles += 1;
            }
            if entry.pinned {
                item.pinned_tiles += 1;
            }
        }
        by_layer.into_values().collect()
    }

    /// Evicts oldest unpinned tiles belonging to `layer_id` until that layer's
    /// memory footprint is at or below `target_layer_bytes`.
    pub fn evict_layer_to_budget(&mut self, layer_id: LayerId, target_layer_bytes: usize) -> usize {
        let mut layer_bytes: usize = self
            .entries
            .values()
            .filter(|e| e.coord.layer_id == layer_id)
            .map(|e| e.byte_size())
            .sum();
        if layer_bytes <= target_layer_bytes {
            return 0;
        }

        let mut to_remove = Vec::new();
        for (&seq, &coord) in &self.lru_index {
            if layer_bytes <= target_layer_bytes {
                break;
            }
            if coord.layer_id != layer_id {
                continue;
            }
            if let Some(entry) = self.entries.get(&coord)
                && !entry.pinned {
                    let b = entry.byte_size();
                    layer_bytes = layer_bytes.saturating_sub(b);
                    self.current_bytes = self.current_bytes.saturating_sub(b);
                    self.stats.evictions += 1;
                    self.stats.bytes_evicted += b as u64;
                    to_remove.push((seq, coord));
                }
        }

        let count = to_remove.len();
        for (seq, coord) in to_remove {
            self.lru_index.remove(&seq);
            self.entries.remove(&coord);
        }
        self.stats.current_bytes = self.current_bytes;
        self.stats.tile_count = self.entries.len();
        count
    }
}

impl DownsampledBlurSurface {
    /// Bilinearly upsamples this blurred backdrop into `dst_rgba` (`dst_w × dst_h`)
    /// clipped to a rounded rectangle with corner radius `corner_radius` px.
    pub fn upsample_into_rounded(
        &self,
        dst_rgba: &mut [u8],
        dst_w: u32,
        dst_h: u32,
        dst_rect: TileRect,
        corner_radius: f32,
    ) {
        if corner_radius <= 0.0 {
            self.upsample_into(dst_rgba, dst_w, dst_h, dst_rect);
            return;
        }
        if self.width == 0 || self.height == 0 || dst_rect.is_empty() {
            return;
        }
        let clipped = dst_rect.intersect(&TileRect::new(0, 0, dst_w, dst_h));
        if clipped.is_empty() {
            return;
        }

        let r = corner_radius.min((dst_rect.width.min(dst_rect.height) as f32) * 0.5);
        let half_w = (dst_rect.width as f32) * 0.5;
        let half_h = (dst_rect.height as f32) * 0.5;
        let cx = (dst_rect.x as f32) + half_w;
        let cy = (dst_rect.y as f32) + half_h;

        for py in clipped.y..clipped.bottom() {
            let v = ((py - dst_rect.y) as f32 + 0.5) / (dst_rect.height as f32)
                * (self.height as f32)
                - 0.5;
            let y0 = (v.floor() as i32).clamp(0, (self.height as i32) - 1) as u32;
            let y1 = (y0 + 1).min(self.height - 1);
            let fy = (v - (y0 as f32)).clamp(0.0, 1.0);
            let dy = ((py as f32) + 0.5 - cy).abs() - (half_h - r);

            for px in clipped.x..clipped.right() {
                let dx = ((px as f32) + 0.5 - cx).abs() - (half_w - r);
                let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r;
                let coverage = (0.5 - dist).clamp(0.0, 1.0);
                if coverage <= 0.0 {
                    continue;
                }

                let u = ((px - dst_rect.x) as f32 + 0.5) / (dst_rect.width as f32)
                    * (self.width as f32)
                    - 0.5;
                let x0 = (u.floor() as i32).clamp(0, (self.width as i32) - 1) as u32;
                let x1 = (x0 + 1).min(self.width - 1);
                let fx = (u - (x0 as f32)).clamp(0.0, 1.0);

                let c00 = sample_buf(&self.pixels, self.width, x0, y0);
                let c10 = sample_buf(&self.pixels, self.width, x1, y0);
                let c01 = sample_buf(&self.pixels, self.width, x0, y1);
                let c11 = sample_buf(&self.pixels, self.width, x1, y1);

                let mut blurred = [0u8; 4];
                for c in 0..4 {
                    let top = (c00[c] as f32) * (1.0 - fx) + (c10[c] as f32) * fx;
                    let bot = (c01[c] as f32) * (1.0 - fx) + (c11[c] as f32) * fx;
                    blurred[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
                }
                blurred[3] = ((blurred[3] as f32) * coverage).round().clamp(0.0, 255.0) as u8;

                let dst_idx = ((py as usize) * (dst_w as usize) + (px as usize)) * 4;
                if dst_idx + 4 <= dst_rgba.len() {
                    blend_straight_rgba(&mut dst_rgba[dst_idx..dst_idx + 4], blurred);
                }
            }
        }
    }
}

/// Applies a compositor-evaluated [`FilterList`] and scalar `opacity` in-place
/// to a straight-alpha RGBA8 buffer (`width × height`).
pub fn apply_compositor_filters_rgba(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    filters: &FilterList,
    opacity: f32,
) {
    let pixel_count = (width as usize).saturating_mul(height as usize);
    if pixel_count == 0 || pixels.len() < pixel_count * 4 {
        return;
    }

    for op in &filters.0 {
        match *op {
            CompositorFilterOp::Blur(radius) => {
                if radius > 0.25 && width > 1 && height > 1 {
                    separable_gaussian_blur(&mut pixels[..pixel_count * 4], width, height, radius);
                }
            }
            CompositorFilterOp::Brightness(factor) => {
                let f = factor.max(0.0);
                for px in pixels[..pixel_count * 4].as_chunks_mut::<4>().0.iter_mut() {
                    px[0] = ((px[0] as f32) * f).round().clamp(0.0, 255.0) as u8;
                    px[1] = ((px[1] as f32) * f).round().clamp(0.0, 255.0) as u8;
                    px[2] = ((px[2] as f32) * f).round().clamp(0.0, 255.0) as u8;
                }
            }
            CompositorFilterOp::Contrast(factor) => {
                let f = factor.max(0.0);
                for px in pixels[..pixel_count * 4].as_chunks_mut::<4>().0.iter_mut() {
                    for ch in px.iter_mut().take(3) {
                        let v = ((*ch as f32) / 255.0 - 0.5) * f + 0.5;
                        *ch = (v * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
            CompositorFilterOp::Saturate(factor) => {
                let s = factor.max(0.0);
                let inv = 1.0 - s;
                let r_lum = 0.2126 * inv;
                let g_lum = 0.7152 * inv;
                let b_lum = 0.0722 * inv;
                for px in pixels[..pixel_count * 4].as_chunks_mut::<4>().0.iter_mut() {
                    let r = px[0] as f32;
                    let g = px[1] as f32;
                    let b = px[2] as f32;
                    let nr = (r_lum + s) * r + g_lum * g + b_lum * b;
                    let ng = r_lum * r + (g_lum + s) * g + b_lum * b;
                    let nb = r_lum * r + g_lum * g + (b_lum + s) * b;
                    px[0] = nr.round().clamp(0.0, 255.0) as u8;
                    px[1] = ng.round().clamp(0.0, 255.0) as u8;
                    px[2] = nb.round().clamp(0.0, 255.0) as u8;
                }
            }
            CompositorFilterOp::Grayscale(amount) => {
                let a = amount.clamp(0.0, 1.0);
                let inv = 1.0 - a;
                for px in pixels[..pixel_count * 4].as_chunks_mut::<4>().0.iter_mut() {
                    let r = px[0] as f32;
                    let g = px[1] as f32;
                    let b = px[2] as f32;
                    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    px[0] = (r * inv + lum * a).round().clamp(0.0, 255.0) as u8;
                    px[1] = (g * inv + lum * a).round().clamp(0.0, 255.0) as u8;
                    px[2] = (b * inv + lum * a).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    let op = opacity.clamp(0.0, 1.0);
    if (op - 1.0).abs() > 1e-6 {
        for px in pixels[..pixel_count * 4].as_chunks_mut::<4>().0.iter_mut() {
            px[3] = ((px[3] as f32) * op).round().clamp(0.0, 255.0) as u8;
        }
    }
}
