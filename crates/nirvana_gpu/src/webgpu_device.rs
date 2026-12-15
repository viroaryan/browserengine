#![forbid(unsafe_code)]
//! W3C WebGPU API Device, Resource Validation, Render/Compute Pipelines,
//! Command Encoder, Queue, and Deterministic Software Execution Backend.
//!
//! This module implements a complete, safe-Rust WebGPU validation and execution
//! layer modeled directly after the W3C WebGPU specification:
//!
//! - **Adapter, Device, Limits, Features & Error Scopes** (`GpuInstance`,
//!   `GpuAdapter`, `GpuDevice`, `GpuLimits`, `GpuFeatureSet`, `GpuErrorScope`,
//!   `GpuErrorFilter`, `GpuError`, `DeviceLostReason`).
//! - **Buffers, Textures, Views & Samplers** (`GpuBuffer`, `BufferUsage`,
//!   `BufferMapState`, `GpuTexture`, `TextureFormat`, `TextureUsage`,
//!   `GpuTextureView`, `GpuSampler`, `MipLevelCalculator`).
//! - **Bind Groups, Layouts, Shaders & Pipelines** (`GpuBindGroupLayout`,
//!   `GpuBindGroup`, `GpuPipelineLayout`, `GpuShaderModule`,
//!   `GpuRenderPipeline`, `GpuComputePipeline`, `VertexBufferLayout`,
//!   `BlendState`, `DepthStencilState`).
//! - **Command Encoders, Passes, Queue & Software Backend** (`GpuCommandEncoder`,
//!   `GpuRenderPassEncoder`, `GpuComputePassEncoder`, `GpuCommandBuffer`,
//!   `GpuQueue`, `SoftwareWebGpuExecutor`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

// ============================================================================
// Constants (W3C WebGPU Specification Alignment & Limit Defaults)
// ============================================================================

/// Required alignment in bytes for `bytes_per_row` in buffer-texture copies.
pub const COPY_BYTES_PER_ROW_ALIGNMENT: u32 = 256;
/// Required alignment in bytes for buffer-to-buffer copy offsets and sizes.
pub const COPY_BUFFER_ALIGNMENT: u64 = 4;
/// Required alignment in bytes for `get_mapped_range` / `map_async` offsets.
pub const MAP_OFFSET_ALIGNMENT: u64 = 8;
/// Required alignment in bytes for `get_mapped_range` / `map_async` sizes.
pub const MAP_SIZE_ALIGNMENT: u64 = 4;
/// Required alignment in bytes for `clear_buffer` offsets and sizes.
pub const CLEAR_BUFFER_ALIGNMENT: u64 = 4;
/// Byte size of an indirect draw arguments struct (`DrawIndirectArgs`).
pub const DRAW_INDIRECT_ARGS_SIZE: u64 = 16;
/// Byte size of an indexed indirect draw arguments struct (`DrawIndexedIndirectArgs`).
pub const DRAW_INDEXED_INDIRECT_ARGS_SIZE: u64 = 20;
/// Byte size of an indirect compute dispatch arguments struct (`DispatchIndirectArgs`).
pub const DISPATCH_INDIRECT_ARGS_SIZE: u64 = 12;
/// Maximum allowed binding index within a single bind group layout.
pub const MAX_BINDING_INDEX: u32 = 1000;

// ============================================================================
// Section 1: Strongly-Typed Resource Identifiers & Basic Geometry/Color Types
// ============================================================================

macro_rules! define_resource_id {
    ($(#[$meta:meta])* $name:ident, $prefix:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub u64);

        impl $name {
            /// Returns the raw numeric identifier.
            #[inline]
            pub const fn raw(self) -> u64 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}#{}", $prefix, self.0)
            }
        }
    };
}

define_resource_id!(
    /// Unique identifier for a `GpuAdapter`.
    AdapterId,
    "Adapter"
);
define_resource_id!(
    /// Unique identifier for a `GpuDevice`.
    DeviceId,
    "Device"
);
define_resource_id!(
    /// Unique identifier for a `GpuQueue`.
    QueueId,
    "Queue"
);
define_resource_id!(
    /// Unique identifier for a `GpuBuffer`.
    BufferId,
    "Buffer"
);
define_resource_id!(
    /// Unique identifier for a `GpuTexture`.
    TextureId,
    "Texture"
);
define_resource_id!(
    /// Unique identifier for a `GpuTextureView`.
    TextureViewId,
    "TextureView"
);
define_resource_id!(
    /// Unique identifier for a `GpuSampler`.
    SamplerId,
    "Sampler"
);
define_resource_id!(
    /// Unique identifier for a `GpuBindGroupLayout`.
    BindGroupLayoutId,
    "BindGroupLayout"
);
define_resource_id!(
    /// Unique identifier for a `GpuBindGroup`.
    BindGroupId,
    "BindGroup"
);
define_resource_id!(
    /// Unique identifier for a `GpuPipelineLayout`.
    PipelineLayoutId,
    "PipelineLayout"
);
define_resource_id!(
    /// Unique identifier for a `GpuShaderModule`.
    ShaderModuleId,
    "ShaderModule"
);
define_resource_id!(
    /// Unique identifier for a `GpuRenderPipeline`.
    RenderPipelineId,
    "RenderPipeline"
);
define_resource_id!(
    /// Unique identifier for a `GpuComputePipeline`.
    ComputePipelineId,
    "ComputePipeline"
);
define_resource_id!(
    /// Unique identifier for a `GpuCommandEncoder`.
    CommandEncoderId,
    "CommandEncoder"
);
define_resource_id!(
    /// Unique identifier for a `GpuCommandBuffer`.
    CommandBufferId,
    "CommandBuffer"
);

/// Monotonic handle allocator used internally by devices and instances.
#[derive(Debug, Clone)]
pub struct IdAllocator {
    next: u64,
}

impl Default for IdAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl IdAllocator {
    /// Creates a new allocator starting at ID 1 (0 is reserved as invalid).
    pub const fn new() -> Self {
        Self { next: 1 }
    }

    /// Allocates the next monotonic 64-bit identifier.
    pub fn alloc(&mut self) -> u64 {
        let id = self.next;
        self.next = self.next.saturating_add(1);
        id
    }
}

/// 2D integer origin (`GPUOrigin2D`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Origin2d {
    pub x: u32,
    pub y: u32,
}

impl Origin2d {
    /// The zero origin `(0, 0)`.
    pub const ZERO: Self = Self { x: 0, y: 0 };

    /// Constructs a new 2D origin.
    pub const fn new(x: u32, y: u32) -> Self {
        Self { x, y }
    }
}

/// 3D integer origin (`GPUOrigin3D`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Origin3d {
    pub x: u32,
    pub y: u32,
    pub z: u32,
}

impl Origin3d {
    /// The zero origin `(0, 0, 0)`.
    pub const ZERO: Self = Self { x: 0, y: 0, z: 0 };

    /// Constructs a new 3D origin.
    pub const fn new(x: u32, y: u32, z: u32) -> Self {
        Self { x, y, z }
    }
}

/// 3D texture extent (`GPUExtent3D`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Extent3d {
    pub width: u32,
    pub height: u32,
    pub depth_or_array_layers: u32,
}

impl Default for Extent3d {
    fn default() -> Self {
        Self {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        }
    }
}

impl Extent3d {
    /// Creates a 1D extent (`width x 1 x 1`).
    pub const fn d1(width: u32) -> Self {
        Self {
            width,
            height: 1,
            depth_or_array_layers: 1,
        }
    }

    /// Creates a 2D extent (`width x height x 1`).
    pub const fn d2(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            depth_or_array_layers: 1,
        }
    }

    /// Creates a 2D array or 3D extent (`width x height x depth_or_array_layers`).
    pub const fn d3(width: u32, height: u32, depth_or_array_layers: u32) -> Self {
        Self {
            width,
            height,
            depth_or_array_layers,
        }
    }

    /// Returns true if any dimension is zero.
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0 || self.depth_or_array_layers == 0
    }

    /// Returns the total texel count across all dimensions.
    pub const fn texel_count(self) -> u64 {
        (self.width as u64)
            .saturating_mul(self.height as u64)
            .saturating_mul(self.depth_or_array_layers as u64)
    }
}

/// Double-precision RGBA color (`GPUColor`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl Default for Color {
    fn default() -> Self {
        Self::TRANSPARENT
    }
}

impl Color {
    /// Transparent black `(0, 0, 0, 0)`.
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    /// Opaque black `(0, 0, 0, 1)`.
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    /// Opaque white `(1, 1, 1, 1)`.
    pub const WHITE: Self = Self {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    /// Opaque red `(1, 0, 0, 1)`.
    pub const RED: Self = Self {
        r: 1.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    /// Opaque green `(0, 1, 0, 1)`.
    pub const GREEN: Self = Self {
        r: 0.0,
        g: 1.0,
        b: 0.0,
        a: 1.0,
    };
    /// Opaque blue `(0, 0, 1, 1)`.
    pub const BLUE: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };

    /// Constructs a new `Color`.
    pub const fn new(r: f64, g: f64, b: f64, a: f64) -> Self {
        Self { r, g, b, a }
    }

    /// Converts to a single-precision `[f32; 4]` RGBA tuple.
    pub const fn to_f32_array(self) -> [f32; 4] {
        [self.r as f32, self.g as f32, self.b as f32, self.a as f32]
    }

    /// Constructs a `Color` from a `[f32; 4]` RGBA tuple.
    pub const fn from_f32_array(v: [f32; 4]) -> Self {
        Self {
            r: v[0] as f64,
            g: v[1] as f64,
            b: v[2] as f64,
            a: v[3] as f64,
        }
    }

    /// Clamps each channel to `[0.0, 1.0]`.
    pub fn clamp_unit(self) -> Self {
        Self {
            r: self.r.clamp(0.0, 1.0),
            g: self.g.clamp(0.0, 1.0),
            b: self.b.clamp(0.0, 1.0),
            a: self.a.clamp(0.0, 1.0),
        }
    }

    /// Encodes this color as normalized 8-bit RGBA bytes.
    pub fn to_rgba8_unorm(self) -> [u8; 4] {
        let c = self.clamp_unit();
        [
            (c.r * 255.0).round() as u8,
            (c.g * 255.0).round() as u8,
            (c.b * 255.0).round() as u8,
            (c.a * 255.0).round() as u8,
        ]
    }

    /// Decodes normalized 8-bit RGBA bytes into a `Color`.
    pub fn from_rgba8_unorm(bytes: [u8; 4]) -> Self {
        Self {
            r: bytes[0] as f64 / 255.0,
            g: bytes[1] as f64 / 255.0,
            b: bytes[2] as f64 / 255.0,
            a: bytes[3] as f64 / 255.0,
        }
    }
}

/// Render pass viewport specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub min_depth: f32,
    pub max_depth: f32,
}

impl Viewport {
    /// Creates a full-target viewport with depth range `[0.0, 1.0]`.
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }
    }

    /// Validates viewport bounds against the render target dimensions per W3C WebGPU.
    pub fn validate(&self, target_width: u32, target_height: u32) -> Result<(), GpuError> {
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
            || !self.min_depth.is_finite()
            || !self.max_depth.is_finite()
        {
            return Err(GpuError::validation("Viewport parameters must be finite"));
        }
        if self.x < 0.0 || self.y < 0.0 {
            return Err(GpuError::validation(format!(
                "Viewport origin ({}, {}) must be non-negative",
                self.x, self.y
            )));
        }
        if self.width < 0.0 || self.height < 0.0 {
            return Err(GpuError::validation(format!(
                "Viewport dimensions ({}, {}) must be non-negative",
                self.width, self.height
            )));
        }
        if self.x + self.width > target_width as f32 || self.y + self.height > target_height as f32
        {
            return Err(GpuError::validation(format!(
                "Viewport ({}, {}, {}x{}) exceeds render target bounds ({}x{})",
                self.x, self.y, self.width, self.height, target_width, target_height
            )));
        }
        if !(0.0..=1.0).contains(&self.min_depth)
            || !(0.0..=1.0).contains(&self.max_depth)
            || self.min_depth > self.max_depth
        {
            return Err(GpuError::validation(format!(
                "Viewport depth range [{}, {}] must satisfy 0.0 <= min_depth <= max_depth <= 1.0",
                self.min_depth, self.max_depth
            )));
        }
        Ok(())
    }
}

/// Render pass integer scissor rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScissorRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl ScissorRect {
    /// Creates a full-target scissor rect.
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// Validates that the scissor rect lies within the render target bounds.
    pub fn validate(&self, target_width: u32, target_height: u32) -> Result<(), GpuError> {
        let right = self
            .x
            .checked_add(self.width)
            .ok_or_else(|| GpuError::validation("Scissor rect x + width overflow"))?;
        let bottom = self
            .y
            .checked_add(self.height)
            .ok_or_else(|| GpuError::validation("Scissor rect y + height overflow"))?;
        if right > target_width || bottom > target_height {
            return Err(GpuError::validation(format!(
                "Scissor rect ({}, {}, {}x{}) exceeds render target bounds ({}x{})",
                self.x, self.y, self.width, self.height, target_width, target_height
            )));
        }
        Ok(())
    }

    /// Returns true if pixel `(px, py)` is inside this scissor rectangle.
    #[inline]
    pub const fn contains(self, px: u32, py: u32) -> bool {
        px >= self.x
            && py >= self.y
            && px < self.x.saturating_add(self.width)
            && py < self.y.saturating_add(self.height)
    }
}

/// Index buffer element format (`GPUIndexFormat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndexFormat {
    Uint16,
    Uint32,
}

impl IndexFormat {
    /// Byte stride of a single index element.
    pub const fn byte_size(self) -> u64 {
        match self {
            Self::Uint16 => 2,
            Self::Uint32 => 4,
        }
    }

    /// Primitive restart sentinel value for strip topologies.
    pub const fn restart_index(self) -> u32 {
        match self {
            Self::Uint16 => u16::MAX as u32,
            Self::Uint32 => u32::MAX,
        }
    }
}

/// Primitive assembly topology (`GPUPrimitiveTopology`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PrimitiveTopology {
    PointList,
    LineList,
    LineStrip,
    #[default]
    TriangleList,
    TriangleStrip,
}

impl PrimitiveTopology {
    /// Returns true if this is a strip topology (`LineStrip` or `TriangleStrip`).
    pub const fn is_strip(self) -> bool {
        matches!(self, Self::LineStrip | Self::TriangleStrip)
    }
}

/// Triangle winding order (`GPUFrontFace`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FrontFace {
    #[default]
    Ccw,
    Cw,
}

/// Face culling mode (`GPUCullMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CullMode {
    #[default]
    None,
    Front,
    Back,
}

/// Depth/stencil and comparison sampler comparison function (`GPUCompareFunction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CompareFunction {
    Never,
    Less,
    Equal,
    LessEqual,
    Greater,
    NotEqual,
    GreaterEqual,
    #[default]
    Always,
}

impl CompareFunction {
    /// Evaluates the comparison `lhs <op> rhs` for floating-point values.
    #[inline]
    pub fn evaluate_f32(self, lhs: f32, rhs: f32) -> bool {
        match self {
            Self::Never => false,
            Self::Less => lhs < rhs,
            Self::Equal => (lhs - rhs).abs() <= f32::EPSILON,
            Self::LessEqual => lhs <= rhs,
            Self::Greater => lhs > rhs,
            Self::NotEqual => (lhs - rhs).abs() > f32::EPSILON,
            Self::GreaterEqual => lhs >= rhs,
            Self::Always => true,
        }
    }

    /// Evaluates the comparison `lhs <op> rhs` for unsigned integer stencil values.
    #[inline]
    pub const fn evaluate_u32(self, lhs: u32, rhs: u32) -> bool {
        match self {
            Self::Never => false,
            Self::Less => lhs < rhs,
            Self::Equal => lhs == rhs,
            Self::LessEqual => lhs <= rhs,
            Self::Greater => lhs > rhs,
            Self::NotEqual => lhs != rhs,
            Self::GreaterEqual => lhs >= rhs,
            Self::Always => true,
        }
    }
}

/// Stencil buffer update operation (`GPUStencilOperation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StencilOperation {
    #[default]
    Keep,
    Zero,
    Replace,
    Invert,
    IncrementClamp,
    DecrementClamp,
    IncrementWrap,
    DecrementWrap,
}

impl StencilOperation {
    /// Applies this stencil operation to an 8-bit stencil value.
    #[inline]
    pub const fn apply(self, current: u8, reference: u8) -> u8 {
        match self {
            Self::Keep => current,
            Self::Zero => 0,
            Self::Replace => reference,
            Self::Invert => !current,
            Self::IncrementClamp => current.saturating_add(1),
            Self::DecrementClamp => current.saturating_sub(1),
            Self::IncrementWrap => current.wrapping_add(1),
            Self::DecrementWrap => current.wrapping_sub(1),
        }
    }
}

/// Attachment load operation (`GPULoadOp`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LoadOp<T> {
    Clear(T),
    Load,
}

/// Attachment store operation (`GPUStoreOp`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StoreOp {
    #[default]
    Store,
    Discard,
}

/// Shader stage visibility bitmask (`GPUShaderStageFlags`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ShaderStage(u32);

impl ShaderStage {
    pub const NONE: Self = Self(0);
    pub const VERTEX: Self = Self(1 << 0);
    pub const FRAGMENT: Self = Self(1 << 1);
    pub const COMPUTE: Self = Self(1 << 2);
    pub const VERTEX_FRAGMENT: Self = Self(Self::VERTEX.0 | Self::FRAGMENT.0);
    pub const ALL: Self = Self(Self::VERTEX.0 | Self::FRAGMENT.0 | Self::COMPUTE.0);

    /// Creates from raw bits, masking out unknown bits.
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::ALL.0)
    }

    /// Returns the raw bit representation.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns true if no stages are set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns true if all bits of `other` are set in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns true if any bit of `other` is set in `self`.
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Bitwise union of two shader stage masks.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Bitwise intersection of two shader stage masks.
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

impl fmt::Display for ShaderStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if self.contains(Self::VERTEX) {
            parts.push("VERTEX");
        }
        if self.contains(Self::FRAGMENT) {
            parts.push("FRAGMENT");
        }
        if self.contains(Self::COMPUTE) {
            parts.push("COMPUTE");
        }
        if parts.is_empty() {
            write!(f, "NONE")
        } else {
            write!(f, "{}", parts.join("|"))
        }
    }
}

// ============================================================================
// Section 2: Features, Limits, Error Scopes, Adapter & Device Lifecycle
// ============================================================================

/// Optional WebGPU feature names (`GPUFeatureName`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GpuFeatureName {
    DepthClipControl,
    Depth32FloatStencil8,
    TextureCompressionBc,
    TextureCompressionBcSliced3d,
    TextureCompressionEtc2,
    TextureCompressionAstc,
    TextureCompressionAstcSliced3d,
    TimestampQuery,
    IndirectFirstInstance,
    ShaderF16,
    Rg11b10UfloatRenderable,
    Bgra8UnormStorage,
    Float32Filterable,
    Float32Blendable,
    ClipDistances,
    DualSourceBlending,
    Subgroups,
}

impl GpuFeatureName {
    /// Returns the W3C WebGPU hyphenated string name for this feature.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DepthClipControl => "depth-clip-control",
            Self::Depth32FloatStencil8 => "depth32float-stencil8",
            Self::TextureCompressionBc => "texture-compression-bc",
            Self::TextureCompressionBcSliced3d => "texture-compression-bc-sliced-3d",
            Self::TextureCompressionEtc2 => "texture-compression-etc2",
            Self::TextureCompressionAstc => "texture-compression-astc",
            Self::TextureCompressionAstcSliced3d => "texture-compression-astc-sliced-3d",
            Self::TimestampQuery => "timestamp-query",
            Self::IndirectFirstInstance => "indirect-first-instance",
            Self::ShaderF16 => "shader-f16",
            Self::Rg11b10UfloatRenderable => "rg11b10ufloat-renderable",
            Self::Bgra8UnormStorage => "bgra8unorm-storage",
            Self::Float32Filterable => "float32-filterable",
            Self::Float32Blendable => "float32-blendable",
            Self::ClipDistances => "clip-distances",
            Self::DualSourceBlending => "dual-source-blending",
            Self::Subgroups => "subgroups",
        }
    }
}

impl fmt::Display for GpuFeatureName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Set of enabled or supported WebGPU features (`GPUSupportedFeatures`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GpuFeatureSet {
    features: BTreeSet<GpuFeatureName>,
}

impl GpuFeatureSet {
    /// Creates an empty feature set.
    pub fn empty() -> Self {
        Self {
            features: BTreeSet::new(),
        }
    }

    /// Creates a feature set from an iterator of feature names.
    pub fn from_features<I: IntoIterator<Item = GpuFeatureName>>(iter: I) -> Self {
        Self {
            features: iter.into_iter().collect(),
        }
    }

    /// Default features supported by the deterministic software WebGPU backend.
    pub fn default_software_features() -> Self {
        Self::from_features([
            GpuFeatureName::DepthClipControl,
            GpuFeatureName::Depth32FloatStencil8,
            GpuFeatureName::TextureCompressionBc,
            GpuFeatureName::IndirectFirstInstance,
            GpuFeatureName::Rg11b10UfloatRenderable,
            GpuFeatureName::Bgra8UnormStorage,
            GpuFeatureName::Float32Filterable,
            GpuFeatureName::Float32Blendable,
        ])
    }

    /// Returns true if `feature` is present in this set.
    pub fn contains(&self, feature: GpuFeatureName) -> bool {
        self.features.contains(&feature)
    }

    /// Inserts `feature` into the set.
    pub fn insert(&mut self, feature: GpuFeatureName) -> bool {
        self.features.insert(feature)
    }

    /// Removes `feature` from the set.
    pub fn remove(&mut self, feature: GpuFeatureName) -> bool {
        self.features.remove(&feature)
    }

    /// Returns the number of features in the set.
    pub fn len(&self) -> usize {
        self.features.len()
    }

    /// Returns true if the set has no features.
    pub fn is_empty(&self) -> bool {
        self.features.is_empty()
    }

    /// Returns true if every feature in `self` is also in `other`.
    pub fn is_subset_of(&self, other: &Self) -> bool {
        self.features.is_subset(&other.features)
    }

    /// Returns an iterator over all features in deterministic order.
    pub fn iter(&self) -> impl Iterator<Item = GpuFeatureName> + '_ {
        self.features.iter().copied()
    }
}

/// Complete W3C WebGPU device limits (`GPUSupportedLimits`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuLimits {
    pub max_texture_dimension_1d: u32,
    pub max_texture_dimension_2d: u32,
    pub max_texture_dimension_3d: u32,
    pub max_texture_array_layers: u32,
    pub max_bind_groups: u32,
    pub max_bind_groups_plus_vertex_buffers: u32,
    pub max_bindings_per_bind_group: u32,
    pub max_dynamic_uniform_buffers_per_pipeline_layout: u32,
    pub max_dynamic_storage_buffers_per_pipeline_layout: u32,
    pub max_sampled_textures_per_shader_stage: u32,
    pub max_samplers_per_shader_stage: u32,
    pub max_storage_buffers_per_shader_stage: u32,
    pub max_storage_textures_per_shader_stage: u32,
    pub max_uniform_buffers_per_shader_stage: u32,
    pub max_uniform_buffer_binding_size: u64,
    pub max_storage_buffer_binding_size: u64,
    pub min_uniform_buffer_offset_alignment: u32,
    pub min_storage_buffer_offset_alignment: u32,
    pub max_vertex_buffers: u32,
    pub max_buffer_size: u64,
    pub max_vertex_attributes: u32,
    pub max_vertex_buffer_array_stride: u32,
    pub max_inter_stage_shader_variables: u32,
    pub max_color_attachments: u32,
    pub max_color_attachment_bytes_per_sample: u32,
    pub max_compute_workgroup_storage_size: u32,
    pub max_compute_invocations_per_workgroup: u32,
    pub max_compute_workgroup_size_x: u32,
    pub max_compute_workgroup_size_y: u32,
    pub max_compute_workgroup_size_z: u32,
    pub max_compute_workgroups_per_dimension: u32,
}

impl Default for GpuLimits {
    fn default() -> Self {
        Self::default_spec_limits()
    }
}

impl GpuLimits {
    /// Returns the W3C WebGPU specification default limits.
    pub const fn default_spec_limits() -> Self {
        Self {
            max_texture_dimension_1d: 8192,
            max_texture_dimension_2d: 8192,
            max_texture_dimension_3d: 2048,
            max_texture_array_layers: 256,
            max_bind_groups: 4,
            max_bind_groups_plus_vertex_buffers: 24,
            max_bindings_per_bind_group: 1000,
            max_dynamic_uniform_buffers_per_pipeline_layout: 8,
            max_dynamic_storage_buffers_per_pipeline_layout: 4,
            max_sampled_textures_per_shader_stage: 16,
            max_samplers_per_shader_stage: 16,
            max_storage_buffers_per_shader_stage: 8,
            max_storage_textures_per_shader_stage: 4,
            max_uniform_buffers_per_shader_stage: 12,
            max_uniform_buffer_binding_size: 65_536,
            max_storage_buffer_binding_size: 134_217_728,
            min_uniform_buffer_offset_alignment: 256,
            min_storage_buffer_offset_alignment: 256,
            max_vertex_buffers: 8,
            max_buffer_size: 268_435_456, // 256 MiB
            max_vertex_attributes: 16,
            max_vertex_buffer_array_stride: 2048,
            max_inter_stage_shader_variables: 16,
            max_color_attachments: 8,
            max_color_attachment_bytes_per_sample: 32,
            max_compute_workgroup_storage_size: 16_384,
            max_compute_invocations_per_workgroup: 256,
            max_compute_workgroup_size_x: 256,
            max_compute_workgroup_size_y: 256,
            max_compute_workgroup_size_z: 64,
            max_compute_workgroups_per_dimension: 65_535,
        }
    }

    /// Returns higher-tier limits supported by the software adapter.
    pub const fn adapter_max_limits() -> Self {
        Self {
            max_texture_dimension_1d: 16_384,
            max_texture_dimension_2d: 16_384,
            max_texture_dimension_3d: 2048,
            max_texture_array_layers: 2048,
            max_bind_groups: 8,
            max_bind_groups_plus_vertex_buffers: 24,
            max_bindings_per_bind_group: 1000,
            max_dynamic_uniform_buffers_per_pipeline_layout: 16,
            max_dynamic_storage_buffers_per_pipeline_layout: 8,
            max_sampled_textures_per_shader_stage: 16,
            max_samplers_per_shader_stage: 16,
            max_storage_buffers_per_shader_stage: 16,
            max_storage_textures_per_shader_stage: 8,
            max_uniform_buffers_per_shader_stage: 16,
            max_uniform_buffer_binding_size: 65_536,
            max_storage_buffer_binding_size: 268_435_456,
            min_uniform_buffer_offset_alignment: 64,
            min_storage_buffer_offset_alignment: 64,
            max_vertex_buffers: 16,
            max_buffer_size: 536_870_912, // 512 MiB
            max_vertex_attributes: 32,
            max_vertex_buffer_array_stride: 2048,
            max_inter_stage_shader_variables: 16,
            max_color_attachments: 8,
            max_color_attachment_bytes_per_sample: 64,
            max_compute_workgroup_storage_size: 32_768,
            max_compute_invocations_per_workgroup: 1024,
            max_compute_workgroup_size_x: 1024,
            max_compute_workgroup_size_y: 1024,
            max_compute_workgroup_size_z: 64,
            max_compute_workgroups_per_dimension: 65_535,
        }
    }

    /// Validates that `self` (requested limits) does not exceed `supported` adapter limits.
    pub fn validate_against_supported(&self, supported: &Self) -> Result<(), GpuError> {
        macro_rules! check_max {
            ($field:ident) => {
                if self.$field > supported.$field {
                    return Err(GpuError::validation(format!(
                        "Requested limit {} ({}) exceeds adapter maximum ({})",
                        stringify!($field),
                        self.$field,
                        supported.$field
                    )));
                }
            };
        }
        macro_rules! check_min_alignment {
            ($field:ident) => {
                if !self.$field.is_power_of_two() || self.$field < 32 {
                    return Err(GpuError::validation(format!(
                        "Requested alignment limit {} ({}) must be a power of two >= 32",
                        stringify!($field),
                        self.$field
                    )));
                }
                if self.$field < supported.$field {
                    return Err(GpuError::validation(format!(
                        "Requested alignment limit {} ({}) is tighter than adapter minimum ({})",
                        stringify!($field),
                        self.$field,
                        supported.$field
                    )));
                }
            };
        }

        check_max!(max_texture_dimension_1d);
        check_max!(max_texture_dimension_2d);
        check_max!(max_texture_dimension_3d);
        check_max!(max_texture_array_layers);
        check_max!(max_bind_groups);
        check_max!(max_bind_groups_plus_vertex_buffers);
        check_max!(max_bindings_per_bind_group);
        check_max!(max_dynamic_uniform_buffers_per_pipeline_layout);
        check_max!(max_dynamic_storage_buffers_per_pipeline_layout);
        check_max!(max_sampled_textures_per_shader_stage);
        check_max!(max_samplers_per_shader_stage);
        check_max!(max_storage_buffers_per_shader_stage);
        check_max!(max_storage_textures_per_shader_stage);
        check_max!(max_uniform_buffers_per_shader_stage);
        check_max!(max_uniform_buffer_binding_size);
        check_max!(max_storage_buffer_binding_size);
        check_min_alignment!(min_uniform_buffer_offset_alignment);
        check_min_alignment!(min_storage_buffer_offset_alignment);
        check_max!(max_vertex_buffers);
        check_max!(max_buffer_size);
        check_max!(max_vertex_attributes);
        check_max!(max_vertex_buffer_array_stride);
        check_max!(max_inter_stage_shader_variables);
        check_max!(max_color_attachments);
        check_max!(max_color_attachment_bytes_per_sample);
        check_max!(max_compute_workgroup_storage_size);
        check_max!(max_compute_invocations_per_workgroup);
        check_max!(max_compute_workgroup_size_x);
        check_max!(max_compute_workgroup_size_y);
        check_max!(max_compute_workgroup_size_z);
        check_max!(max_compute_workgroups_per_dimension);

        Ok(())
    }
}

/// W3C WebGPU error filter (`GPUErrorFilter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GpuErrorFilter {
    Validation,
    OutOfMemory,
    Internal,
}

impl fmt::Display for GpuErrorFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation => f.write_str("validation"),
            Self::OutOfMemory => f.write_str("out-of-memory"),
            Self::Internal => f.write_str("internal"),
        }
    }
}

/// W3C WebGPU error object (`GPUError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuError {
    Validation(String),
    OutOfMemory(String),
    Internal(String),
}

impl GpuError {
    /// Constructs a `Validation` error.
    pub fn validation(msg: impl Into<String>) -> Self {
        Self::Validation(msg.into())
    }

    /// Constructs an `OutOfMemory` error.
    pub fn out_of_memory(msg: impl Into<String>) -> Self {
        Self::OutOfMemory(msg.into())
    }

    /// Constructs an `Internal` error.
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(msg.into())
    }

    /// Returns the `GpuErrorFilter` category matching this error.
    pub const fn filter(&self) -> GpuErrorFilter {
        match self {
            Self::Validation(_) => GpuErrorFilter::Validation,
            Self::OutOfMemory(_) => GpuErrorFilter::OutOfMemory,
            Self::Internal(_) => GpuErrorFilter::Internal,
        }
    }

    /// Returns the human-readable error message.
    pub fn message(&self) -> &str {
        match self {
            Self::Validation(m) | Self::OutOfMemory(m) | Self::Internal(m) => m.as_str(),
        }
    }
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GpuError::{}: {}", self.filter(), self.message())
    }
}

impl std::error::Error for GpuError {}

/// A single error scope on the device error scope stack (`GPUErrorScope`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuErrorScope {
    pub filter: GpuErrorFilter,
    pub captured_error: Option<GpuError>,
}

impl GpuErrorScope {
    /// Creates a new empty error scope for `filter`.
    pub const fn new(filter: GpuErrorFilter) -> Self {
        Self {
            filter,
            captured_error: None,
        }
    }
}

/// Stack of W3C WebGPU error scopes plus uncaptured error queue.
#[derive(Debug, Clone, Default)]
pub struct ErrorScopeStack {
    scopes: Vec<GpuErrorScope>,
    uncaptured: Vec<GpuError>,
}

impl ErrorScopeStack {
    /// Creates an empty error scope stack.
    pub fn new() -> Self {
        Self {
            scopes: Vec::new(),
            uncaptured: Vec::new(),
        }
    }

    /// Pushes a new error scope filtering for `filter`.
    pub fn push(&mut self, filter: GpuErrorFilter) {
        self.scopes.push(GpuErrorScope::new(filter));
    }

    /// Pops the top error scope and returns its first captured error (if any).
    /// Returns an `Err(GpuError::Validation)` if the stack is empty.
    pub fn pop(&mut self) -> Result<Option<GpuError>, GpuError> {
        let scope = self
            .scopes
            .pop()
            .ok_or_else(|| GpuError::validation("Cannot popErrorScope on an empty scope stack"))?;
        Ok(scope.captured_error)
    }

    /// Records an error into the innermost matching error scope, or into the
    /// uncaptured error list if no enclosing scope matches `error.filter()`.
    /// Per W3C WebGPU, each scope retains only the *first* error it captures.
    pub fn record(&mut self, error: GpuError) {
        let target_filter = error.filter();
        for scope in self.scopes.iter_mut().rev() {
            if scope.filter == target_filter {
                if scope.captured_error.is_none() {
                    scope.captured_error = Some(error);
                }
                return;
            }
        }
        self.uncaptured.push(error);
    }

    /// Returns the current nesting depth of error scopes.
    pub fn depth(&self) -> usize {
        self.scopes.len()
    }

    /// Returns a slice of all uncaptured errors recorded so far.
    pub fn uncaptured_errors(&self) -> &[GpuError] {
        &self.uncaptured
    }

    /// Drains and returns all uncaptured errors.
    pub fn take_uncaptured_errors(&mut self) -> Vec<GpuError> {
        std::mem::take(&mut self.uncaptured)
    }
}

/// Reason a device was lost (`GPUDeviceLostReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceLostReason {
    Unknown,
    Destroyed,
}

/// Information reported when a `GpuDevice` is lost (`GPUDeviceLostInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceLostInfo {
    pub reason: DeviceLostReason,
    pub message: String,
}

/// Adapter power preference (`GPUPowerPreference`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PowerPreference {
    LowPower,
    HighPerformance,
}

/// Options for requesting a `GpuAdapter` (`GPURequestAdapterOptions`).
#[derive(Debug, Clone, Default)]
pub struct RequestAdapterOptions {
    pub power_preference: Option<PowerPreference>,
    pub force_fallback_adapter: bool,
}

/// Metadata describing an adapter (`GPUAdapterInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    pub vendor: String,
    pub architecture: String,
    pub device: String,
    pub description: String,
    pub is_fallback_adapter: bool,
}

/// Descriptor for requesting a logical `GpuDevice` (`GPUDeviceDescriptor`).
#[derive(Debug, Clone, Default)]
pub struct DeviceDescriptor {
    pub label: Option<String>,
    pub required_features: GpuFeatureSet,
    pub required_limits: GpuLimits,
    pub default_queue_label: Option<String>,
}

/// WebGPU entry point for enumerating and requesting adapters.
#[derive(Debug, Clone)]
pub struct GpuInstance {
    allocator: IdAllocator,
}

impl Default for GpuInstance {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuInstance {
    /// Creates a new WebGPU instance.
    pub fn new() -> Self {
        Self {
            allocator: IdAllocator::new(),
        }
    }

    /// Requests a `GpuAdapter` matching the provided options.
    pub fn request_adapter(&mut self, options: &RequestAdapterOptions) -> GpuAdapter {
        let id = AdapterId(self.allocator.alloc());
        let is_fallback = options.force_fallback_adapter
            || matches!(options.power_preference, Some(PowerPreference::LowPower));
        let limits = if is_fallback {
            GpuLimits::default_spec_limits()
        } else {
            GpuLimits::adapter_max_limits()
        };
        let features = GpuFeatureSet::default_software_features();
        let info = AdapterInfo {
            vendor: "Nirvana".to_string(),
            architecture: "software-webgpu-v1".to_string(),
            device: if is_fallback {
                "Nirvana Software Fallback WebGPU".to_string()
            } else {
                "Nirvana Deterministic WebGPU Software Adapter".to_string()
            },
            description: "Deterministic W3C WebGPU validation and CPU execution backend"
                .to_string(),
            is_fallback_adapter: is_fallback,
        };
        GpuAdapter {
            id,
            features,
            limits,
            info,
            consumed: false,
        }
    }
}

/// Physical/virtual WebGPU adapter (`GPUAdapter`).
#[derive(Debug, Clone)]
pub struct GpuAdapter {
    id: AdapterId,
    features: GpuFeatureSet,
    limits: GpuLimits,
    info: AdapterInfo,
    consumed: bool,
}

impl GpuAdapter {
    /// Creates a default software adapter directly (convenience helper).
    pub fn default_software() -> Self {
        let mut instance = GpuInstance::new();
        instance.request_adapter(&RequestAdapterOptions::default())
    }

    /// Creates a software adapter with custom supported limits and features.
    pub fn with_capabilities(limits: GpuLimits, features: GpuFeatureSet) -> Self {
        Self {
            id: AdapterId(1),
            features,
            limits,
            info: AdapterInfo {
                vendor: "Nirvana".to_string(),
                architecture: "software-webgpu-custom".to_string(),
                device: "Custom Software Adapter".to_string(),
                description: "Custom capability adapter".to_string(),
                is_fallback_adapter: false,
            },
            consumed: false,
        }
    }

    /// Returns this adapter's unique identifier.
    pub const fn id(&self) -> AdapterId {
        self.id
    }

    /// Returns the features supported by this adapter.
    pub fn features(&self) -> &GpuFeatureSet {
        &self.features
    }

    /// Returns the maximum limits supported by this adapter.
    pub fn limits(&self) -> &GpuLimits {
        &self.limits
    }

    /// Returns adapter identification metadata.
    pub fn info(&self) -> &AdapterInfo {
        &self.info
    }

    /// Returns true if this adapter is a software fallback adapter.
    pub const fn is_fallback_adapter(&self) -> bool {
        self.info.is_fallback_adapter
    }

    /// Requests a logical `GpuDevice` with the requested features and limits.
    /// Per W3C WebGPU, an adapter may only successfully grant one device unless
    /// re-requested from the instance; requesting unsupported features or limits
    /// returns `Err(GpuError::Validation)`.
    pub fn request_device(&mut self, desc: &DeviceDescriptor) -> Result<GpuDevice, GpuError> {
        if self.consumed {
            return Err(GpuError::validation(
                "GpuAdapter has already been consumed by a prior request_device() call",
            ));
        }
        for feature in desc.required_features.iter() {
            if !self.features.contains(feature) {
                return Err(GpuError::validation(format!(
                    "Requested feature '{}' is not supported by adapter {}",
                    feature, self.id
                )));
            }
        }
        desc.required_limits
            .validate_against_supported(&self.limits)?;

        self.consumed = true;
        Ok(GpuDevice::new_internal(
            DeviceId(self.id.raw()),
            desc.label.clone(),
            desc.required_features.clone(),
            desc.required_limits.clone(),
            desc.default_queue_label.clone(),
        ))
    }
}

// ============================================================================
// Section 3: Texture Formats, Pixel Packing/Unpacking & MipLevelCalculator
// ============================================================================

/// Texture dimensionality (`GPUTextureDimension`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextureDimension {
    D1,
    #[default]
    D2,
    D3,
}

/// Texture view dimensionality (`GPUTextureViewDimension`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextureViewDimension {
    D1,
    #[default]
    D2,
    D2Array,
    Cube,
    CubeArray,
    D3,
}

/// Texture aspect selector (`GPUTextureAspect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextureAspect {
    #[default]
    All,
    StencilOnly,
    DepthOnly,
}

/// Texture sample type for bind group layout matching (`GPUTextureSampleType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextureSampleType {
    Float { filterable: bool },
    Depth,
    Sint,
    Uint,
}

/// Comprehensive W3C WebGPU texture formats (`GPUTextureFormat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextureFormat {
    // 8-bit formats
    R8Unorm,
    R8Snorm,
    R8Uint,
    R8Sint,

    // 16-bit formats
    R16Uint,
    R16Sint,
    R16Float,
    Rg8Unorm,
    Rg8Snorm,
    Rg8Uint,
    Rg8Sint,

    // 32-bit formats
    R32Uint,
    R32Sint,
    R32Float,
    Rg16Uint,
    Rg16Sint,
    Rg16Float,
    Rgba8Unorm,
    Rgba8UnormSrgb,
    Rgba8Snorm,
    Rgba8Uint,
    Rgba8Sint,
    Bgra8Unorm,
    Bgra8UnormSrgb,
    Rgb9e5Ufloat,
    Rgb10a2Uint,
    Rgb10a2Unorm,
    Rg11b10Ufloat,

    // 64-bit formats
    Rg32Uint,
    Rg32Sint,
    Rg32Float,
    Rgba16Uint,
    Rgba16Sint,
    Rgba16Float,

    // 128-bit formats
    Rgba32Uint,
    Rgba32Sint,
    Rgba32Float,

    // Depth / Stencil formats
    Stencil8,
    Depth16Unorm,
    Depth24Plus,
    Depth24PlusStencil8,
    Depth32Float,
    Depth32FloatStencil8,

    // BC compressed formats
    Bc1RgbaUnorm,
    Bc1RgbaUnormSrgb,
    Bc2RgbaUnorm,
    Bc2RgbaUnormSrgb,
    Bc3RgbaUnorm,
    Bc3RgbaUnormSrgb,
    Bc4RUnorm,
    Bc4RSnorm,
    Bc5RgUnorm,
    Bc5RgSnorm,
    Bc6hRgbUfloat,
    Bc6hRgbFloat,
    Bc7RgbaUnorm,
    Bc7RgbaUnormSrgb,
}

impl TextureFormat {
    /// Returns the `(block_width, block_height)` in texels.
    pub const fn block_dimensions(self) -> (u32, u32) {
        if self.is_compressed() {
            (4, 4)
        } else {
            (1, 1)
        }
    }

    /// Returns true if this format is a block-compressed format.
    pub const fn is_compressed(self) -> bool {
        matches!(
            self,
            Self::Bc1RgbaUnorm
                | Self::Bc1RgbaUnormSrgb
                | Self::Bc2RgbaUnorm
                | Self::Bc2RgbaUnormSrgb
                | Self::Bc3RgbaUnorm
                | Self::Bc3RgbaUnormSrgb
                | Self::Bc4RUnorm
                | Self::Bc4RSnorm
                | Self::Bc5RgUnorm
                | Self::Bc5RgSnorm
                | Self::Bc6hRgbUfloat
                | Self::Bc6hRgbFloat
                | Self::Bc7RgbaUnorm
                | Self::Bc7RgbaUnormSrgb
        )
    }

    /// Returns the number of bytes per texel block (for uncompressed formats, per texel).
    pub const fn bytes_per_block(self) -> u32 {
        match self {
            Self::R8Unorm | Self::R8Snorm | Self::R8Uint | Self::R8Sint | Self::Stencil8 => 1,
            Self::R16Uint
            | Self::R16Sint
            | Self::R16Float
            | Self::Rg8Unorm
            | Self::Rg8Snorm
            | Self::Rg8Uint
            | Self::Rg8Sint
            | Self::Depth16Unorm => 2,
            Self::R32Uint
            | Self::R32Sint
            | Self::R32Float
            | Self::Rg16Uint
            | Self::Rg16Sint
            | Self::Rg16Float
            | Self::Rgba8Unorm
            | Self::Rgba8UnormSrgb
            | Self::Rgba8Snorm
            | Self::Rgba8Uint
            | Self::Rgba8Sint
            | Self::Bgra8Unorm
            | Self::Bgra8UnormSrgb
            | Self::Rgb9e5Ufloat
            | Self::Rgb10a2Uint
            | Self::Rgb10a2Unorm
            | Self::Rg11b10Ufloat
            | Self::Depth24Plus
            | Self::Depth24PlusStencil8
            | Self::Depth32Float => 4,
            Self::Rg32Uint
            | Self::Rg32Sint
            | Self::Rg32Float
            | Self::Rgba16Uint
            | Self::Rgba16Sint
            | Self::Rgba16Float
            | Self::Depth32FloatStencil8
            | Self::Bc1RgbaUnorm
            | Self::Bc1RgbaUnormSrgb
            | Self::Bc4RUnorm
            | Self::Bc4RSnorm => 8,
            Self::Rgba32Uint
            | Self::Rgba32Sint
            | Self::Rgba32Float
            | Self::Bc2RgbaUnorm
            | Self::Bc2RgbaUnormSrgb
            | Self::Bc3RgbaUnorm
            | Self::Bc3RgbaUnormSrgb
            | Self::Bc5RgUnorm
            | Self::Bc5RgSnorm
            | Self::Bc6hRgbUfloat
            | Self::Bc6hRgbFloat
            | Self::Bc7RgbaUnorm
            | Self::Bc7RgbaUnormSrgb => 16,
        }
    }

    /// Returns the copy bytes-per-block for a specific `TextureAspect`, or `None`
    /// if copying that aspect is disallowed by the W3C WebGPU spec (e.g. `Depth24Plus`).
    pub const fn aspect_copy_bytes_per_block(self, aspect: TextureAspect) -> Option<u32> {
        match (self, aspect) {
            (Self::Depth24Plus, _) => None,
            (Self::Depth24PlusStencil8, TextureAspect::StencilOnly)
            | (Self::Depth32FloatStencil8, TextureAspect::StencilOnly)
            | (Self::Stencil8, TextureAspect::All | TextureAspect::StencilOnly) => Some(1),
            (Self::Depth32FloatStencil8, TextureAspect::DepthOnly)
            | (Self::Depth32Float, TextureAspect::All | TextureAspect::DepthOnly) => Some(4),
            (Self::Depth16Unorm, TextureAspect::All | TextureAspect::DepthOnly) => Some(2),
            (Self::Depth24PlusStencil8, TextureAspect::All | TextureAspect::DepthOnly)
            | (Self::Depth32FloatStencil8, TextureAspect::All) => None,
            (fmt, TextureAspect::All) if !fmt.is_depth_stencil() => Some(fmt.bytes_per_block()),
            _ => None,
        }
    }

    /// Returns true if this format is a depth, stencil, or combined depth-stencil format.
    pub const fn is_depth_stencil(self) -> bool {
        matches!(
            self,
            Self::Stencil8
                | Self::Depth16Unorm
                | Self::Depth24Plus
                | Self::Depth24PlusStencil8
                | Self::Depth32Float
                | Self::Depth32FloatStencil8
        )
    }

    /// Returns true if this format contains a depth aspect.
    pub const fn has_depth(self) -> bool {
        matches!(
            self,
            Self::Depth16Unorm
                | Self::Depth24Plus
                | Self::Depth24PlusStencil8
                | Self::Depth32Float
                | Self::Depth32FloatStencil8
        )
    }

    /// Returns true if this format contains a stencil aspect.
    pub const fn has_stencil(self) -> bool {
        matches!(
            self,
            Self::Stencil8 | Self::Depth24PlusStencil8 | Self::Depth32FloatStencil8
        )
    }

    /// Returns true if this format uses sRGB transfer encoding.
    pub const fn is_srgb(self) -> bool {
        matches!(
            self,
            Self::Rgba8UnormSrgb
                | Self::Bgra8UnormSrgb
                | Self::Bc1RgbaUnormSrgb
                | Self::Bc2RgbaUnormSrgb
                | Self::Bc3RgbaUnormSrgb
                | Self::Bc7RgbaUnormSrgb
        )
    }

    /// Returns the optional feature required to use this texture format, if any.
    pub const fn required_feature(self) -> Option<GpuFeatureName> {
        match self {
            Self::Depth32FloatStencil8 => Some(GpuFeatureName::Depth32FloatStencil8),
            Self::Bc1RgbaUnorm
            | Self::Bc1RgbaUnormSrgb
            | Self::Bc2RgbaUnorm
            | Self::Bc2RgbaUnormSrgb
            | Self::Bc3RgbaUnorm
            | Self::Bc3RgbaUnormSrgb
            | Self::Bc4RUnorm
            | Self::Bc4RSnorm
            | Self::Bc5RgUnorm
            | Self::Bc5RgSnorm
            | Self::Bc6hRgbUfloat
            | Self::Bc6hRgbFloat
            | Self::Bc7RgbaUnorm
            | Self::Bc7RgbaUnormSrgb => Some(GpuFeatureName::TextureCompressionBc),
            _ => None,
        }
    }

    /// Returns the default `TextureSampleType` for this format given enabled device features.
    pub fn sample_type(self, features: &GpuFeatureSet) -> TextureSampleType {
        match self {
            Self::R8Uint
            | Self::R16Uint
            | Self::Rg8Uint
            | Self::R32Uint
            | Self::Rg16Uint
            | Self::Rgba8Uint
            | Self::Rgb10a2Uint
            | Self::Rg32Uint
            | Self::Rgba16Uint
            | Self::Rgba32Uint
            | Self::Stencil8 => TextureSampleType::Uint,
            Self::R8Sint
            | Self::R16Sint
            | Self::Rg8Sint
            | Self::R32Sint
            | Self::Rg16Sint
            | Self::Rgba8Sint
            | Self::Rg32Sint
            | Self::Rgba16Sint
            | Self::Rgba32Sint => TextureSampleType::Sint,
            Self::Depth16Unorm
            | Self::Depth24Plus
            | Self::Depth24PlusStencil8
            | Self::Depth32Float
            | Self::Depth32FloatStencil8 => TextureSampleType::Depth,
            Self::R32Float | Self::Rg32Float | Self::Rgba32Float => TextureSampleType::Float {
                filterable: features.contains(GpuFeatureName::Float32Filterable),
            },
            _ => TextureSampleType::Float { filterable: true },
        }
    }

    /// Returns true if this format can be used as a render attachment.
    pub fn is_renderable(self, features: &GpuFeatureSet) -> bool {
        if self.is_compressed() {
            return false;
        }
        match self {
            Self::R8Snorm
            | Self::Rg8Snorm
            | Self::Rgba8Snorm
            | Self::Rgb9e5Ufloat => false,
            Self::Rg11b10Ufloat => features.contains(GpuFeatureName::Rg11b10UfloatRenderable),
            _ => true,
        }
    }

    /// Returns true if this color format supports hardware/software blending.
    pub fn is_blendable(self, features: &GpuFeatureSet) -> bool {
        if !self.is_renderable(features) || self.is_depth_stencil() {
            return false;
        }
        match self {
            Self::R8Uint
            | Self::R8Sint
            | Self::R16Uint
            | Self::R16Sint
            | Self::Rg8Uint
            | Self::Rg8Sint
            | Self::R32Uint
            | Self::R32Sint
            | Self::Rg16Uint
            | Self::Rg16Sint
            | Self::Rgba8Uint
            | Self::Rgba8Sint
            | Self::Rgb10a2Uint
            | Self::Rg32Uint
            | Self::Rg32Sint
            | Self::Rgba16Uint
            | Self::Rgba16Sint
            | Self::Rgba32Uint
            | Self::Rgba32Sint => false,
            Self::R32Float | Self::Rg32Float | Self::Rgba32Float => {
                features.contains(GpuFeatureName::Float32Blendable)
            }
            _ => true,
        }
    }

    /// Returns true if this format can be bound as a storage texture.
    pub fn is_storage_compatible(self, features: &GpuFeatureSet) -> bool {
        match self {
            Self::Rgba8Unorm
            | Self::Rgba8Snorm
            | Self::Rgba8Uint
            | Self::Rgba8Sint
            | Self::Rgba16Uint
            | Self::Rgba16Sint
            | Self::Rgba16Float
            | Self::R32Uint
            | Self::R32Sint
            | Self::R32Float
            | Self::Rg32Uint
            | Self::Rg32Sint
            | Self::Rg32Float
            | Self::Rgba32Uint
            | Self::Rgba32Sint
            | Self::Rgba32Float => true,
            Self::Bgra8Unorm => features.contains(GpuFeatureName::Bgra8UnormStorage),
            _ => false,
        }
    }

    /// Returns true if `self` and `other` are sRGB/linear view-format siblings.
    pub const fn is_view_format_compatible(self, other: Self) -> bool {
        if self as u32 == other as u32 {
            return true;
        }
        matches!(
            (self, other),
            (Self::Rgba8Unorm, Self::Rgba8UnormSrgb)
                | (Self::Rgba8UnormSrgb, Self::Rgba8Unorm)
                | (Self::Bgra8Unorm, Self::Bgra8UnormSrgb)
                | (Self::Bgra8UnormSrgb, Self::Bgra8Unorm)
                | (Self::Bc1RgbaUnorm, Self::Bc1RgbaUnormSrgb)
                | (Self::Bc1RgbaUnormSrgb, Self::Bc1RgbaUnorm)
                | (Self::Bc2RgbaUnorm, Self::Bc2RgbaUnormSrgb)
                | (Self::Bc2RgbaUnormSrgb, Self::Bc2RgbaUnorm)
                | (Self::Bc3RgbaUnorm, Self::Bc3RgbaUnormSrgb)
                | (Self::Bc3RgbaUnormSrgb, Self::Bc3RgbaUnorm)
                | (Self::Bc7RgbaUnorm, Self::Bc7RgbaUnormSrgb)
                | (Self::Bc7RgbaUnormSrgb, Self::Bc7RgbaUnorm)
        )
    }

    /// Color attachment byte cost per sample for `max_color_attachment_bytes_per_sample`.
    pub const fn color_target_byte_cost(self) -> u32 {
        match self {
            Self::R8Unorm | Self::R8Uint | Self::R8Sint => 1,
            Self::R16Uint | Self::R16Sint | Self::R16Float | Self::Rg8Unorm | Self::Rg8Uint
            | Self::Rg8Sint => 2,
            Self::R32Uint
            | Self::R32Sint
            | Self::R32Float
            | Self::Rg16Uint
            | Self::Rg16Sint
            | Self::Rg16Float
            | Self::Rgba8Unorm
            | Self::Rgba8UnormSrgb
            | Self::Rgba8Uint
            | Self::Rgba8Sint
            | Self::Bgra8Unorm
            | Self::Bgra8UnormSrgb
            | Self::Rgb10a2Uint
            | Self::Rgb10a2Unorm
            | Self::Rg11b10Ufloat => 4,
            Self::Rg32Uint
            | Self::Rg32Sint
            | Self::Rg32Float
            | Self::Rgba16Uint
            | Self::Rgba16Sint
            | Self::Rgba16Float => 8,
            Self::Rgba32Uint | Self::Rgba32Sint | Self::Rgba32Float => 16,
            _ => 0,
        }
    }

    /// Encodes a linear RGBA `[f32; 4]` value into `dst` bytes for this format.
    /// `dst.len()` must be at least `self.bytes_per_block() as usize`.
    pub fn encode_rgba_f32(self, rgba: [f32; 4], dst: &mut [u8]) {
        let clamp_u8 = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
        let clamp_i8 = |v: f32| -> u8 { (v.clamp(-1.0, 1.0) * 127.0).round() as i8 as u8 };
        match self {
            Self::Rgba8Unorm => {
                dst[0] = clamp_u8(rgba[0]);
                dst[1] = clamp_u8(rgba[1]);
                dst[2] = clamp_u8(rgba[2]);
                dst[3] = clamp_u8(rgba[3]);
            }
            Self::Rgba8UnormSrgb => {
                dst[0] = clamp_u8(linear_to_srgb(rgba[0]));
                dst[1] = clamp_u8(linear_to_srgb(rgba[1]));
                dst[2] = clamp_u8(linear_to_srgb(rgba[2]));
                dst[3] = clamp_u8(rgba[3]);
            }
            Self::Bgra8Unorm => {
                dst[0] = clamp_u8(rgba[2]);
                dst[1] = clamp_u8(rgba[1]);
                dst[2] = clamp_u8(rgba[0]);
                dst[3] = clamp_u8(rgba[3]);
            }
            Self::Bgra8UnormSrgb => {
                dst[0] = clamp_u8(linear_to_srgb(rgba[2]));
                dst[1] = clamp_u8(linear_to_srgb(rgba[1]));
                dst[2] = clamp_u8(linear_to_srgb(rgba[0]));
                dst[3] = clamp_u8(rgba[3]);
            }
            Self::Rgba8Snorm => {
                dst[0] = clamp_i8(rgba[0]);
                dst[1] = clamp_i8(rgba[1]);
                dst[2] = clamp_i8(rgba[2]);
                dst[3] = clamp_i8(rgba[3]);
            }
            Self::Rgba8Uint => {
                dst[0] = rgba[0].clamp(0.0, 255.0) as u8;
                dst[1] = rgba[1].clamp(0.0, 255.0) as u8;
                dst[2] = rgba[2].clamp(0.0, 255.0) as u8;
                dst[3] = rgba[3].clamp(0.0, 255.0) as u8;
            }
            Self::Rgba8Sint => {
                dst[0] = rgba[0].clamp(-128.0, 127.0) as i8 as u8;
                dst[1] = rgba[1].clamp(-128.0, 127.0) as i8 as u8;
                dst[2] = rgba[2].clamp(-128.0, 127.0) as i8 as u8;
                dst[3] = rgba[3].clamp(-128.0, 127.0) as i8 as u8;
            }
            Self::R8Unorm => {
                dst[0] = clamp_u8(rgba[0]);
            }
            Self::R8Snorm => {
                dst[0] = clamp_i8(rgba[0]);
            }
            Self::R8Uint => {
                dst[0] = rgba[0].clamp(0.0, 255.0) as u8;
            }
            Self::R8Sint => {
                dst[0] = rgba[0].clamp(-128.0, 127.0) as i8 as u8;
            }
            Self::Rg8Unorm => {
                dst[0] = clamp_u8(rgba[0]);
                dst[1] = clamp_u8(rgba[1]);
            }
            Self::Rg8Snorm => {
                dst[0] = clamp_i8(rgba[0]);
                dst[1] = clamp_i8(rgba[1]);
            }
            Self::R32Float => {
                dst[0..4].copy_from_slice(&rgba[0].to_le_bytes());
            }
            Self::R32Uint => {
                dst[0..4].copy_from_slice(&(rgba[0].max(0.0) as u32).to_le_bytes());
            }
            Self::R32Sint => {
                dst[0..4].copy_from_slice(&(rgba[0] as i32).to_le_bytes());
            }
            Self::Rg32Float => {
                dst[0..4].copy_from_slice(&rgba[0].to_le_bytes());
                dst[4..8].copy_from_slice(&rgba[1].to_le_bytes());
            }
            Self::Rgba16Float => {
                dst[0..2].copy_from_slice(&f32_to_f16(rgba[0]).to_le_bytes());
                dst[2..4].copy_from_slice(&f32_to_f16(rgba[1]).to_le_bytes());
                dst[4..6].copy_from_slice(&f32_to_f16(rgba[2]).to_le_bytes());
                dst[6..8].copy_from_slice(&f32_to_f16(rgba[3]).to_le_bytes());
            }
            Self::Rgba32Float => {
                dst[0..4].copy_from_slice(&rgba[0].to_le_bytes());
                dst[4..8].copy_from_slice(&rgba[1].to_le_bytes());
                dst[8..12].copy_from_slice(&rgba[2].to_le_bytes());
                dst[12..16].copy_from_slice(&rgba[3].to_le_bytes());
            }
            Self::Rgb10a2Unorm => {
                let r = (rgba[0].clamp(0.0, 1.0) * 1023.0).round() as u32;
                let g = (rgba[1].clamp(0.0, 1.0) * 1023.0).round() as u32;
                let b = (rgba[2].clamp(0.0, 1.0) * 1023.0).round() as u32;
                let a = (rgba[3].clamp(0.0, 1.0) * 3.0).round() as u32;
                let packed = (r & 0x3FF) | ((g & 0x3FF) << 10) | ((b & 0x3FF) << 20) | ((a & 0x3) << 30);
                dst[0..4].copy_from_slice(&packed.to_le_bytes());
            }
            Self::Depth32Float | Self::Depth24Plus => {
                dst[0..4].copy_from_slice(&rgba[0].clamp(0.0, 1.0).to_le_bytes());
            }
            Self::Depth16Unorm => {
                let d = (rgba[0].clamp(0.0, 1.0) * 65535.0).round() as u16;
                dst[0..2].copy_from_slice(&d.to_le_bytes());
            }
            Self::Stencil8 => {
                dst[0] = rgba[0].clamp(0.0, 255.0) as u8;
            }
            Self::Depth24PlusStencil8 => {
                let d24 = (rgba[0].clamp(0.0, 1.0) * 16_777_215.0).round() as u32;
                let s8 = rgba[1].clamp(0.0, 255.0) as u32;
                let packed = (d24 & 0x00FF_FFFF) | ((s8 & 0xFF) << 24);
                dst[0..4].copy_from_slice(&packed.to_le_bytes());
            }
            Self::Depth32FloatStencil8 => {
                dst[0..4].copy_from_slice(&rgba[0].clamp(0.0, 1.0).to_le_bytes());
                dst[4] = rgba[1].clamp(0.0, 255.0) as u8;
                dst[5] = 0;
                dst[6] = 0;
                dst[7] = 0;
            }
            _ => {
                let n = self.bytes_per_block() as usize;
                for b in dst.iter_mut().take(n) {
                    *b = 0;
                }
            }
        }
    }

    /// Decodes a texel from `src` bytes into a linear RGBA `[f32; 4]`.
    pub fn decode_rgba_f32(self, src: &[u8]) -> [f32; 4] {
        match self {
            Self::Rgba8Unorm => [
                src[0] as f32 / 255.0,
                src[1] as f32 / 255.0,
                src[2] as f32 / 255.0,
                src[3] as f32 / 255.0,
            ],
            Self::Rgba8UnormSrgb => [
                srgb_to_linear(src[0] as f32 / 255.0),
                srgb_to_linear(src[1] as f32 / 255.0),
                srgb_to_linear(src[2] as f32 / 255.0),
                src[3] as f32 / 255.0,
            ],
            Self::Bgra8Unorm => [
                src[2] as f32 / 255.0,
                src[1] as f32 / 255.0,
                src[0] as f32 / 255.0,
                src[3] as f32 / 255.0,
            ],
            Self::Bgra8UnormSrgb => [
                srgb_to_linear(src[2] as f32 / 255.0),
                srgb_to_linear(src[1] as f32 / 255.0),
                srgb_to_linear(src[0] as f32 / 255.0),
                src[3] as f32 / 255.0,
            ],
            Self::Rgba8Snorm => [
                ((src[0] as i8) as f32 / 127.0).clamp(-1.0, 1.0),
                ((src[1] as i8) as f32 / 127.0).clamp(-1.0, 1.0),
                ((src[2] as i8) as f32 / 127.0).clamp(-1.0, 1.0),
                ((src[3] as i8) as f32 / 127.0).clamp(-1.0, 1.0),
            ],
            Self::Rgba8Uint => [src[0] as f32, src[1] as f32, src[2] as f32, src[3] as f32],
            Self::Rgba8Sint => [
                (src[0] as i8) as f32,
                (src[1] as i8) as f32,
                (src[2] as i8) as f32,
                (src[3] as i8) as f32,
            ],
            Self::R8Unorm => [src[0] as f32 / 255.0, 0.0, 0.0, 1.0],
            Self::R8Snorm => [((src[0] as i8) as f32 / 127.0).clamp(-1.0, 1.0), 0.0, 0.0, 1.0],
            Self::R8Uint => [src[0] as f32, 0.0, 0.0, 1.0],
            Self::R8Sint => [(src[0] as i8) as f32, 0.0, 0.0, 1.0],
            Self::Rg8Unorm => [src[0] as f32 / 255.0, src[1] as f32 / 255.0, 0.0, 1.0],
            Self::Rg8Snorm => [
                ((src[0] as i8) as f32 / 127.0).clamp(-1.0, 1.0),
                ((src[1] as i8) as f32 / 127.0).clamp(-1.0, 1.0),
                0.0,
                1.0,
            ],
            Self::R32Float => {
                let r = f32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                [r, 0.0, 0.0, 1.0]
            }
            Self::R32Uint => {
                let r = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                [r as f32, 0.0, 0.0, 1.0]
            }
            Self::R32Sint => {
                let r = i32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                [r as f32, 0.0, 0.0, 1.0]
            }
            Self::Rg32Float => {
                let r = f32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                let g = f32::from_le_bytes([src[4], src[5], src[6], src[7]]);
                [r, g, 0.0, 1.0]
            }
            Self::Rgba16Float => [
                f16_to_f32(u16::from_le_bytes([src[0], src[1]])),
                f16_to_f32(u16::from_le_bytes([src[2], src[3]])),
                f16_to_f32(u16::from_le_bytes([src[4], src[5]])),
                f16_to_f32(u16::from_le_bytes([src[6], src[7]])),
            ],
            Self::Rgba32Float => [
                f32::from_le_bytes([src[0], src[1], src[2], src[3]]),
                f32::from_le_bytes([src[4], src[5], src[6], src[7]]),
                f32::from_le_bytes([src[8], src[9], src[10], src[11]]),
                f32::from_le_bytes([src[12], src[13], src[14], src[15]]),
            ],
            Self::Rgb10a2Unorm => {
                let packed = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                [
                    (packed & 0x3FF) as f32 / 1023.0,
                    ((packed >> 10) & 0x3FF) as f32 / 1023.0,
                    ((packed >> 20) & 0x3FF) as f32 / 1023.0,
                    ((packed >> 30) & 0x3) as f32 / 3.0,
                ]
            }
            Self::Depth32Float | Self::Depth24Plus => {
                let d = f32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                [d, 0.0, 0.0, 1.0]
            }
            Self::Depth16Unorm => {
                let d = u16::from_le_bytes([src[0], src[1]]) as f32 / 65535.0;
                [d, 0.0, 0.0, 1.0]
            }
            Self::Stencil8 => [src[0] as f32, 0.0, 0.0, 1.0],
            Self::Depth24PlusStencil8 => {
                let packed = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                let d = (packed & 0x00FF_FFFF) as f32 / 16_777_215.0;
                let s = ((packed >> 24) & 0xFF) as f32;
                [d, s, 0.0, 1.0]
            }
            Self::Depth32FloatStencil8 => {
                let d = f32::from_le_bytes([src[0], src[1], src[2], src[3]]);
                let s = src[4] as f32;
                [d, s, 0.0, 1.0]
            }
            _ => [0.0, 0.0, 0.0, 1.0],
        }
    }
}

/// Converts a linear `[0.0, 1.0]` component to sRGB space.
#[inline]
pub fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Converts an sRGB `[0.0, 1.0]` component to linear space.
#[inline]
pub fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts an IEEE 754 binary16 (half-float) bit pattern to `f32`.
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits as u32) & 0x8000) << 16;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let mant = (bits & 0x03FF) as u32;
    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        let mut m = mant;
        let mut e = 127 - 14;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        m &= 0x03FF;
        f32::from_bits(sign | (e << 23) | (m << 13))
    } else if exp == 31 {
        f32::from_bits(sign | 0x7F80_0000 | (mant << 13))
    } else {
        let e = exp + (127 - 15);
        f32::from_bits(sign | (e << 23) | (mant << 13))
    }
}

/// Converts an `f32` to IEEE 754 binary16 (half-float) bits.
pub fn f32_to_f16(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;
    if exp == 255 {
        if mant != 0 {
            return sign | 0x7E00;
        }
        return sign | 0x7C00;
    }
    let half_exp = exp - 127 + 15;
    if half_exp >= 31 {
        return sign | 0x7C00;
    }
    if half_exp <= 0 {
        if half_exp < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - half_exp + 13);
        return sign | (m as u16);
    }
    sign | ((half_exp as u16) << 10) | ((mant >> 13) as u16)
}

/// Computed byte layout for a single mip level of a texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubresourceLayout {
    pub mip_level: u32,
    pub extent: Extent3d,
    pub blocks_per_row: u32,
    pub rows_per_image: u32,
    pub tight_bytes_per_row: u32,
    pub aligned_bytes_per_row: u32,
    pub slice_byte_size: u64,
    pub total_byte_size: u64,
}

/// Buffer-texture copy memory layout (`GPUTexelCopyBufferLayout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TexelCopyBufferLayout {
    pub offset: u64,
    pub bytes_per_row: Option<u32>,
    pub rows_per_image: Option<u32>,
}

/// W3C WebGPU mip-chain and buffer-texture copy alignment calculator.
pub struct MipLevelCalculator;

impl MipLevelCalculator {
    /// Returns the maximum valid mip level count for a texture of `dimension` and `size`.
    pub const fn max_mip_level_count(dimension: TextureDimension, size: Extent3d) -> u32 {
        let max_dim = match dimension {
            TextureDimension::D1 => size.width,
            TextureDimension::D2 => {
                if size.width > size.height {
                    size.width
                } else {
                    size.height
                }
            }
            TextureDimension::D3 => {
                let xy = if size.width > size.height {
                    size.width
                } else {
                    size.height
                };
                if xy > size.depth_or_array_layers {
                    xy
                } else {
                    size.depth_or_array_layers
                }
            }
        };
        if max_dim == 0 {
            0
        } else {
            32 - max_dim.leading_zeros()
        }
    }

    /// Computes the extent of `mip_level` for a texture with `dimension` and `base_size`.
    pub const fn mip_extent(
        dimension: TextureDimension,
        base_size: Extent3d,
        mip_level: u32,
    ) -> Extent3d {
        let shift = if mip_level >= 32 { 31 } else { mip_level };
        let w_raw = base_size.width >> shift;
        let w = if w_raw > 1 { w_raw } else { 1 };
        let h = match dimension {
            TextureDimension::D1 => 1,
            TextureDimension::D2 | TextureDimension::D3 => {
                let h_raw = base_size.height >> shift;
                if h_raw > 1 { h_raw } else { 1 }
            }
        };
        let d = match dimension {
            TextureDimension::D1 => 1,
            TextureDimension::D2 => base_size.depth_or_array_layers,
            TextureDimension::D3 => {
                let d_raw = base_size.depth_or_array_layers >> shift;
                if d_raw > 1 { d_raw } else { 1 }
            }
        };
        Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: d,
        }
    }

    /// Validates that `mip_level_count` is within `[1, max_mip_level_count]`.
    pub fn validate_mip_level_count(
        dimension: TextureDimension,
        size: Extent3d,
        mip_level_count: u32,
    ) -> Result<(), GpuError> {
        let max_mips = Self::max_mip_level_count(dimension, size);
        if mip_level_count == 0 || mip_level_count > max_mips {
            return Err(GpuError::validation(format!(
                "mip_level_count ({mip_level_count}) must be in 1..={max_mips} for size {}x{}x{}",
                size.width, size.height, size.depth_or_array_layers
            )));
        }
        Ok(())
    }

    /// Aligns `value` upward to the next multiple of `alignment` (power of two).
    #[inline]
    pub const fn align_up(value: u32, alignment: u32) -> u32 {
        let mask = alignment - 1;
        value.saturating_add(mask) & !mask
    }

    /// Computes the tight and 256-byte-aligned byte layout for a given mip level.
    pub fn subresource_byte_layout(
        format: TextureFormat,
        dimension: TextureDimension,
        base_size: Extent3d,
        mip_level: u32,
    ) -> SubresourceLayout {
        let extent = Self::mip_extent(dimension, base_size, mip_level);
        let (bw, bh) = format.block_dimensions();
        let blocks_per_row = extent.width.div_ceil(bw);
        let rows_per_image = extent.height.div_ceil(bh);
        let bpb = format.bytes_per_block();
        let tight_bytes_per_row = blocks_per_row.saturating_mul(bpb);
        let aligned_bytes_per_row = Self::align_up(tight_bytes_per_row, COPY_BYTES_PER_ROW_ALIGNMENT);
        let slice_byte_size = (tight_bytes_per_row as u64).saturating_mul(rows_per_image as u64);
        let total_byte_size =
            slice_byte_size.saturating_mul(extent.depth_or_array_layers as u64);
        SubresourceLayout {
            mip_level,
            extent,
            blocks_per_row,
            rows_per_image,
            tight_bytes_per_row,
            aligned_bytes_per_row,
            slice_byte_size,
            total_byte_size,
        }
    }

    /// Computes the total tight byte size across all mip levels of a texture.
    pub fn total_texture_byte_size(
        format: TextureFormat,
        dimension: TextureDimension,
        base_size: Extent3d,
        mip_level_count: u32,
    ) -> u64 {
        let mut total = 0u64;
        for mip in 0..mip_level_count {
            let layout = Self::subresource_byte_layout(format, dimension, base_size, mip);
            total = total.saturating_add(layout.total_byte_size);
        }
        total
    }

    /// Validates a buffer-to-texture or texture-to-buffer copy per W3C WebGPU spec rules,
    /// returning `(effective_bytes_per_row, effective_rows_per_image, bytes_per_block)`.
    #[allow(clippy::too_many_arguments)]
    pub fn validate_buffer_texture_copy(
        buffer_size: u64,
        layout: TexelCopyBufferLayout,
        format: TextureFormat,
        dimension: TextureDimension,
        texture_size: Extent3d,
        mip_level_count: u32,
        mip_level: u32,
        origin: Origin3d,
        copy_size: Extent3d,
        aspect: TextureAspect,
        require_row_alignment: bool,
    ) -> Result<(u32, u32, u32), GpuError> {
        if mip_level >= mip_level_count {
            return Err(GpuError::validation(format!(
                "Copy mip_level ({mip_level}) >= texture mip_level_count ({mip_level_count})"
            )));
        }
        let bpb = format.aspect_copy_bytes_per_block(aspect).ok_or_else(|| {
            GpuError::validation(format!(
                "Format {:?} with aspect {:?} is not copy-compatible",
                format, aspect
            ))
        })?;
        let (bw, bh) = format.block_dimensions();
        if !origin.x.is_multiple_of(bw) || !origin.y.is_multiple_of(bh) {
            return Err(GpuError::validation(format!(
                "Copy origin ({}, {}) must be aligned to block dimensions ({}, {})",
                origin.x, origin.y, bw, bh
            )));
        }
        if !copy_size.width.is_multiple_of(bw) || !copy_size.height.is_multiple_of(bh) {
            return Err(GpuError::validation(format!(
                "Copy size ({}x{}) must be aligned to block dimensions ({}, {})",
                copy_size.width, copy_size.height, bw, bh
            )));
        }

        let mip_ext = Self::mip_extent(dimension, texture_size, mip_level);
        if origin.x.saturating_add(copy_size.width) > mip_ext.width
            || origin.y.saturating_add(copy_size.height) > mip_ext.height
            || origin.z.saturating_add(copy_size.depth_or_array_layers)
                > mip_ext.depth_or_array_layers
        {
            return Err(GpuError::validation(format!(
                "Copy region origin({},{},{}) + size({}x{}x{}) exceeds mip {} extent ({}x{}x{})",
                origin.x,
                origin.y,
                origin.z,
                copy_size.width,
                copy_size.height,
                copy_size.depth_or_array_layers,
                mip_level,
                mip_ext.width,
                mip_ext.height,
                mip_ext.depth_or_array_layers
            )));
        }

        if copy_size.is_empty() {
            if layout.offset > buffer_size {
                return Err(GpuError::validation(format!(
                    "Copy buffer offset ({}) exceeds buffer size ({})",
                    layout.offset, buffer_size
                )));
            }
            return Ok((0, 0, bpb));
        }

        let offset_align = if format.is_depth_stencil() {
            4u64
        } else {
            bpb as u64
        };
        if require_row_alignment && !layout.offset.is_multiple_of(offset_align) {
            return Err(GpuError::validation(format!(
                "Copy buffer offset ({}) must be a multiple of {} bytes for format {:?}",
                layout.offset, offset_align, format
            )));
        }

        let blocks_per_row = copy_size.width / bw;
        let block_rows = copy_size.height / bh;
        let bytes_in_last_row = blocks_per_row.saturating_mul(bpb);

        let bytes_per_row = match layout.bytes_per_row {
            Some(bpr) => {
                if require_row_alignment && !bpr.is_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT) {
                    return Err(GpuError::validation(format!(
                        "bytes_per_row ({bpr}) must be a multiple of {COPY_BYTES_PER_ROW_ALIGNMENT}"
                    )));
                }
                if bpr < bytes_in_last_row {
                    return Err(GpuError::validation(format!(
                        "bytes_per_row ({bpr}) is smaller than required row size ({bytes_in_last_row})"
                    )));
                }
                bpr
            }
            None => {
                if block_rows > 1 || copy_size.depth_or_array_layers > 1 {
                    return Err(GpuError::validation(
                        "bytes_per_row must be specified when copying more than 1 row or layer",
                    ));
                }
                bytes_in_last_row
            }
        };

        let rows_per_image = match layout.rows_per_image {
            Some(rpi) => {
                if rpi < block_rows {
                    return Err(GpuError::validation(format!(
                        "rows_per_image ({rpi}) is smaller than copy height in blocks ({block_rows})"
                    )));
                }
                rpi
            }
            None => {
                if copy_size.depth_or_array_layers > 1 {
                    return Err(GpuError::validation(
                        "rows_per_image must be specified when depth_or_array_layers > 1",
                    ));
                }
                block_rows
            }
        };

        let bytes_per_image = (bytes_per_row as u64).saturating_mul(rows_per_image as u64);
        let full_images = (copy_size.depth_or_array_layers - 1) as u64;
        let last_image_rows = (block_rows - 1) as u64;
        let required_bytes = full_images
            .saturating_mul(bytes_per_image)
            .saturating_add(last_image_rows.saturating_mul(bytes_per_row as u64))
            .saturating_add(bytes_in_last_row as u64);

        let end = layout
            .offset
            .checked_add(required_bytes)
            .ok_or_else(|| GpuError::validation("Buffer-texture copy byte range overflow"))?;
        if end > buffer_size {
            return Err(GpuError::validation(format!(
                "Buffer-texture copy requires {end} bytes (offset {} + {required_bytes}), exceeding buffer size {buffer_size}",
                layout.offset
            )));
        }

        Ok((bytes_per_row, rows_per_image, bpb))
    }
}

// ============================================================================
// Section 4: Buffers, Textures, Views & Samplers
// ============================================================================

/// Buffer usage flags (`GPUBufferUsageFlags`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BufferUsage(u32);

impl BufferUsage {
    pub const NONE: Self = Self(0);
    pub const MAP_READ: Self = Self(0x0001);
    pub const MAP_WRITE: Self = Self(0x0002);
    pub const COPY_SRC: Self = Self(0x0004);
    pub const COPY_DST: Self = Self(0x0008);
    pub const INDEX: Self = Self(0x0010);
    pub const VERTEX: Self = Self(0x0020);
    pub const UNIFORM: Self = Self(0x0040);
    pub const STORAGE: Self = Self(0x0080);
    pub const INDIRECT: Self = Self(0x0100);
    pub const QUERY_RESOLVE: Self = Self(0x0200);

    const ALL_KNOWN: u32 = 0x03FF;

    /// Creates a `BufferUsage` from raw bits.
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Returns the raw bit value.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns true if no usage flags are set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns true if `self` contains all bits of `other`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns true if `self` shares any bit with `other`.
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Bitwise union of two usage flag sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Validates W3C WebGPU buffer usage compatibility rules:
    /// - Usage must be non-empty and contain only known bits.
    /// - `MAP_READ` may only be combined with `COPY_DST`.
    /// - `MAP_WRITE` may only be combined with `COPY_SRC`.
    pub fn validate(self) -> Result<(), GpuError> {
        if self.is_empty() {
            return Err(GpuError::validation("Buffer usage must not be empty"));
        }
        if (self.0 & !Self::ALL_KNOWN) != 0 {
            return Err(GpuError::validation(format!(
                "Buffer usage contains unknown flag bits: {:#x}",
                self.0 & !Self::ALL_KNOWN
            )));
        }
        if self.contains(Self::MAP_READ) && (self.0 & !(Self::MAP_READ.0 | Self::COPY_DST.0)) != 0 {
            return Err(GpuError::validation(
                "BufferUsage::MAP_READ may only be combined with BufferUsage::COPY_DST",
            ));
        }
        if self.contains(Self::MAP_WRITE) && (self.0 & !(Self::MAP_WRITE.0 | Self::COPY_SRC.0)) != 0
        {
            return Err(GpuError::validation(
                "BufferUsage::MAP_WRITE may only be combined with BufferUsage::COPY_SRC",
            ));
        }
        Ok(())
    }
}

/// Buffer mapping state (`GPUBufferMapState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BufferMapState {
    Unmapped,
    Pending,
    Mapped,
}

/// Buffer map mode (`GPUMapMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MapMode {
    Read,
    Write,
}

/// Descriptor for creating a `GpuBuffer` (`GPUBufferDescriptor`).
#[derive(Debug, Clone)]
pub struct BufferDescriptor {
    pub label: Option<String>,
    pub size: u64,
    pub usage: BufferUsage,
    pub mapped_at_creation: bool,
}

/// WebGPU buffer object (`GPUBuffer`) with full mapping state machine.
#[derive(Debug, Clone)]
pub struct GpuBuffer {
    id: BufferId,
    label: Option<String>,
    size: u64,
    usage: BufferUsage,
    map_state: BufferMapState,
    map_mode: Option<MapMode>,
    mapped_at_creation_active: bool,
    mapped_range: Option<(u64, u64)>,
    active_subranges: Vec<(u64, u64)>,
    destroyed: bool,
    data: Vec<u8>,
}

impl GpuBuffer {
    pub(crate) fn new_validated(
        id: BufferId,
        desc: &BufferDescriptor,
        limits: &GpuLimits,
    ) -> Result<Self, GpuError> {
        desc.usage.validate()?;
        if desc.size > limits.max_buffer_size {
            return Err(GpuError::validation(format!(
                "Buffer size ({}) exceeds device max_buffer_size ({})",
                desc.size, limits.max_buffer_size
            )));
        }
        if desc.mapped_at_creation && !desc.size.is_multiple_of(MAP_SIZE_ALIGNMENT) {
            return Err(GpuError::validation(format!(
                "Buffer with mapped_at_creation=true must have size ({}) be a multiple of {MAP_SIZE_ALIGNMENT}",
                desc.size
            )));
        }
        let alloc_size = usize::try_from(desc.size).map_err(|_| {
            GpuError::out_of_memory(format!(
                "Buffer size ({}) cannot be allocated in host memory",
                desc.size
            ))
        })?;
        let mut data = Vec::new();
        data.try_reserve_exact(alloc_size).map_err(|_| {
            GpuError::out_of_memory(format!("Out of memory allocating {alloc_size}-byte buffer"))
        })?;
        data.resize(alloc_size, 0);

        let (map_state, map_mode, mapped_range) = if desc.mapped_at_creation {
            (
                BufferMapState::Mapped,
                Some(MapMode::Write),
                Some((0, desc.size)),
            )
        } else {
            (BufferMapState::Unmapped, None, None)
        };

        Ok(Self {
            id,
            label: desc.label.clone(),
            size: desc.size,
            usage: desc.usage,
            map_state,
            map_mode,
            mapped_at_creation_active: desc.mapped_at_creation,
            mapped_range,
            active_subranges: Vec::new(),
            destroyed: false,
            data,
        })
    }

    /// Returns this buffer's unique identifier.
    pub const fn id(&self) -> BufferId {
        self.id
    }

    /// Returns the optional debug label.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Returns the buffer size in bytes.
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// Returns the buffer usage flags.
    pub const fn usage(&self) -> BufferUsage {
        self.usage
    }

    /// Returns the current `BufferMapState`.
    pub const fn map_state(&self) -> BufferMapState {
        self.map_state
    }

    /// Returns true if `destroy()` has been called on this buffer.
    pub const fn is_destroyed(&self) -> bool {
        self.destroyed
    }

    /// Initiates an asynchronous map operation (`buffer.mapAsync(mode, offset, size)`).
    /// Transitions `Unmapped -> Pending`. Call `complete_pending_map()` to transition
    /// `Pending -> Mapped`, or use `map_sync()` for immediate completion.
    pub fn map_async(
        &mut self,
        mode: MapMode,
        offset: u64,
        size: Option<u64>,
    ) -> Result<(), GpuError> {
        if self.destroyed {
            return Err(GpuError::validation(format!(
                "Cannot map destroyed buffer {}",
                self.id
            )));
        }
        if self.map_state != BufferMapState::Unmapped {
            return Err(GpuError::validation(format!(
                "Cannot map buffer {} while in state {:?}",
                self.id, self.map_state
            )));
        }
        match mode {
            MapMode::Read if !self.usage.contains(BufferUsage::MAP_READ) => {
                return Err(GpuError::validation(format!(
                    "Buffer {} lacks BufferUsage::MAP_READ for MapMode::Read",
                    self.id
                )));
            }
            MapMode::Write if !self.usage.contains(BufferUsage::MAP_WRITE) => {
                return Err(GpuError::validation(format!(
                    "Buffer {} lacks BufferUsage::MAP_WRITE for MapMode::Write",
                    self.id
                )));
            }
            _ => {}
        }
        if !offset.is_multiple_of(MAP_OFFSET_ALIGNMENT) {
            return Err(GpuError::validation(format!(
                "map_async offset ({offset}) must be a multiple of {MAP_OFFSET_ALIGNMENT}"
            )));
        }
        if offset > self.size {
            return Err(GpuError::validation(format!(
                "map_async offset ({offset}) exceeds buffer size ({})",
                self.size
            )));
        }
        let range_size = size.unwrap_or(self.size - offset);
        if !range_size.is_multiple_of(MAP_SIZE_ALIGNMENT) {
            return Err(GpuError::validation(format!(
                "map_async size ({range_size}) must be a multiple of {MAP_SIZE_ALIGNMENT}"
            )));
        }
        let end = offset
            .checked_add(range_size)
            .ok_or_else(|| GpuError::validation("map_async offset + size overflow"))?;
        if end > self.size {
            return Err(GpuError::validation(format!(
                "map_async range [{offset}, {end}) exceeds buffer size ({})",
                self.size
            )));
        }

        self.map_state = BufferMapState::Pending;
        self.map_mode = Some(mode);
        self.mapped_range = Some((offset, end));
        self.active_subranges.clear();
        Ok(())
    }

    /// Completes a pending map operation (`Pending -> Mapped`).
    pub fn complete_pending_map(&mut self) -> Result<(), GpuError> {
        if self.destroyed {
            return Err(GpuError::validation(format!(
                "Cannot complete map on destroyed buffer {}",
                self.id
            )));
        }
        if self.map_state != BufferMapState::Pending {
            return Err(GpuError::validation(format!(
                "Buffer {} is in state {:?}, expected Pending",
                self.id, self.map_state
            )));
        }
        self.map_state = BufferMapState::Mapped;
        Ok(())
    }

    /// Convenience helper: runs `map_async` and immediately completes it (`Unmapped -> Mapped`).
    pub fn map_sync(
        &mut self,
        mode: MapMode,
        offset: u64,
        size: Option<u64>,
    ) -> Result<(), GpuError> {
        self.map_async(mode, offset, size)?;
        self.complete_pending_map()
    }

    fn validate_mapped_subrange(&mut self, offset: u64, size: Option<u64>) -> Result<(usize, usize), GpuError> {
        if self.destroyed {
            return Err(GpuError::validation(format!(
                "Cannot call get_mapped_range on destroyed buffer {}",
                self.id
            )));
        }
        if self.map_state != BufferMapState::Mapped {
            return Err(GpuError::validation(format!(
                "Cannot call get_mapped_range on buffer {} in state {:?}",
                self.id, self.map_state
            )));
        }
        let (map_start, map_end) = self.mapped_range.ok_or_else(|| {
            GpuError::internal("Buffer in Mapped state without mapped_range")
        })?;
        if !offset.is_multiple_of(MAP_OFFSET_ALIGNMENT) {
            return Err(GpuError::validation(format!(
                "get_mapped_range offset ({offset}) must be a multiple of {MAP_OFFSET_ALIGNMENT}"
            )));
        }
        if offset < map_start || offset > map_end {
            return Err(GpuError::validation(format!(
                "get_mapped_range offset ({offset}) outside mapped range [{map_start}, {map_end})"
            )));
        }
        let range_size = size.unwrap_or(map_end - offset);
        if !range_size.is_multiple_of(MAP_SIZE_ALIGNMENT) {
            return Err(GpuError::validation(format!(
                "get_mapped_range size ({range_size}) must be a multiple of {MAP_SIZE_ALIGNMENT}"
            )));
        }
        let end = offset
            .checked_add(range_size)
            .ok_or_else(|| GpuError::validation("get_mapped_range offset + size overflow"))?;
        if end > map_end {
            return Err(GpuError::validation(format!(
                "get_mapped_range [{offset}, {end}) exceeds mapped range [{map_start}, {map_end})"
            )));
        }
        for &(a_start, a_end) in &self.active_subranges {
            if offset < a_end && a_start < end {
                return Err(GpuError::validation(format!(
                    "get_mapped_range [{offset}, {end}) overlaps existing mapped subrange [{a_start}, {a_end})"
                )));
            }
        }
        self.active_subranges.push((offset, end));
        Ok((offset as usize, end as usize))
    }

    /// Returns an immutable slice of a mapped range (`buffer.getMappedRange(offset, size)`).
    pub fn get_mapped_range(
        &mut self,
        offset: u64,
        size: Option<u64>,
    ) -> Result<&[u8], GpuError> {
        let (start, end) = self.validate_mapped_subrange(offset, size)?;
        Ok(&self.data[start..end])
    }

    /// Returns a mutable slice of a mapped range (requires `MapMode::Write` or `mapped_at_creation`).
    pub fn get_mapped_range_mut(
        &mut self,
        offset: u64,
        size: Option<u64>,
    ) -> Result<&mut [u8], GpuError> {
        if self.map_mode != Some(MapMode::Write) && !self.mapped_at_creation_active {
            return Err(GpuError::validation(format!(
                "Buffer {} is mapped read-only; cannot acquire mutable mapped range",
                self.id
            )));
        }
        let (start, end) = self.validate_mapped_subrange(offset, size)?;
        Ok(&mut self.data[start..end])
    }

    /// Unmaps the buffer (`buffer.unmap()`), invalidating all active mapped ranges.
    pub fn unmap(&mut self) -> Result<(), GpuError> {
        if self.destroyed {
            return Err(GpuError::validation(format!(
                "Cannot unmap destroyed buffer {}",
                self.id
            )));
        }
        self.map_state = BufferMapState::Unmapped;
        self.map_mode = None;
        self.mapped_at_creation_active = false;
        self.mapped_range = None;
        self.active_subranges.clear();
        Ok(())
    }

    /// Destroys the buffer (`buffer.destroy()`), releasing its backing storage.
    pub fn destroy(&mut self) {
        self.destroyed = true;
        self.map_state = BufferMapState::Unmapped;
        self.map_mode = None;
        self.mapped_at_creation_active = false;
        self.mapped_range = None;
        self.active_subranges.clear();
        self.data.clear();
    }

    /// Returns a read-only view of the raw backing bytes (for software execution & tests).
    pub fn raw_bytes(&self) -> &[u8] {
        &self.data
    }

    /// Returns a mutable view of the raw backing bytes (for software execution).
    pub(crate) fn raw_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
}

/// Texture usage flags (`GPUTextureUsageFlags`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TextureUsage(u32);

impl TextureUsage {
    pub const NONE: Self = Self(0);
    pub const COPY_SRC: Self = Self(0x01);
    pub const COPY_DST: Self = Self(0x02);
    pub const TEXTURE_BINDING: Self = Self(0x04);
    pub const STORAGE_BINDING: Self = Self(0x08);
    pub const RENDER_ATTACHMENT: Self = Self(0x10);

    const ALL_KNOWN: u32 = 0x1F;

    /// Creates from raw bits.
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Returns raw bits.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns true if empty.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns true if all bits in `other` are set.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Bitwise union.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Validates that usage flags are non-empty and contain only known bits.
    pub fn validate_basic(self) -> Result<(), GpuError> {
        if self.is_empty() {
            return Err(GpuError::validation("Texture usage must not be empty"));
        }
        if (self.0 & !Self::ALL_KNOWN) != 0 {
            return Err(GpuError::validation(format!(
                "Texture usage contains unknown flag bits: {:#x}",
                self.0 & !Self::ALL_KNOWN
            )));
        }
        Ok(())
    }
}

/// Descriptor for creating a `GpuTexture` (`GPUTextureDescriptor`).
#[derive(Debug, Clone)]
pub struct TextureDescriptor {
    pub label: Option<String>,
    pub size: Extent3d,
    pub mip_level_count: u32,
    pub sample_count: u32,
    pub dimension: TextureDimension,
    pub format: TextureFormat,
    pub usage: TextureUsage,
    pub view_formats: Vec<TextureFormat>,
}

/// WebGPU texture object (`GPUTexture`) with mip-chain backing storage.
#[derive(Debug, Clone)]
pub struct GpuTexture {
    id: TextureId,
    label: Option<String>,
    size: Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    dimension: TextureDimension,
    format: TextureFormat,
    usage: TextureUsage,
    view_formats: Vec<TextureFormat>,
    destroyed: bool,
    /// Per-mip backing byte buffers (`mips[mip_level]`).
    mips: Vec<Vec<u8>>,
}

impl GpuTexture {
    pub(crate) fn new_validated(
        id: TextureId,
        desc: &TextureDescriptor,
        limits: &GpuLimits,
        features: &GpuFeatureSet,
    ) -> Result<Self, GpuError> {
        desc.usage.validate_basic()?;
        if desc.size.is_empty() {
            return Err(GpuError::validation(format!(
                "Texture extent ({}x{}x{}) must have non-zero dimensions",
                desc.size.width, desc.size.height, desc.size.depth_or_array_layers
            )));
        }
        if let Some(req_feat) = desc.format.required_feature()
            && !features.contains(req_feat)
        {
            return Err(GpuError::validation(format!(
                "Texture format {:?} requires feature '{}'",
                desc.format, req_feat
            )));
        }
        match desc.dimension {
            TextureDimension::D1 => {
                if desc.size.width > limits.max_texture_dimension_1d {
                    return Err(GpuError::validation(format!(
                        "1D texture width ({}) exceeds max_texture_dimension_1d ({})",
                        desc.size.width, limits.max_texture_dimension_1d
                    )));
                }
                if desc.size.height != 1 || desc.size.depth_or_array_layers != 1 {
                    return Err(GpuError::validation(
                        "1D texture height and depth_or_array_layers must be 1",
                    ));
                }
                if desc.format.is_compressed() || desc.format.is_depth_stencil() {
                    return Err(GpuError::validation(format!(
                        "1D textures do not support format {:?}",
                        desc.format
                    )));
                }
            }
            TextureDimension::D2 => {
                if desc.size.width > limits.max_texture_dimension_2d
                    || desc.size.height > limits.max_texture_dimension_2d
                {
                    return Err(GpuError::validation(format!(
                        "2D texture size ({}x{}) exceeds max_texture_dimension_2d ({})",
                        desc.size.width, desc.size.height, limits.max_texture_dimension_2d
                    )));
                }
                if desc.size.depth_or_array_layers > limits.max_texture_array_layers {
                    return Err(GpuError::validation(format!(
                        "2D texture array layers ({}) exceeds max_texture_array_layers ({})",
                        desc.size.depth_or_array_layers, limits.max_texture_array_layers
                    )));
                }
            }
            TextureDimension::D3 => {
                if desc.size.width > limits.max_texture_dimension_3d
                    || desc.size.height > limits.max_texture_dimension_3d
                    || desc.size.depth_or_array_layers > limits.max_texture_dimension_3d
                {
                    return Err(GpuError::validation(format!(
                        "3D texture size ({}x{}x{}) exceeds max_texture_dimension_3d ({})",
                        desc.size.width,
                        desc.size.height,
                        desc.size.depth_or_array_layers,
                        limits.max_texture_dimension_3d
                    )));
                }
                if desc.format.is_depth_stencil() {
                    return Err(GpuError::validation(format!(
                        "3D textures do not support depth/stencil format {:?}",
                        desc.format
                    )));
                }
            }
        }

        let (bw, bh) = desc.format.block_dimensions();
        if !desc.size.width.is_multiple_of(bw) || !desc.size.height.is_multiple_of(bh) {
            return Err(GpuError::validation(format!(
                "Compressed texture size ({}x{}) must be a multiple of block size ({}x{})",
                desc.size.width, desc.size.height, bw, bh
            )));
        }

        MipLevelCalculator::validate_mip_level_count(
            desc.dimension,
            desc.size,
            desc.mip_level_count,
        )?;

        if desc.sample_count != 1 && desc.sample_count != 4 {
            return Err(GpuError::validation(format!(
                "Texture sample_count ({}) must be 1 or 4",
                desc.sample_count
            )));
        }
        if desc.sample_count > 1 {
            if desc.dimension != TextureDimension::D2
                || desc.mip_level_count != 1
                || desc.size.depth_or_array_layers != 1
            {
                return Err(GpuError::validation(
                    "Multisampled textures must be 2D with mip_level_count == 1 and depth_or_array_layers == 1",
                ));
            }
            if !desc.usage.contains(TextureUsage::RENDER_ATTACHMENT)
                || desc.usage.contains(TextureUsage::STORAGE_BINDING)
            {
                return Err(GpuError::validation(
                    "Multisampled textures must have RENDER_ATTACHMENT and must not have STORAGE_BINDING",
                ));
            }
        }

        if desc.usage.contains(TextureUsage::RENDER_ATTACHMENT)
            && !desc.format.is_renderable(features)
        {
            return Err(GpuError::validation(format!(
                "Texture format {:?} does not support TextureUsage::RENDER_ATTACHMENT",
                desc.format
            )));
        }
        if desc.usage.contains(TextureUsage::STORAGE_BINDING)
            && !desc.format.is_storage_compatible(features)
        {
            return Err(GpuError::validation(format!(
                "Texture format {:?} does not support TextureUsage::STORAGE_BINDING",
                desc.format
            )));
        }

        for &vf in &desc.view_formats {
            if !desc.format.is_view_format_compatible(vf) {
                return Err(GpuError::validation(format!(
                    "View format {:?} is not compatible with texture format {:?}",
                    vf, desc.format
                )));
            }
        }

        let mut mips = Vec::with_capacity(desc.mip_level_count as usize);
        for mip in 0..desc.mip_level_count {
            let layout = MipLevelCalculator::subresource_byte_layout(
                desc.format,
                desc.dimension,
                desc.size,
                mip,
            );
            let byte_len = usize::try_from(layout.total_byte_size).map_err(|_| {
                GpuError::out_of_memory(format!(
                    "Texture mip {mip} size ({}) exceeds host address space",
                    layout.total_byte_size
                ))
            })?;
            let mut buf = Vec::new();
            buf.try_reserve_exact(byte_len).map_err(|_| {
                GpuError::out_of_memory(format!(
                    "Out of memory allocating {byte_len} bytes for texture mip {mip}"
                ))
            })?;
            buf.resize(byte_len, 0);
            mips.push(buf);
        }

        Ok(Self {
            id,
            label: desc.label.clone(),
            size: desc.size,
            mip_level_count: desc.mip_level_count,
            sample_count: desc.sample_count,
            dimension: desc.dimension,
            format: desc.format,
            usage: desc.usage,
            view_formats: desc.view_formats.clone(),
            destroyed: false,
            mips,
        })
    }

    pub const fn id(&self) -> TextureId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub const fn size(&self) -> Extent3d {
        self.size
    }

    pub const fn width(&self) -> u32 {
        self.size.width
    }

    pub const fn height(&self) -> u32 {
        self.size.height
    }

    pub const fn depth_or_array_layers(&self) -> u32 {
        self.size.depth_or_array_layers
    }

    pub const fn mip_level_count(&self) -> u32 {
        self.mip_level_count
    }

    pub const fn sample_count(&self) -> u32 {
        self.sample_count
    }

    pub const fn dimension(&self) -> TextureDimension {
        self.dimension
    }

    pub const fn format(&self) -> TextureFormat {
        self.format
    }

    pub const fn usage(&self) -> TextureUsage {
        self.usage
    }

    pub fn view_formats(&self) -> &[TextureFormat] {
        &self.view_formats
    }

    pub const fn is_destroyed(&self) -> bool {
        self.destroyed
    }

    /// Destroys this texture and frees its mip-chain storage.
    pub fn destroy(&mut self) {
        self.destroyed = true;
        self.mips.clear();
    }

    /// Returns the raw byte slice for `mip_level`.
    pub fn mip_bytes(&self, mip_level: u32) -> Option<&[u8]> {
        self.mips.get(mip_level as usize).map(Vec::as_slice)
    }

    /// Returns a mutable byte slice for `mip_level`.
    pub(crate) fn mip_bytes_mut(&mut self, mip_level: u32) -> Option<&mut [u8]> {
        self.mips.get_mut(mip_level as usize).map(Vec::as_mut_slice)
    }

    /// Reads a single texel at `(x, y, z)` in `mip_level` decoded as linear RGBA `[f32; 4]`.
    pub fn read_texel_rgba(&self, mip_level: u32, x: u32, y: u32, z: u32) -> Option<[f32; 4]> {
        if self.destroyed || self.format.is_compressed() {
            return None;
        }
        let ext = MipLevelCalculator::mip_extent(self.dimension, self.size, mip_level);
        if x >= ext.width || y >= ext.height || z >= ext.depth_or_array_layers {
            return None;
        }
        let bpp = self.format.bytes_per_block() as usize;
        let idx = (((z as usize) * (ext.height as usize) + (y as usize)) * (ext.width as usize)
            + (x as usize))
            * bpp;
        let data = self.mips.get(mip_level as usize)?;
        if idx + bpp > data.len() {
            return None;
        }
        Some(self.format.decode_rgba_f32(&data[idx..idx + bpp]))
    }

    /// Writes a single texel at `(x, y, z)` in `mip_level` encoded from linear RGBA `[f32; 4]`.
    pub fn write_texel_rgba(
        &mut self,
        mip_level: u32,
        x: u32,
        y: u32,
        z: u32,
        rgba: [f32; 4],
    ) -> bool {
        if self.destroyed || self.format.is_compressed() {
            return false;
        }
        let ext = MipLevelCalculator::mip_extent(self.dimension, self.size, mip_level);
        if x >= ext.width || y >= ext.height || z >= ext.depth_or_array_layers {
            return false;
        }
        let bpp = self.format.bytes_per_block() as usize;
        let idx = (((z as usize) * (ext.height as usize) + (y as usize)) * (ext.width as usize)
            + (x as usize))
            * bpp;
        let Some(data) = self.mips.get_mut(mip_level as usize) else {
            return false;
        };
        if idx + bpp > data.len() {
            return false;
        }
        self.format.encode_rgba_f32(rgba, &mut data[idx..idx + bpp]);
        true
    }
}

/// Descriptor for creating a `GpuTextureView` (`GPUTextureViewDescriptor`).
#[derive(Debug, Clone, Default)]
pub struct TextureViewDescriptor {
    pub label: Option<String>,
    pub format: Option<TextureFormat>,
    pub dimension: Option<TextureViewDimension>,
    pub aspect: TextureAspect,
    pub base_mip_level: u32,
    pub mip_level_count: Option<u32>,
    pub base_array_layer: u32,
    pub array_layer_count: Option<u32>,
}

/// WebGPU texture view object (`GPUTextureView`).
#[derive(Debug, Clone)]
pub struct GpuTextureView {
    id: TextureViewId,
    label: Option<String>,
    texture: TextureId,
    format: TextureFormat,
    dimension: TextureViewDimension,
    aspect: TextureAspect,
    base_mip_level: u32,
    mip_level_count: u32,
    base_array_layer: u32,
    array_layer_count: u32,
    sample_count: u32,
    usage: TextureUsage,
    mip_extent: Extent3d,
}

impl GpuTextureView {
    pub(crate) fn new_validated(
        id: TextureViewId,
        texture: &GpuTexture,
        desc: &TextureViewDescriptor,
    ) -> Result<Self, GpuError> {
        if texture.is_destroyed() {
            return Err(GpuError::validation(format!(
                "Cannot create texture view from destroyed texture {}",
                texture.id()
            )));
        }

        let format = desc.format.unwrap_or(texture.format());
        if format != texture.format() && !texture.view_formats().contains(&format) {
            return Err(GpuError::validation(format!(
                "View format {:?} was not declared in texture {} view_formats",
                format,
                texture.id()
            )));
        }

        match desc.aspect {
            TextureAspect::All => {}
            TextureAspect::DepthOnly => {
                if !format.has_depth() {
                    return Err(GpuError::validation(format!(
                        "DepthOnly aspect is invalid for format {:?}",
                        format
                    )));
                }
            }
            TextureAspect::StencilOnly => {
                if !format.has_stencil() {
                    return Err(GpuError::validation(format!(
                        "StencilOnly aspect is invalid for format {:?}",
                        format
                    )));
                }
            }
        }

        if desc.base_mip_level >= texture.mip_level_count() {
            return Err(GpuError::validation(format!(
                "View base_mip_level ({}) >= texture mip_level_count ({})",
                desc.base_mip_level,
                texture.mip_level_count()
            )));
        }
        let mip_level_count = desc
            .mip_level_count
            .unwrap_or(texture.mip_level_count() - desc.base_mip_level);
        if mip_level_count == 0
            || desc.base_mip_level.saturating_add(mip_level_count) > texture.mip_level_count()
        {
            return Err(GpuError::validation(format!(
                "View mip range {}..{} out of bounds for mip_level_count {}",
                desc.base_mip_level,
                desc.base_mip_level.saturating_add(mip_level_count),
                texture.mip_level_count()
            )));
        }

        let total_layers = match texture.dimension() {
            TextureDimension::D2 => texture.depth_or_array_layers(),
            TextureDimension::D1 | TextureDimension::D3 => 1,
        };
        if desc.base_array_layer >= total_layers {
            return Err(GpuError::validation(format!(
                "View base_array_layer ({}) >= total array layers ({})",
                desc.base_array_layer, total_layers
            )));
        }
        let array_layer_count = desc
            .array_layer_count
            .unwrap_or(total_layers - desc.base_array_layer);
        if array_layer_count == 0
            || desc.base_array_layer.saturating_add(array_layer_count) > total_layers
        {
            return Err(GpuError::validation(format!(
                "View array layer range {}..{} out of bounds for {} layers",
                desc.base_array_layer,
                desc.base_array_layer.saturating_add(array_layer_count),
                total_layers
            )));
        }

        let dimension = desc.dimension.unwrap_or(match texture.dimension() {
            TextureDimension::D1 => TextureViewDimension::D1,
            TextureDimension::D2 => {
                if total_layers > 1 {
                    TextureViewDimension::D2Array
                } else {
                    TextureViewDimension::D2
                }
            }
            TextureDimension::D3 => TextureViewDimension::D3,
        });

        match (texture.dimension(), dimension) {
            (TextureDimension::D1, TextureViewDimension::D1)
            | (TextureDimension::D3, TextureViewDimension::D3) => {}
            (TextureDimension::D2, TextureViewDimension::D2) => {
                if array_layer_count != 1 {
                    return Err(GpuError::validation(
                        "2D texture view requires array_layer_count == 1",
                    ));
                }
            }
            (TextureDimension::D2, TextureViewDimension::D2Array) => {}
            (TextureDimension::D2, TextureViewDimension::Cube) => {
                if array_layer_count != 6 || texture.width() != texture.height() {
                    return Err(GpuError::validation(
                        "Cube texture view requires square 2D texture with array_layer_count == 6",
                    ));
                }
            }
            (TextureDimension::D2, TextureViewDimension::CubeArray) => {
                if !array_layer_count.is_multiple_of(6) || texture.width() != texture.height() {
                    return Err(GpuError::validation(
                        "CubeArray texture view requires square 2D texture with array_layer_count multiple of 6",
                    ));
                }
            }
            (tdim, vdim) => {
                return Err(GpuError::validation(format!(
                    "Texture view dimension {:?} is incompatible with texture dimension {:?}",
                    vdim, tdim
                )));
            }
        }

        let mip_extent =
            MipLevelCalculator::mip_extent(texture.dimension(), texture.size(), desc.base_mip_level);

        Ok(Self {
            id,
            label: desc.label.clone(),
            texture: texture.id(),
            format,
            dimension,
            aspect: desc.aspect,
            base_mip_level: desc.base_mip_level,
            mip_level_count,
            base_array_layer: desc.base_array_layer,
            array_layer_count,
            sample_count: texture.sample_count(),
            usage: texture.usage(),
            mip_extent,
        })
    }

    pub const fn id(&self) -> TextureViewId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub const fn texture(&self) -> TextureId {
        self.texture
    }

    pub const fn format(&self) -> TextureFormat {
        self.format
    }

    pub const fn dimension(&self) -> TextureViewDimension {
        self.dimension
    }

    pub const fn aspect(&self) -> TextureAspect {
        self.aspect
    }

    pub const fn base_mip_level(&self) -> u32 {
        self.base_mip_level
    }

    pub const fn mip_level_count(&self) -> u32 {
        self.mip_level_count
    }

    pub const fn base_array_layer(&self) -> u32 {
        self.base_array_layer
    }

    pub const fn array_layer_count(&self) -> u32 {
        self.array_layer_count
    }

    pub const fn sample_count(&self) -> u32 {
        self.sample_count
    }

    pub const fn usage(&self) -> TextureUsage {
        self.usage
    }

    pub const fn mip_extent(&self) -> Extent3d {
        self.mip_extent
    }
}

/// Texture coordinate addressing mode (`GPUAddressMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AddressMode {
    #[default]
    ClampToEdge,
    Repeat,
    MirrorRepeat,
}

impl AddressMode {
    /// Applies this address mode to a normalized texture coordinate `coord`.
    #[inline]
    pub fn wrap(self, coord: f32) -> f32 {
        match self {
            Self::ClampToEdge => coord.clamp(0.0, 1.0),
            Self::Repeat => coord.rem_euclid(1.0),
            Self::MirrorRepeat => {
                let period = coord.rem_euclid(2.0);
                if period <= 1.0 {
                    period
                } else {
                    2.0 - period
                }
            }
        }
    }
}

/// Texel magnification/minification filter mode (`GPUFilterMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FilterMode {
    #[default]
    Nearest,
    Linear,
}

/// Mipmap filter mode (`GPUMipmapFilterMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MipmapFilterMode {
    #[default]
    Nearest,
    Linear,
}

/// Descriptor for creating a `GpuSampler` (`GPUSamplerDescriptor`).
#[derive(Debug, Clone)]
pub struct SamplerDescriptor {
    pub label: Option<String>,
    pub address_mode_u: AddressMode,
    pub address_mode_v: AddressMode,
    pub address_mode_w: AddressMode,
    pub mag_filter: FilterMode,
    pub min_filter: FilterMode,
    pub mipmap_filter: MipmapFilterMode,
    pub lod_min_clamp: f32,
    pub lod_max_clamp: f32,
    pub compare: Option<CompareFunction>,
    pub max_anisotropy: u16,
}

impl Default for SamplerDescriptor {
    fn default() -> Self {
        Self {
            label: None,
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            address_mode_w: AddressMode::ClampToEdge,
            mag_filter: FilterMode::Nearest,
            min_filter: FilterMode::Nearest,
            mipmap_filter: MipmapFilterMode::Nearest,
            lod_min_clamp: 0.0,
            lod_max_clamp: 32.0,
            compare: None,
            max_anisotropy: 1,
        }
    }
}

/// WebGPU sampler object (`GPUSampler`) with software 2D sampling support.
#[derive(Debug, Clone)]
pub struct GpuSampler {
    id: SamplerId,
    label: Option<String>,
    address_mode_u: AddressMode,
    address_mode_v: AddressMode,
    address_mode_w: AddressMode,
    mag_filter: FilterMode,
    min_filter: FilterMode,
    mipmap_filter: MipmapFilterMode,
    lod_min_clamp: f32,
    lod_max_clamp: f32,
    compare: Option<CompareFunction>,
    max_anisotropy: u16,
}

impl GpuSampler {
    pub(crate) fn new_validated(id: SamplerId, desc: &SamplerDescriptor) -> Result<Self, GpuError> {
        if !desc.lod_min_clamp.is_finite()
            || !desc.lod_max_clamp.is_finite()
            || desc.lod_min_clamp < 0.0
            || desc.lod_max_clamp < desc.lod_min_clamp
        {
            return Err(GpuError::validation(format!(
                "Sampler LOD clamps [{}, {}] must be finite and satisfy 0 <= min <= max",
                desc.lod_min_clamp, desc.lod_max_clamp
            )));
        }
        if desc.max_anisotropy < 1 {
            return Err(GpuError::validation(
                "Sampler max_anisotropy must be >= 1",
            ));
        }
        if desc.max_anisotropy > 1
            && (desc.mag_filter != FilterMode::Linear
                || desc.min_filter != FilterMode::Linear
                || desc.mipmap_filter != MipmapFilterMode::Linear)
        {
            return Err(GpuError::validation(
                "Sampler max_anisotropy > 1 requires mag_filter, min_filter, and mipmap_filter to all be Linear",
            ));
        }
        Ok(Self {
            id,
            label: desc.label.clone(),
            address_mode_u: desc.address_mode_u,
            address_mode_v: desc.address_mode_v,
            address_mode_w: desc.address_mode_w,
            mag_filter: desc.mag_filter,
            min_filter: desc.min_filter,
            mipmap_filter: desc.mipmap_filter,
            lod_min_clamp: desc.lod_min_clamp,
            lod_max_clamp: desc.lod_max_clamp,
            compare: desc.compare,
            max_anisotropy: desc.max_anisotropy,
        })
    }

    pub const fn id(&self) -> SamplerId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub const fn is_comparison(&self) -> bool {
        self.compare.is_some()
    }

    pub const fn is_filtering(&self) -> bool {
        matches!(self.mag_filter, FilterMode::Linear)
            || matches!(self.min_filter, FilterMode::Linear)
            || matches!(self.mipmap_filter, MipmapFilterMode::Linear)
    }

    pub const fn max_anisotropy(&self) -> u16 {
        self.max_anisotropy
    }

    pub const fn address_modes(&self) -> (AddressMode, AddressMode, AddressMode) {
        (
            self.address_mode_u,
            self.address_mode_v,
            self.address_mode_w,
        )
    }

    /// Samples a 2D `GpuTexture` at normalized coordinates `(u, v)` and `mip_level`
    /// using this sampler's address and filter modes.
    pub fn sample_2d(
        &self,
        texture: &GpuTexture,
        u: f32,
        v: f32,
        layer: u32,
        lod: f32,
    ) -> [f32; 4] {
        let clamped_lod = lod.clamp(self.lod_min_clamp, self.lod_max_clamp);
        let max_mip = texture.mip_level_count().saturating_sub(1);
        let mip = (clamped_lod.floor().max(0.0) as u32).min(max_mip);
        let ext = MipLevelCalculator::mip_extent(texture.dimension(), texture.size(), mip);
        let wu = self.address_mode_u.wrap(u);
        let wv = self.address_mode_v.wrap(v);

        match self.mag_filter {
            FilterMode::Nearest => {
                let x = ((wu * ext.width as f32).floor() as u32).min(ext.width - 1);
                let y = ((wv * ext.height as f32).floor() as u32).min(ext.height - 1);
                texture
                    .read_texel_rgba(mip, x, y, layer)
                    .unwrap_or([0.0, 0.0, 0.0, 1.0])
            }
            FilterMode::Linear => {
                let fx = wu * ext.width as f32 - 0.5;
                let fy = wv * ext.height as f32 - 0.5;
                let x0 = fx.floor();
                let y0 = fy.floor();
                let tx = fx - x0;
                let ty = fy - y0;
                let clamp_coord = |c: f32, limit: u32, mode: AddressMode| -> u32 {
                    let norm = (c + 0.5) / limit as f32;
                    let w = mode.wrap(norm);
                    ((w * limit as f32).floor() as u32).min(limit - 1)
                };
                let ix0 = clamp_coord(x0, ext.width, self.address_mode_u);
                let ix1 = clamp_coord(x0 + 1.0, ext.width, self.address_mode_u);
                let iy0 = clamp_coord(y0, ext.height, self.address_mode_v);
                let iy1 = clamp_coord(y0 + 1.0, ext.height, self.address_mode_v);

                let c00 = texture
                    .read_texel_rgba(mip, ix0, iy0, layer)
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]);
                let c10 = texture
                    .read_texel_rgba(mip, ix1, iy0, layer)
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]);
                let c01 = texture
                    .read_texel_rgba(mip, ix0, iy1, layer)
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]);
                let c11 = texture
                    .read_texel_rgba(mip, ix1, iy1, layer)
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]);

                let mut out = [0.0f32; 4];
                for i in 0..4 {
                    let top = c00[i] * (1.0 - tx) + c10[i] * tx;
                    let bot = c01[i] * (1.0 - tx) + c11[i] * tx;
                    out[i] = top * (1.0 - ty) + bot * ty;
                }
                out
            }
        }
    }
}

// ============================================================================
// Section 5: Bind Group Layouts, Bind Groups, Pipeline Layouts & Shader Modules
// ============================================================================

/// Buffer binding type (`GPUBufferBindingType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BufferBindingType {
    Uniform,
    Storage { read_only: bool },
}

/// Buffer binding layout entry (`GPUBufferBindingLayout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BufferBindingLayout {
    pub ty: BufferBindingType,
    pub has_dynamic_offset: bool,
    pub min_binding_size: u64,
}

/// Sampler binding type (`GPUSamplerBindingType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SamplerBindingType {
    Filtering,
    NonFiltering,
    Comparison,
}

/// Texture binding layout (`GPUTextureBindingLayout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureBindingLayout {
    pub sample_type: TextureSampleType,
    pub view_dimension: TextureViewDimension,
    pub multisampled: bool,
}

/// Storage texture access mode (`GPUStorageTextureAccess`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageTextureAccess {
    WriteOnly,
    ReadOnly,
    ReadWrite,
}

/// Storage texture binding layout (`GPUStorageTextureBindingLayout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StorageTextureBindingLayout {
    pub access: StorageTextureAccess,
    pub format: TextureFormat,
    pub view_dimension: TextureViewDimension,
}

/// Resource binding type within a `BindGroupLayoutEntry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindingType {
    Buffer(BufferBindingLayout),
    Sampler(SamplerBindingType),
    Texture(TextureBindingLayout),
    StorageTexture(StorageTextureBindingLayout),
}

/// Single entry in a bind group layout (`GPUBindGroupLayoutEntry`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BindGroupLayoutEntry {
    pub binding: u32,
    pub visibility: ShaderStage,
    pub ty: BindingType,
}

/// Descriptor for creating a `GpuBindGroupLayout` (`GPUBindGroupLayoutDescriptor`).
#[derive(Debug, Clone)]
pub struct BindGroupLayoutDescriptor {
    pub label: Option<String>,
    pub entries: Vec<BindGroupLayoutEntry>,
}

/// Per-stage binding counts accumulated across a bind group layout or pipeline layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StageResourceCounts {
    pub uniform_buffers: u32,
    pub storage_buffers: u32,
    pub sampled_textures: u32,
    pub samplers: u32,
    pub storage_textures: u32,
}

impl StageResourceCounts {
    pub(crate) fn add_assign(&mut self, other: Self) {
        self.uniform_buffers = self.uniform_buffers.saturating_add(other.uniform_buffers);
        self.storage_buffers = self.storage_buffers.saturating_add(other.storage_buffers);
        self.sampled_textures = self.sampled_textures.saturating_add(other.sampled_textures);
        self.samplers = self.samplers.saturating_add(other.samplers);
        self.storage_textures = self.storage_textures.saturating_add(other.storage_textures);
    }

    pub(crate) fn validate(&self, stage_name: &str, limits: &GpuLimits) -> Result<(), GpuError> {
        if self.uniform_buffers > limits.max_uniform_buffers_per_shader_stage {
            return Err(GpuError::validation(format!(
                "Stage {stage_name} uniform buffers ({}) exceeds limit ({})",
                self.uniform_buffers, limits.max_uniform_buffers_per_shader_stage
            )));
        }
        if self.storage_buffers > limits.max_storage_buffers_per_shader_stage {
            return Err(GpuError::validation(format!(
                "Stage {stage_name} storage buffers ({}) exceeds limit ({})",
                self.storage_buffers, limits.max_storage_buffers_per_shader_stage
            )));
        }
        if self.sampled_textures > limits.max_sampled_textures_per_shader_stage {
            return Err(GpuError::validation(format!(
                "Stage {stage_name} sampled textures ({}) exceeds limit ({})",
                self.sampled_textures, limits.max_sampled_textures_per_shader_stage
            )));
        }
        if self.samplers > limits.max_samplers_per_shader_stage {
            return Err(GpuError::validation(format!(
                "Stage {stage_name} samplers ({}) exceeds limit ({})",
                self.samplers, limits.max_samplers_per_shader_stage
            )));
        }
        if self.storage_textures > limits.max_storage_textures_per_shader_stage {
            return Err(GpuError::validation(format!(
                "Stage {stage_name} storage textures ({}) exceeds limit ({})",
                self.storage_textures, limits.max_storage_textures_per_shader_stage
            )));
        }
        Ok(())
    }
}

/// WebGPU bind group layout (`GPUBindGroupLayout`).
#[derive(Debug, Clone)]
pub struct GpuBindGroupLayout {
    id: BindGroupLayoutId,
    label: Option<String>,
    entries: BTreeMap<u32, BindGroupLayoutEntry>,
    dynamic_uniform_count: u32,
    dynamic_storage_count: u32,
    vertex_counts: StageResourceCounts,
    fragment_counts: StageResourceCounts,
    compute_counts: StageResourceCounts,
}

impl GpuBindGroupLayout {
    pub(crate) fn new_validated(
        id: BindGroupLayoutId,
        desc: &BindGroupLayoutDescriptor,
        limits: &GpuLimits,
        features: &GpuFeatureSet,
    ) -> Result<Self, GpuError> {
        if desc.entries.len() as u32 > limits.max_bindings_per_bind_group {
            return Err(GpuError::validation(format!(
                "BindGroupLayout entry count ({}) exceeds max_bindings_per_bind_group ({})",
                desc.entries.len(),
                limits.max_bindings_per_bind_group
            )));
        }

        let mut entries = BTreeMap::new();
        let mut dynamic_uniform_count = 0u32;
        let mut dynamic_storage_count = 0u32;
        let mut vertex_counts = StageResourceCounts::default();
        let mut fragment_counts = StageResourceCounts::default();
        let mut compute_counts = StageResourceCounts::default();

        for &entry in &desc.entries {
            if entry.binding >= MAX_BINDING_INDEX {
                return Err(GpuError::validation(format!(
                    "BindGroupLayout binding index ({}) >= MAX_BINDING_INDEX ({MAX_BINDING_INDEX})",
                    entry.binding
                )));
            }
            if entries.contains_key(&entry.binding) {
                return Err(GpuError::validation(format!(
                    "Duplicate binding index {} in BindGroupLayout",
                    entry.binding
                )));
            }

            match entry.ty {
                BindingType::Buffer(buf) => {
                    match buf.ty {
                        BufferBindingType::Uniform => {
                            if buf.has_dynamic_offset {
                                dynamic_uniform_count += 1;
                            }
                            if buf.min_binding_size > limits.max_uniform_buffer_binding_size {
                                return Err(GpuError::validation(format!(
                                    "Uniform min_binding_size ({}) exceeds max_uniform_buffer_binding_size ({})",
                                    buf.min_binding_size, limits.max_uniform_buffer_binding_size
                                )));
                            }
                            if entry.visibility.contains(ShaderStage::VERTEX) {
                                vertex_counts.uniform_buffers += 1;
                            }
                            if entry.visibility.contains(ShaderStage::FRAGMENT) {
                                fragment_counts.uniform_buffers += 1;
                            }
                            if entry.visibility.contains(ShaderStage::COMPUTE) {
                                compute_counts.uniform_buffers += 1;
                            }
                        }
                        BufferBindingType::Storage { read_only } => {
                            if !read_only && entry.visibility.contains(ShaderStage::VERTEX) {
                                return Err(GpuError::validation(format!(
                                    "Binding {}: read-write storage buffer cannot be visible in VERTEX stage",
                                    entry.binding
                                )));
                            }
                            if buf.has_dynamic_offset {
                                dynamic_storage_count += 1;
                            }
                            if buf.min_binding_size > limits.max_storage_buffer_binding_size {
                                return Err(GpuError::validation(format!(
                                    "Storage min_binding_size ({}) exceeds max_storage_buffer_binding_size ({})",
                                    buf.min_binding_size, limits.max_storage_buffer_binding_size
                                )));
                            }
                            if entry.visibility.contains(ShaderStage::VERTEX) {
                                vertex_counts.storage_buffers += 1;
                            }
                            if entry.visibility.contains(ShaderStage::FRAGMENT) {
                                fragment_counts.storage_buffers += 1;
                            }
                            if entry.visibility.contains(ShaderStage::COMPUTE) {
                                compute_counts.storage_buffers += 1;
                            }
                        }
                    }
                }
                BindingType::Sampler(_) => {
                    if entry.visibility.contains(ShaderStage::VERTEX) {
                        vertex_counts.samplers += 1;
                    }
                    if entry.visibility.contains(ShaderStage::FRAGMENT) {
                        fragment_counts.samplers += 1;
                    }
                    if entry.visibility.contains(ShaderStage::COMPUTE) {
                        compute_counts.samplers += 1;
                    }
                }
                BindingType::Texture(tex) => {
                    if tex.multisampled {
                        if tex.view_dimension != TextureViewDimension::D2 {
                            return Err(GpuError::validation(format!(
                                "Binding {}: multisampled texture binding must use TextureViewDimension::D2",
                                entry.binding
                            )));
                        }
                        if matches!(tex.sample_type, TextureSampleType::Float { filterable: true }) {
                            return Err(GpuError::validation(format!(
                                "Binding {}: multisampled texture cannot have filterable Float sample type",
                                entry.binding
                            )));
                        }
                    }
                    if entry.visibility.contains(ShaderStage::VERTEX) {
                        vertex_counts.sampled_textures += 1;
                    }
                    if entry.visibility.contains(ShaderStage::FRAGMENT) {
                        fragment_counts.sampled_textures += 1;
                    }
                    if entry.visibility.contains(ShaderStage::COMPUTE) {
                        compute_counts.sampled_textures += 1;
                    }
                }
                BindingType::StorageTexture(st) => {
                    if !st.format.is_storage_compatible(features) {
                        return Err(GpuError::validation(format!(
                            "Binding {}: texture format {:?} is not storage-compatible",
                            entry.binding, st.format
                        )));
                    }
                    if matches!(
                        st.view_dimension,
                        TextureViewDimension::Cube | TextureViewDimension::CubeArray
                    ) {
                        return Err(GpuError::validation(format!(
                            "Binding {}: storage textures cannot have Cube or CubeArray view dimension",
                            entry.binding
                        )));
                    }
                    if !matches!(st.access, StorageTextureAccess::ReadOnly)
                        && entry.visibility.contains(ShaderStage::VERTEX)
                    {
                        return Err(GpuError::validation(format!(
                            "Binding {}: writable storage texture cannot be visible in VERTEX stage",
                            entry.binding
                        )));
                    }
                    if entry.visibility.contains(ShaderStage::VERTEX) {
                        vertex_counts.storage_textures += 1;
                    }
                    if entry.visibility.contains(ShaderStage::FRAGMENT) {
                        fragment_counts.storage_textures += 1;
                    }
                    if entry.visibility.contains(ShaderStage::COMPUTE) {
                        compute_counts.storage_textures += 1;
                    }
                }
            }

            entries.insert(entry.binding, entry);
        }

        if dynamic_uniform_count > limits.max_dynamic_uniform_buffers_per_pipeline_layout {
            return Err(GpuError::validation(format!(
                "Dynamic uniform buffer count ({dynamic_uniform_count}) exceeds limit ({})",
                limits.max_dynamic_uniform_buffers_per_pipeline_layout
            )));
        }
        if dynamic_storage_count > limits.max_dynamic_storage_buffers_per_pipeline_layout {
            return Err(GpuError::validation(format!(
                "Dynamic storage buffer count ({dynamic_storage_count}) exceeds limit ({})",
                limits.max_dynamic_storage_buffers_per_pipeline_layout
            )));
        }

        vertex_counts.validate("VERTEX", limits)?;
        fragment_counts.validate("FRAGMENT", limits)?;
        compute_counts.validate("COMPUTE", limits)?;

        Ok(Self {
            id,
            label: desc.label.clone(),
            entries,
            dynamic_uniform_count,
            dynamic_storage_count,
            vertex_counts,
            fragment_counts,
            compute_counts,
        })
    }

    pub const fn id(&self) -> BindGroupLayoutId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub fn entries(&self) -> &BTreeMap<u32, BindGroupLayoutEntry> {
        &self.entries
    }

    pub const fn dynamic_offset_count(&self) -> usize {
        (self.dynamic_uniform_count + self.dynamic_storage_count) as usize
    }

    /// Returns true if two bind group layouts have identical binding definitions.
    pub fn is_compatible_with(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

/// Buffer slice binding resource (`GPUBufferBinding`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BufferBinding {
    pub buffer: BufferId,
    pub offset: u64,
    pub size: Option<u64>,
}

/// Concrete resource bound to a bind group slot (`GPUBindingResource`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindingResource {
    Buffer(BufferBinding),
    Sampler(SamplerId),
    TextureView(TextureViewId),
}

/// Single entry in a bind group (`GPUBindGroupEntry`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BindGroupEntry {
    pub binding: u32,
    pub resource: BindingResource,
}

/// Descriptor for creating a `GpuBindGroup` (`GPUBindGroupDescriptor`).
#[derive(Debug, Clone)]
pub struct BindGroupDescriptor {
    pub label: Option<String>,
    pub layout: BindGroupLayoutId,
    pub entries: Vec<BindGroupEntry>,
}

/// Resolved concrete binding stored inside a validated `GpuBindGroup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedBinding {
    Buffer {
        buffer: BufferId,
        offset: u64,
        size: u64,
        ty: BufferBindingType,
        has_dynamic_offset: bool,
    },
    Sampler {
        sampler: SamplerId,
    },
    TextureView {
        view: TextureViewId,
        texture: TextureId,
    },
}

/// WebGPU bind group (`GPUBindGroup`).
#[derive(Debug, Clone)]
pub struct GpuBindGroup {
    id: BindGroupId,
    label: Option<String>,
    layout: BindGroupLayoutId,
    bindings: BTreeMap<u32, ResolvedBinding>,
    dynamic_bindings: Vec<u32>,
}

impl GpuBindGroup {
    pub const fn id(&self) -> BindGroupId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub const fn layout(&self) -> BindGroupLayoutId {
        self.layout
    }

    pub fn bindings(&self) -> &BTreeMap<u32, ResolvedBinding> {
        &self.bindings
    }

    pub fn dynamic_bindings(&self) -> &[u32] {
        &self.dynamic_bindings
    }
}

/// Descriptor for creating a `GpuPipelineLayout` (`GPUPipelineLayoutDescriptor`).
#[derive(Debug, Clone)]
pub struct PipelineLayoutDescriptor {
    pub label: Option<String>,
    pub bind_group_layouts: Vec<BindGroupLayoutId>,
}

/// WebGPU pipeline layout (`GPUPipelineLayout`).
#[derive(Debug, Clone)]
pub struct GpuPipelineLayout {
    id: PipelineLayoutId,
    label: Option<String>,
    bind_group_layouts: Vec<BindGroupLayoutId>,
}

impl GpuPipelineLayout {
    pub const fn id(&self) -> PipelineLayoutId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub fn bind_group_layouts(&self) -> &[BindGroupLayoutId] {
        &self.bind_group_layouts
    }
}

/// Shader entry point stage kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShaderStageKind {
    Vertex,
    Fragment,
    Compute,
}

/// Parsed or declared entry point metadata in a `GpuShaderModule`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderEntryPoint {
    pub name: String,
    pub stage: ShaderStageKind,
    pub workgroup_size: Option<[u32; 3]>,
}

/// Output of a software vertex shader invocation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VertexOutput {
    /// Clip-space position `(x, y, z, w)`.
    pub position: [f32; 4],
    /// Interpolated color or generic vec4 varying `location(0)`.
    pub color: [f32; 4],
    /// Interpolated UV or generic vec2 varying `location(1)`.
    pub uv: [f32; 2],
}

impl Default for VertexOutput {
    fn default() -> Self {
        Self {
            position: [0.0, 0.0, 0.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            uv: [0.0, 0.0],
        }
    }
}

/// Custom vertex shader callback type.
pub type CustomVertexCallback =
    Arc<dyn Fn(u32, u32, &BTreeMap<u32, [f32; 4]>) -> VertexOutput + Send + Sync>;

/// Built-in or custom vertex shader kernel executed by `SoftwareWebGpuExecutor`.
#[derive(Clone)]
pub enum SoftwareVertexKernel {
    /// Reads `location(0)` as clip-space `(x, y, z, w)` (default z=0, w=1),
    /// `location(1)` as RGBA color (default white), and `location(2)` as UV.
    Passthrough,
    /// Fullscreen triangle covering NDC `[-1, 1] x [-1, 1]` from `vertex_index` 0..3.
    FullscreenTriangle,
    /// Custom deterministic vertex callback `(vertex_index, instance_index, attributes) -> VertexOutput`.
    Custom(CustomVertexCallback),
}

impl fmt::Debug for SoftwareVertexKernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Passthrough => f.write_str("SoftwareVertexKernel::Passthrough"),
            Self::FullscreenTriangle => f.write_str("SoftwareVertexKernel::FullscreenTriangle"),
            Self::Custom(_) => f.write_str("SoftwareVertexKernel::Custom(<fn>)"),
        }
    }
}

/// Fragment input passed to a software fragment shader kernel.
#[derive(Debug, Clone, Copy)]
pub struct FragmentInput {
    pub frag_coord: [f32; 4],
    pub color: [f32; 4],
    pub uv: [f32; 2],
    pub front_facing: bool,
}

/// Built-in or custom fragment shader kernel executed by `SoftwareWebGpuExecutor`.
#[derive(Clone)]
pub enum SoftwareFragmentKernel {
    /// Outputs the interpolated vertex color directly.
    InterpolatedColor,
    /// Outputs a constant RGBA color.
    SolidColor([f32; 4]),
    /// Samples texture at `(group, texture_binding)` with sampler at `(group, sampler_binding)`
    /// using interpolated UVs, multiplied by interpolated vertex color.
    SampleTexture {
        group: u32,
        texture_binding: u32,
        sampler_binding: u32,
    },
    /// Custom deterministic fragment callback `(input) -> Option<[f32; 4]>` (`None` = discard).
    Custom(Arc<dyn Fn(FragmentInput) -> Option<[f32; 4]> + Send + Sync>),
}

impl fmt::Debug for SoftwareFragmentKernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InterpolatedColor => f.write_str("SoftwareFragmentKernel::InterpolatedColor"),
            Self::SolidColor(c) => f.debug_tuple("SoftwareFragmentKernel::SolidColor").field(c).finish(),
            Self::SampleTexture {
                group,
                texture_binding,
                sampler_binding,
            } => f
                .debug_struct("SoftwareFragmentKernel::SampleTexture")
                .field("group", group)
                .field("texture_binding", texture_binding)
                .field("sampler_binding", sampler_binding)
                .finish(),
            Self::Custom(_) => f.write_str("SoftwareFragmentKernel::Custom(<fn>)"),
        }
    }
}

/// Invocation identifiers passed to a software compute kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeInvocationId {
    pub workgroup_id: [u32; 3],
    pub local_invocation_id: [u32; 3],
    pub global_invocation_id: [u32; 3],
    pub local_invocation_index: u32,
    pub num_workgroups: [u32; 3],
    pub workgroup_size: [u32; 3],
}

/// Mutable view into bound storage/uniform buffers during a compute dispatch.
pub struct ComputeBindingsView<'a> {
    buffers: BTreeMap<(u32, u32), (&'a mut [u8], bool)>,
}

impl<'a> ComputeBindingsView<'a> {
    /// Reads the byte slice bound at `(group, binding)`.
    pub fn read_buffer(&self, group: u32, binding: u32) -> Option<&[u8]> {
        self.buffers.get(&(group, binding)).map(|(s, _)| &**s)
    }

    /// Reads a `u32` at element index `index` from buffer `(group, binding)`.
    pub fn read_u32(&self, group: u32, binding: u32, index: usize) -> Option<u32> {
        let bytes = self.read_buffer(group, binding)?;
        let off = index.checked_mul(4)?;
        if off + 4 > bytes.len() {
            return None;
        }
        Some(u32::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
        ]))
    }

    /// Reads an `f32` at element index `index` from buffer `(group, binding)`.
    pub fn read_f32(&self, group: u32, binding: u32, index: usize) -> Option<f32> {
        self.read_u32(group, binding, index).map(f32::from_bits)
    }

    /// Writes a `u32` at element index `index` into a writable storage buffer `(group, binding)`.
    pub fn write_u32(&mut self, group: u32, binding: u32, index: usize, value: u32) -> bool {
        let Some((bytes, writable)) = self.buffers.get_mut(&(group, binding)) else {
            return false;
        };
        if !*writable {
            return false;
        }
        let Some(off) = index.checked_mul(4) else {
            return false;
        };
        if off + 4 > bytes.len() {
            return false;
        }
        bytes[off..off + 4].copy_from_slice(&value.to_le_bytes());
        true
    }

    /// Writes an `f32` at element index `index` into a writable storage buffer `(group, binding)`.
    pub fn write_f32(&mut self, group: u32, binding: u32, index: usize, value: f32) -> bool {
        self.write_u32(group, binding, index, value.to_bits())
    }
}

/// Custom compute shader callback type.
pub type CustomComputeCallback =
    Arc<dyn Fn(ComputeInvocationId, &mut ComputeBindingsView<'_>) + Send + Sync>;

/// Built-in or custom compute shader kernel executed by `SoftwareWebGpuExecutor`.
#[derive(Clone)]
pub enum SoftwareComputeKernel {
    /// Writes `global_invocation_id.x * scale + bias` as `u32` into `(group, binding)[gid.x]`.
    FillLinearU32 {
        group: u32,
        binding: u32,
        scale: u32,
        bias: u32,
    },
    /// Reads `f32` from `(src_group, src_binding)[gid.x]`, applies `x * scale + bias`,
    /// and writes to `(dst_group, dst_binding)[gid.x]`.
    ScaleAddF32 {
        src_group: u32,
        src_binding: u32,
        dst_group: u32,
        dst_binding: u32,
        scale: f32,
        bias: f32,
    },
    /// Custom deterministic compute callback `(invocation, bindings)`.
    Custom(CustomComputeCallback),
}

impl fmt::Debug for SoftwareComputeKernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FillLinearU32 {
                group,
                binding,
                scale,
                bias,
            } => f
                .debug_struct("SoftwareComputeKernel::FillLinearU32")
                .field("group", group)
                .field("binding", binding)
                .field("scale", scale)
                .field("bias", bias)
                .finish(),
            Self::ScaleAddF32 {
                src_group,
                src_binding,
                dst_group,
                dst_binding,
                scale,
                bias,
            } => f
                .debug_struct("SoftwareComputeKernel::ScaleAddF32")
                .field("src_group", src_group)
                .field("src_binding", src_binding)
                .field("dst_group", dst_group)
                .field("dst_binding", dst_binding)
                .field("scale", scale)
                .field("bias", bias)
                .finish(),
            Self::Custom(_) => f.write_str("SoftwareComputeKernel::Custom(<fn>)"),
        }
    }
}

/// Descriptor for creating a `GpuShaderModule` (`GPUShaderModuleDescriptor`).
#[derive(Debug, Clone)]
pub struct ShaderModuleDescriptor {
    pub label: Option<String>,
    pub code: String,
    pub vertex_kernels: BTreeMap<String, SoftwareVertexKernel>,
    pub fragment_kernels: BTreeMap<String, SoftwareFragmentKernel>,
    pub compute_kernels: BTreeMap<String, SoftwareComputeKernel>,
}

impl ShaderModuleDescriptor {
    /// Creates a shader module descriptor from WGSL source code.
    pub fn from_wgsl(label: Option<&str>, code: impl Into<String>) -> Self {
        Self {
            label: label.map(ToString::to_string),
            code: code.into(),
            vertex_kernels: BTreeMap::new(),
            fragment_kernels: BTreeMap::new(),
            compute_kernels: BTreeMap::new(),
        }
    }

    /// Attaches a deterministic software vertex kernel for `entry_point`.
    pub fn with_vertex_kernel(
        mut self,
        entry_point: impl Into<String>,
        kernel: SoftwareVertexKernel,
    ) -> Self {
        self.vertex_kernels.insert(entry_point.into(), kernel);
        self
    }

    /// Attaches a deterministic software fragment kernel for `entry_point`.
    pub fn with_fragment_kernel(
        mut self,
        entry_point: impl Into<String>,
        kernel: SoftwareFragmentKernel,
    ) -> Self {
        self.fragment_kernels.insert(entry_point.into(), kernel);
        self
    }

    /// Attaches a deterministic software compute kernel for `entry_point`.
    pub fn with_compute_kernel(
        mut self,
        entry_point: impl Into<String>,
        kernel: SoftwareComputeKernel,
    ) -> Self {
        self.compute_kernels.insert(entry_point.into(), kernel);
        self
    }
}

/// Compiled WebGPU shader module (`GPUShaderModule`).
#[derive(Debug, Clone)]
pub struct GpuShaderModule {
    id: ShaderModuleId,
    label: Option<String>,
    code: String,
    entry_points: BTreeMap<String, ShaderEntryPoint>,
    vertex_kernels: BTreeMap<String, SoftwareVertexKernel>,
    fragment_kernels: BTreeMap<String, SoftwareFragmentKernel>,
    compute_kernels: BTreeMap<String, SoftwareComputeKernel>,
}

impl GpuShaderModule {
    pub(crate) fn new_validated(
        id: ShaderModuleId,
        desc: &ShaderModuleDescriptor,
    ) -> Result<Self, GpuError> {
        if desc.code.trim().is_empty()
            && desc.vertex_kernels.is_empty()
            && desc.fragment_kernels.is_empty()
            && desc.compute_kernels.is_empty()
        {
            return Err(GpuError::validation(
                "Shader module source code is empty and no software kernels were provided",
            ));
        }

        let mut entry_points = parse_wgsl_entry_points(&desc.code)?;

        // Register any attached software kernels as entry points if not already parsed from WGSL.
        for name in desc.vertex_kernels.keys() {
            entry_points
                .entry(name.clone())
                .or_insert_with(|| ShaderEntryPoint {
                    name: name.clone(),
                    stage: ShaderStageKind::Vertex,
                    workgroup_size: None,
                });
        }
        for name in desc.fragment_kernels.keys() {
            entry_points
                .entry(name.clone())
                .or_insert_with(|| ShaderEntryPoint {
                    name: name.clone(),
                    stage: ShaderStageKind::Fragment,
                    workgroup_size: None,
                });
        }
        for name in desc.compute_kernels.keys() {
            entry_points
                .entry(name.clone())
                .or_insert_with(|| ShaderEntryPoint {
                    name: name.clone(),
                    stage: ShaderStageKind::Compute,
                    workgroup_size: Some([1, 1, 1]),
                });
        }

        Ok(Self {
            id,
            label: desc.label.clone(),
            code: desc.code.clone(),
            entry_points,
            vertex_kernels: desc.vertex_kernels.clone(),
            fragment_kernels: desc.fragment_kernels.clone(),
            compute_kernels: desc.compute_kernels.clone(),
        })
    }

    pub const fn id(&self) -> ShaderModuleId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn entry_points(&self) -> &BTreeMap<String, ShaderEntryPoint> {
        &self.entry_points
    }

    pub fn entry_point(&self, name: &str) -> Option<&ShaderEntryPoint> {
        self.entry_points.get(name)
    }

    pub fn vertex_kernel(&self, name: &str) -> Option<&SoftwareVertexKernel> {
        self.vertex_kernels.get(name)
    }

    pub fn fragment_kernel(&self, name: &str) -> Option<&SoftwareFragmentKernel> {
        self.fragment_kernels.get(name)
    }

    pub fn compute_kernel(&self, name: &str) -> Option<&SoftwareComputeKernel> {
        self.compute_kernels.get(name)
    }
}

/// Lightweight WGSL entry-point parser extracting `@vertex`, `@fragment`, `@compute`,
/// and `@workgroup_size(x, y, z)` annotations from WGSL source.
fn parse_wgsl_entry_points(code: &str) -> Result<BTreeMap<String, ShaderEntryPoint>, GpuError> {
    let mut result = BTreeMap::new();
    let mut pending_stage: Option<ShaderStageKind> = None;
    let mut pending_wg_size: Option<[u32; 3]> = None;

    // Basic balanced-brace sanity check.
    let mut brace_depth: i32 = 0;
    for ch in code.chars() {
        match ch {
            '{' => brace_depth += 1,
            '}' => {
                brace_depth -= 1;
                if brace_depth < 0 {
                    return Err(GpuError::validation(
                        "WGSL syntax error: unmatched closing '}'",
                    ));
                }
            }
            _ => {}
        }
    }
    if brace_depth != 0 {
        return Err(GpuError::validation(
            "WGSL syntax error: unclosed '{' brace",
        ));
    }

    for raw_line in code.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.contains("@vertex") {
            pending_stage = Some(ShaderStageKind::Vertex);
        }
        if line.contains("@fragment") {
            pending_stage = Some(ShaderStageKind::Fragment);
        }
        if line.contains("@compute") {
            pending_stage = Some(ShaderStageKind::Compute);
        }
        if let Some(idx) = line.find("@workgroup_size(") {
            let after = &line[idx + "@workgroup_size(".len()..];
            if let Some(end) = after.find(')') {
                let inner = &after[..end];
                let mut dims = [1u32, 1u32, 1u32];
                for (i, part) in inner.split(',').enumerate() {
                    if i >= 3 {
                        return Err(GpuError::validation(
                            "WGSL @workgroup_size accepts at most 3 dimensions",
                        ));
                    }
                    let trimmed = part.trim().trim_end_matches(['u', 'i']);
                    if trimmed.is_empty() {
                        continue;
                    }
                    let val: u32 = trimmed.parse().map_err(|_| {
                        GpuError::validation(format!(
                            "Invalid @workgroup_size literal '{trimmed}'"
                        ))
                    })?;
                    dims[i] = val;
                }
                pending_wg_size = Some(dims);
            }
        }
        if let Some(fn_pos) = line.find("fn ")
            && let Some(stage) = pending_stage.take()
        {
            let rest = line[fn_pos + 3..].trim_start();
            let name_end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            let fn_name = &rest[..name_end];
            if !fn_name.is_empty() {
                let wg = if stage == ShaderStageKind::Compute {
                    Some(pending_wg_size.take().unwrap_or([1, 1, 1]))
                } else {
                    pending_wg_size = None;
                    None
                };
                result.insert(
                    fn_name.to_string(),
                    ShaderEntryPoint {
                        name: fn_name.to_string(),
                        stage,
                        workgroup_size: wg,
                    },
                );
            }
        }
    }

    Ok(result)
}

// ============================================================================
// Section 6: Vertex Formats, Blend State, Depth-Stencil & Render/Compute Pipelines
// ============================================================================

/// Vertex attribute format (`GPUVertexFormat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VertexFormat {
    Uint8x2,
    Uint8x4,
    Sint8x2,
    Sint8x4,
    Unorm8x2,
    Unorm8x4,
    Snorm8x2,
    Snorm8x4,
    Uint16x2,
    Uint16x4,
    Sint16x2,
    Sint16x4,
    Unorm16x2,
    Unorm16x4,
    Snorm16x2,
    Snorm16x4,
    Float16x2,
    Float16x4,
    Float32,
    Float32x2,
    Float32x3,
    Float32x4,
    Uint32,
    Uint32x2,
    Uint32x3,
    Uint32x4,
    Sint32,
    Sint32x2,
    Sint32x3,
    Sint32x4,
    Unorm10_10_10_2,
}

impl VertexFormat {
    /// Byte size of one vertex attribute element.
    pub const fn byte_size(self) -> u64 {
        match self {
            Self::Uint8x2 | Self::Sint8x2 | Self::Unorm8x2 | Self::Snorm8x2 => 2,
            Self::Uint8x4
            | Self::Sint8x4
            | Self::Unorm8x4
            | Self::Snorm8x4
            | Self::Uint16x2
            | Self::Sint16x2
            | Self::Unorm16x2
            | Self::Snorm16x2
            | Self::Float16x2
            | Self::Float32
            | Self::Uint32
            | Self::Sint32
            | Self::Unorm10_10_10_2 => 4,
            Self::Uint16x4
            | Self::Sint16x4
            | Self::Unorm16x4
            | Self::Snorm16x4
            | Self::Float16x4
            | Self::Float32x2
            | Self::Uint32x2
            | Self::Sint32x2 => 8,
            Self::Float32x3 | Self::Uint32x3 | Self::Sint32x3 => 12,
            Self::Float32x4 | Self::Uint32x4 | Self::Sint32x4 => 16,
        }
    }

    /// Required alignment in bytes for an attribute offset of this format.
    pub const fn offset_alignment(self) -> u64 {
        let size = self.byte_size();
        if size < 4 { size } else { 4 }
    }

    /// Decodes a vertex attribute from raw bytes into a 4-component `[f32; 4]`.
    /// Missing channels default to `(0.0, 0.0, 0.0, 1.0)`.
    pub fn decode_to_vec4(self, bytes: &[u8]) -> [f32; 4] {
        let mut out = [0.0f32, 0.0, 0.0, 1.0];
        if (bytes.len() as u64) < self.byte_size() {
            return out;
        }
        match self {
            Self::Float32 => {
                out[0] = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            }
            Self::Float32x2 => {
                out[0] = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                out[1] = f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            }
            Self::Float32x3 => {
                out[0] = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                out[1] = f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                out[2] = f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
            }
            Self::Float32x4 => {
                out[0] = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                out[1] = f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                out[2] = f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
                out[3] = f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
            }
            Self::Unorm8x4 => {
                out[0] = bytes[0] as f32 / 255.0;
                out[1] = bytes[1] as f32 / 255.0;
                out[2] = bytes[2] as f32 / 255.0;
                out[3] = bytes[3] as f32 / 255.0;
            }
            Self::Unorm8x2 => {
                out[0] = bytes[0] as f32 / 255.0;
                out[1] = bytes[1] as f32 / 255.0;
            }
            Self::Uint8x2 => {
                out[0] = bytes[0] as f32;
                out[1] = bytes[1] as f32;
            }
            Self::Uint8x4 => {
                out[0] = bytes[0] as f32;
                out[1] = bytes[1] as f32;
                out[2] = bytes[2] as f32;
                out[3] = bytes[3] as f32;
            }
            Self::Sint8x2 => {
                out[0] = (bytes[0] as i8) as f32;
                out[1] = (bytes[1] as i8) as f32;
            }
            Self::Sint8x4 => {
                out[0] = (bytes[0] as i8) as f32;
                out[1] = (bytes[1] as i8) as f32;
                out[2] = (bytes[2] as i8) as f32;
                out[3] = (bytes[3] as i8) as f32;
            }
            Self::Snorm8x2 => {
                out[0] = ((bytes[0] as i8) as f32 / 127.0).clamp(-1.0, 1.0);
                out[1] = ((bytes[1] as i8) as f32 / 127.0).clamp(-1.0, 1.0);
            }
            Self::Snorm8x4 => {
                for i in 0..4 {
                    out[i] = ((bytes[i] as i8) as f32 / 127.0).clamp(-1.0, 1.0);
                }
            }
            Self::Float16x2 => {
                out[0] = f16_to_f32(u16::from_le_bytes([bytes[0], bytes[1]]));
                out[1] = f16_to_f32(u16::from_le_bytes([bytes[2], bytes[3]]));
            }
            Self::Float16x4 => {
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = f16_to_f32(u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]));
                }
            }
            Self::Uint32 => {
                out[0] = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32;
            }
            Self::Uint32x2 => {
                out[0] = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32;
                out[1] = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as f32;
            }
            Self::Uint32x3 => {
                for (i, slot) in out.iter_mut().enumerate().take(3) {
                    let o = i * 4;
                    *slot =
                        u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
                            as f32;
                }
            }
            Self::Uint32x4 => {
                for (i, slot) in out.iter_mut().enumerate() {
                    let o = i * 4;
                    *slot =
                        u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
                            as f32;
                }
            }
            Self::Sint32 => {
                out[0] = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32;
            }
            Self::Sint32x2 => {
                out[0] = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32;
                out[1] = i32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as f32;
            }
            Self::Sint32x3 => {
                for (i, slot) in out.iter_mut().enumerate().take(3) {
                    let o = i * 4;
                    *slot =
                        i32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
                            as f32;
                }
            }
            Self::Sint32x4 => {
                for (i, slot) in out.iter_mut().enumerate() {
                    let o = i * 4;
                    *slot =
                        i32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
                            as f32;
                }
            }
            Self::Unorm10_10_10_2 => {
                let p = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                out[0] = (p & 0x3FF) as f32 / 1023.0;
                out[1] = ((p >> 10) & 0x3FF) as f32 / 1023.0;
                out[2] = ((p >> 20) & 0x3FF) as f32 / 1023.0;
                out[3] = ((p >> 30) & 0x3) as f32 / 3.0;
            }
            Self::Uint16x2 | Self::Uint16x4 => {
                let n = if matches!(self, Self::Uint16x2) { 2 } else { 4 };
                for (i, slot) in out.iter_mut().enumerate().take(n) {
                    *slot = u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]) as f32;
                }
            }
            Self::Sint16x2 | Self::Sint16x4 => {
                let n = if matches!(self, Self::Sint16x2) { 2 } else { 4 };
                for (i, slot) in out.iter_mut().enumerate().take(n) {
                    *slot = i16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]) as f32;
                }
            }
            Self::Unorm16x2 | Self::Unorm16x4 => {
                let n = if matches!(self, Self::Unorm16x2) { 2 } else { 4 };
                for (i, slot) in out.iter_mut().enumerate().take(n) {
                    *slot = u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]) as f32 / 65535.0;
                }
            }
            Self::Snorm16x2 | Self::Snorm16x4 => {
                let n = if matches!(self, Self::Snorm16x2) { 2 } else { 4 };
                for (i, slot) in out.iter_mut().enumerate().take(n) {
                    *slot = (i16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]) as f32 / 32767.0)
                        .clamp(-1.0, 1.0);
                }
            }
        }
        out
    }
}

/// Vertex buffer step mode (`GPUVertexStepMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VertexStepMode {
    #[default]
    Vertex,
    Instance,
}

/// Single vertex attribute within a vertex buffer layout (`GPUVertexAttribute`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VertexAttribute {
    pub format: VertexFormat,
    pub offset: u64,
    pub shader_location: u32,
}

/// Vertex buffer layout (`GPUVertexBufferLayout`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VertexBufferLayout {
    pub array_stride: u64,
    pub step_mode: VertexStepMode,
    pub attributes: Vec<VertexAttribute>,
}

/// Color/alpha blend factor (`GPUBlendFactor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendFactor {
    Zero,
    #[default]
    One,
    Src,
    OneMinusSrc,
    SrcAlpha,
    OneMinusSrcAlpha,
    Dst,
    OneMinusDst,
    DstAlpha,
    OneMinusDstAlpha,
    SrcAlphaSaturated,
    Constant,
    OneMinusConstant,
}

/// Blend equation operation (`GPUBlendOperation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendOperation {
    #[default]
    Add,
    Subtract,
    ReverseSubtract,
    Min,
    Max,
}

/// Single color or alpha channel blend equation (`GPUBlendComponent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlendComponent {
    pub src_factor: BlendFactor,
    pub dst_factor: BlendFactor,
    pub operation: BlendOperation,
}

impl Default for BlendComponent {
    fn default() -> Self {
        Self::REPLACE
    }
}

impl BlendComponent {
    pub const REPLACE: Self = Self {
        src_factor: BlendFactor::One,
        dst_factor: BlendFactor::Zero,
        operation: BlendOperation::Add,
    };

    pub const OVER: Self = Self {
        src_factor: BlendFactor::SrcAlpha,
        dst_factor: BlendFactor::OneMinusSrcAlpha,
        operation: BlendOperation::Add,
    };
}

/// Full RGBA blend state (`GPUBlendState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BlendState {
    pub color: BlendComponent,
    pub alpha: BlendComponent,
}

impl BlendState {
    /// Standard non-premultiplied alpha blending (`src * src.a + dst * (1 - src.a)`).
    pub const ALPHA_BLENDING: Self = Self {
        color: BlendComponent::OVER,
        alpha: BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::OneMinusSrcAlpha,
            operation: BlendOperation::Add,
        },
    };

    /// Premultiplied alpha blending (`src + dst * (1 - src.a)`).
    pub const PREMULTIPLIED_ALPHA_BLENDING: Self = Self {
        color: BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::OneMinusSrcAlpha,
            operation: BlendOperation::Add,
        },
        alpha: BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::OneMinusSrcAlpha,
            operation: BlendOperation::Add,
        },
    };

    /// Additive blending (`src + dst`).
    pub const ADDITIVE: Self = Self {
        color: BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::One,
            operation: BlendOperation::Add,
        },
        alpha: BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::One,
            operation: BlendOperation::Add,
        },
    };

    /// Evaluates this blend state for linear `[r, g, b, a]` source, destination, and blend constant.
    pub fn blend_rgba(self, src: [f32; 4], dst: [f32; 4], constant: [f32; 4]) -> [f32; 4] {
        let eval_rgb_factor = |factor: BlendFactor| -> [f32; 3] {
            match factor {
                BlendFactor::Zero => [0.0, 0.0, 0.0],
                BlendFactor::One => [1.0, 1.0, 1.0],
                BlendFactor::Src => [src[0], src[1], src[2]],
                BlendFactor::OneMinusSrc => [1.0 - src[0], 1.0 - src[1], 1.0 - src[2]],
                BlendFactor::SrcAlpha => [src[3], src[3], src[3]],
                BlendFactor::OneMinusSrcAlpha => [1.0 - src[3], 1.0 - src[3], 1.0 - src[3]],
                BlendFactor::Dst => [dst[0], dst[1], dst[2]],
                BlendFactor::OneMinusDst => [1.0 - dst[0], 1.0 - dst[1], 1.0 - dst[2]],
                BlendFactor::DstAlpha => [dst[3], dst[3], dst[3]],
                BlendFactor::OneMinusDstAlpha => [1.0 - dst[3], 1.0 - dst[3], 1.0 - dst[3]],
                BlendFactor::SrcAlphaSaturated => {
                    let f = src[3].min(1.0 - dst[3]);
                    [f, f, f]
                }
                BlendFactor::Constant => [constant[0], constant[1], constant[2]],
                BlendFactor::OneMinusConstant => {
                    [1.0 - constant[0], 1.0 - constant[1], 1.0 - constant[2]]
                }
            }
        };
        let eval_a_factor = |factor: BlendFactor| -> f32 {
            match factor {
                BlendFactor::Zero => 0.0,
                BlendFactor::One | BlendFactor::SrcAlphaSaturated => 1.0,
                BlendFactor::Src | BlendFactor::SrcAlpha => src[3],
                BlendFactor::OneMinusSrc | BlendFactor::OneMinusSrcAlpha => 1.0 - src[3],
                BlendFactor::Dst | BlendFactor::DstAlpha => dst[3],
                BlendFactor::OneMinusDst | BlendFactor::OneMinusDstAlpha => 1.0 - dst[3],
                BlendFactor::Constant => constant[3],
                BlendFactor::OneMinusConstant => 1.0 - constant[3],
            }
        };
        let apply_op = |op: BlendOperation, s: f32, sf: f32, d: f32, df: f32| -> f32 {
            match op {
                BlendOperation::Add => s * sf + d * df,
                BlendOperation::Subtract => s * sf - d * df,
                BlendOperation::ReverseSubtract => d * df - s * sf,
                BlendOperation::Min => s.min(d),
                BlendOperation::Max => s.max(d),
            }
        };

        let sf_rgb = eval_rgb_factor(self.color.src_factor);
        let df_rgb = eval_rgb_factor(self.color.dst_factor);
        let sf_a = eval_a_factor(self.alpha.src_factor);
        let df_a = eval_a_factor(self.alpha.dst_factor);

        [
            apply_op(self.color.operation, src[0], sf_rgb[0], dst[0], df_rgb[0]),
            apply_op(self.color.operation, src[1], sf_rgb[1], dst[1], df_rgb[1]),
            apply_op(self.color.operation, src[2], sf_rgb[2], dst[2], df_rgb[2]),
            apply_op(self.alpha.operation, src[3], sf_a, dst[3], df_a),
        ]
    }
}

/// Color channel write mask (`GPUColorWriteFlags`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorWrites(u32);

impl Default for ColorWrites {
    fn default() -> Self {
        Self::ALL
    }
}

impl ColorWrites {
    pub const NONE: Self = Self(0);
    pub const RED: Self = Self(0x1);
    pub const GREEN: Self = Self(0x2);
    pub const BLUE: Self = Self(0x4);
    pub const ALPHA: Self = Self(0x8);
    pub const ALL: Self = Self(0xF);

    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & 0xF)
    }

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Color target state for a fragment output (`GPUColorTargetState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorTargetState {
    pub format: TextureFormat,
    pub blend: Option<BlendState>,
    pub write_mask: ColorWrites,
}

/// Per-face stencil test state (`GPUStencilFaceState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StencilFaceState {
    pub compare: CompareFunction,
    pub fail_op: StencilOperation,
    pub depth_fail_op: StencilOperation,
    pub pass_op: StencilOperation,
}

/// Depth and stencil pipeline state (`GPUDepthStencilState`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DepthStencilState {
    pub format: TextureFormat,
    pub depth_write_enabled: bool,
    pub depth_compare: CompareFunction,
    pub stencil_front: StencilFaceState,
    pub stencil_back: StencilFaceState,
    pub stencil_read_mask: u32,
    pub stencil_write_mask: u32,
    pub depth_bias: i32,
    pub depth_bias_slope_scale: f32,
    pub depth_bias_clamp: f32,
}

/// Primitive assembly pipeline state (`GPUPrimitiveState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrimitiveState {
    pub topology: PrimitiveTopology,
    pub strip_index_format: Option<IndexFormat>,
    pub front_face: FrontFace,
    pub cull_mode: CullMode,
    pub unclipped_depth: bool,
}

/// Multisampling state (`GPUMultisampleState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultisampleState {
    pub count: u32,
    pub mask: u32,
    pub alpha_to_coverage_enabled: bool,
}

impl Default for MultisampleState {
    fn default() -> Self {
        Self {
            count: 1,
            mask: !0,
            alpha_to_coverage_enabled: false,
        }
    }
}

/// Vertex stage state (`GPUVertexState`).
#[derive(Debug, Clone)]
pub struct VertexState {
    pub module: ShaderModuleId,
    pub entry_point: String,
    pub buffers: Vec<VertexBufferLayout>,
}

/// Fragment stage state (`GPUFragmentState`).
#[derive(Debug, Clone)]
pub struct FragmentState {
    pub module: ShaderModuleId,
    pub entry_point: String,
    pub targets: Vec<Option<ColorTargetState>>,
}

/// Descriptor for creating a `GpuRenderPipeline` (`GPURenderPipelineDescriptor`).
#[derive(Debug, Clone)]
pub struct RenderPipelineDescriptor {
    pub label: Option<String>,
    pub layout: PipelineLayoutId,
    pub vertex: VertexState,
    pub primitive: PrimitiveState,
    pub depth_stencil: Option<DepthStencilState>,
    pub multisample: MultisampleState,
    pub fragment: Option<FragmentState>,
}

/// Validated WebGPU render pipeline (`GPURenderPipeline`).
#[derive(Debug, Clone)]
pub struct GpuRenderPipeline {
    id: RenderPipelineId,
    label: Option<String>,
    layout: PipelineLayoutId,
    vertex: VertexState,
    primitive: PrimitiveState,
    depth_stencil: Option<DepthStencilState>,
    multisample: MultisampleState,
    fragment: Option<FragmentState>,
}

impl GpuRenderPipeline {
    pub const fn id(&self) -> RenderPipelineId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub const fn layout(&self) -> PipelineLayoutId {
        self.layout
    }

    pub fn vertex(&self) -> &VertexState {
        &self.vertex
    }

    pub const fn primitive(&self) -> PrimitiveState {
        self.primitive
    }

    pub const fn depth_stencil(&self) -> Option<DepthStencilState> {
        self.depth_stencil
    }

    pub const fn multisample(&self) -> MultisampleState {
        self.multisample
    }

    pub fn fragment(&self) -> Option<&FragmentState> {
        self.fragment.as_ref()
    }
}

/// Compute stage state (`GPUProgrammableStage`).
#[derive(Debug, Clone)]
pub struct ComputeState {
    pub module: ShaderModuleId,
    pub entry_point: String,
}

/// Descriptor for creating a `GpuComputePipeline` (`GPUComputePipelineDescriptor`).
#[derive(Debug, Clone)]
pub struct ComputePipelineDescriptor {
    pub label: Option<String>,
    pub layout: PipelineLayoutId,
    pub compute: ComputeState,
}

/// Validated WebGPU compute pipeline (`GPUComputePipeline`).
#[derive(Debug, Clone)]
pub struct GpuComputePipeline {
    id: ComputePipelineId,
    label: Option<String>,
    layout: PipelineLayoutId,
    compute: ComputeState,
    workgroup_size: [u32; 3],
}

impl GpuComputePipeline {
    pub const fn id(&self) -> ComputePipelineId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub const fn layout(&self) -> PipelineLayoutId {
        self.layout
    }

    pub fn compute(&self) -> &ComputeState {
        &self.compute
    }

    pub const fn workgroup_size(&self) -> [u32; 3] {
        self.workgroup_size
    }
}

// ============================================================================
// Section 7: Command Encoders, Pass Encoders, Command Buffers & Queue
// ============================================================================

/// Buffer source/destination info for texture copies (`GPUTexelCopyBufferInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TexelCopyBufferInfo {
    pub buffer: BufferId,
    pub layout: TexelCopyBufferLayout,
}

/// Texture source/destination info for copies (`GPUTexelCopyTextureInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TexelCopyTextureInfo {
    pub texture: TextureId,
    pub mip_level: u32,
    pub origin: Origin3d,
    pub aspect: TextureAspect,
}

/// Color attachment descriptor for a render pass (`GPURenderPassColorAttachment`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderPassColorAttachment {
    pub view: TextureViewId,
    pub resolve_target: Option<TextureViewId>,
    pub load_op: LoadOp<Color>,
    pub store_op: StoreOp,
}

/// Depth/stencil attachment descriptor for a render pass (`GPURenderPassDepthStencilAttachment`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderPassDepthStencilAttachment {
    pub view: TextureViewId,
    pub depth_load_op: Option<LoadOp<f32>>,
    pub depth_store_op: Option<StoreOp>,
    pub depth_read_only: bool,
    pub stencil_load_op: Option<LoadOp<u32>>,
    pub stencil_store_op: Option<StoreOp>,
    pub stencil_read_only: bool,
}

/// Descriptor for beginning a render pass (`GPURenderPassDescriptor`).
#[derive(Debug, Clone, Default)]
pub struct RenderPassDescriptor {
    pub label: Option<String>,
    pub color_attachments: Vec<Option<RenderPassColorAttachment>>,
    pub depth_stencil_attachment: Option<RenderPassDepthStencilAttachment>,
}

/// Descriptor for beginning a compute pass (`GPUComputePassDescriptor`).
#[derive(Debug, Clone, Default)]
pub struct ComputePassDescriptor {
    pub label: Option<String>,
}

/// Recorded command inside a render pass.
#[derive(Debug, Clone)]
pub enum RenderPassCommand {
    SetPipeline(RenderPipelineId),
    SetBindGroup {
        index: u32,
        bind_group: BindGroupId,
        dynamic_offsets: Vec<u32>,
    },
    SetVertexBuffer {
        slot: u32,
        buffer: BufferId,
        offset: u64,
        size: Option<u64>,
    },
    SetIndexBuffer {
        buffer: BufferId,
        format: IndexFormat,
        offset: u64,
        size: Option<u64>,
    },
    SetViewport(Viewport),
    SetScissorRect(ScissorRect),
    SetBlendConstant(Color),
    SetStencilReference(u32),
    Draw {
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    },
    DrawIndexed {
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        base_vertex: i32,
        first_instance: u32,
    },
    DrawIndirect {
        indirect_buffer: BufferId,
        indirect_offset: u64,
    },
    DrawIndexedIndirect {
        indirect_buffer: BufferId,
        indirect_offset: u64,
    },
    PushDebugGroup(String),
    PopDebugGroup,
    InsertDebugMarker(String),
}

/// Recorded command inside a compute pass.
#[derive(Debug, Clone)]
pub enum ComputePassCommand {
    SetPipeline(ComputePipelineId),
    SetBindGroup {
        index: u32,
        bind_group: BindGroupId,
        dynamic_offsets: Vec<u32>,
    },
    DispatchWorkgroups {
        x: u32,
        y: u32,
        z: u32,
    },
    DispatchWorkgroupsIndirect {
        indirect_buffer: BufferId,
        indirect_offset: u64,
    },
    PushDebugGroup(String),
    PopDebugGroup,
    InsertDebugMarker(String),
}

/// Top-level recorded command inside a `GpuCommandBuffer`.
#[derive(Debug, Clone)]
pub enum GpuCommand {
    CopyBufferToBuffer {
        src: BufferId,
        src_offset: u64,
        dst: BufferId,
        dst_offset: u64,
        size: u64,
    },
    CopyBufferToTexture {
        src: TexelCopyBufferInfo,
        dst: TexelCopyTextureInfo,
        copy_size: Extent3d,
    },
    CopyTextureToBuffer {
        src: TexelCopyTextureInfo,
        dst: TexelCopyBufferInfo,
        copy_size: Extent3d,
    },
    CopyTextureToTexture {
        src: TexelCopyTextureInfo,
        dst: TexelCopyTextureInfo,
        copy_size: Extent3d,
    },
    ClearBuffer {
        buffer: BufferId,
        offset: u64,
        size: u64,
    },
    RenderPass {
        descriptor: RenderPassDescriptor,
        target_width: u32,
        target_height: u32,
        commands: Vec<RenderPassCommand>,
    },
    ComputePass {
        descriptor: ComputePassDescriptor,
        commands: Vec<ComputePassCommand>,
    },
    PushDebugGroup(String),
    PopDebugGroup,
    InsertDebugMarker(String),
}

/// Set of all resource IDs referenced by a recorded `GpuCommandBuffer`, used
/// at `queue.submit()` time to detect destroyed resources or mapped buffers.
#[derive(Debug, Clone, Default)]
pub struct ReferencedResources {
    pub buffers: BTreeSet<BufferId>,
    pub textures: BTreeSet<TextureId>,
    pub texture_views: BTreeSet<TextureViewId>,
    pub bind_groups: BTreeSet<BindGroupId>,
    pub render_pipelines: BTreeSet<RenderPipelineId>,
    pub compute_pipelines: BTreeSet<ComputePipelineId>,
}

/// Encoder lifecycle state per W3C WebGPU spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderState {
    Open,
    Locked,
    Ended,
}

/// Immutable recorded command buffer (`GPUCommandBuffer`).
#[derive(Debug, Clone)]
pub struct GpuCommandBuffer {
    id: CommandBufferId,
    label: Option<String>,
    device_id: DeviceId,
    commands: Vec<GpuCommand>,
    referenced: ReferencedResources,
    submitted: bool,
}

impl GpuCommandBuffer {
    pub const fn id(&self) -> CommandBufferId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub const fn device_id(&self) -> DeviceId {
        self.device_id
    }

    pub fn commands(&self) -> &[GpuCommand] {
        &self.commands
    }

    pub fn referenced(&self) -> &ReferencedResources {
        &self.referenced
    }

    pub const fn is_submitted(&self) -> bool {
        self.submitted
    }
}

/// WebGPU command encoder (`GPUCommandEncoder`).
#[derive(Debug)]
pub struct GpuCommandEncoder {
    id: CommandEncoderId,
    label: Option<String>,
    device_id: DeviceId,
    state: EncoderState,
    commands: Vec<GpuCommand>,
    referenced: ReferencedResources,
    debug_group_depth: u32,
    first_error: Option<GpuError>,
}

impl GpuCommandEncoder {
    pub(crate) fn new(id: CommandEncoderId, device_id: DeviceId, label: Option<String>) -> Self {
        Self {
            id,
            label,
            device_id,
            state: EncoderState::Open,
            commands: Vec::new(),
            referenced: ReferencedResources::default(),
            debug_group_depth: 0,
            first_error: None,
        }
    }

    pub const fn id(&self) -> CommandEncoderId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub const fn state(&self) -> EncoderState {
        self.state
    }

    fn ensure_open(&mut self) -> Result<(), GpuError> {
        match self.state {
            EncoderState::Open => Ok(()),
            EncoderState::Locked => Err(GpuError::validation(format!(
                "CommandEncoder {} is locked by an active pass encoder",
                self.id
            ))),
            EncoderState::Ended => Err(GpuError::validation(format!(
                "CommandEncoder {} has already finished",
                self.id
            ))),
        }
    }

    fn fail(&mut self, device: &mut GpuDevice, err: GpuError) -> GpuError {
        if self.first_error.is_none() {
            self.first_error = Some(err.clone());
        }
        device.record_error(err.clone());
        err
    }

    /// Records `copyBufferToBuffer(src, srcOffset, dst, dstOffset, size)`.
    pub fn copy_buffer_to_buffer(
        &mut self,
        device: &mut GpuDevice,
        src: BufferId,
        src_offset: u64,
        dst: BufferId,
        dst_offset: u64,
        size: u64,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        if !src_offset.is_multiple_of(COPY_BUFFER_ALIGNMENT)
            || !dst_offset.is_multiple_of(COPY_BUFFER_ALIGNMENT)
            || !size.is_multiple_of(COPY_BUFFER_ALIGNMENT)
        {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "copy_buffer_to_buffer offsets ({src_offset}, {dst_offset}) and size ({size}) must be multiples of {COPY_BUFFER_ALIGNMENT}"
                )),
            ));
        }
        if src == dst {
            return Err(self.fail(
                device,
                GpuError::validation(
                    "copy_buffer_to_buffer source and destination buffers must be distinct",
                ),
            ));
        }

        let src_buf = match device.buffer(src) {
            Some(b) => b,
            None => {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!("Unknown source buffer {src}")),
                ));
            }
        };
        if !src_buf.usage().contains(BufferUsage::COPY_SRC) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "Source buffer {src} lacks BufferUsage::COPY_SRC"
                )),
            ));
        }
        let src_end = src_offset
            .checked_add(size)
            .filter(|&e| e <= src_buf.size())
            .ok_or_else(|| {
                GpuError::validation(format!(
                    "copy_buffer_to_buffer source range [{src_offset}, +{size}) out of bounds (size {})",
                    src_buf.size()
                ))
            });
        if let Err(e) = src_end {
            return Err(self.fail(device, e));
        }

        let dst_buf = match device.buffer(dst) {
            Some(b) => b,
            None => {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!("Unknown destination buffer {dst}")),
                ));
            }
        };
        if !dst_buf.usage().contains(BufferUsage::COPY_DST) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "Destination buffer {dst} lacks BufferUsage::COPY_DST"
                )),
            ));
        }
        let dst_end = dst_offset
            .checked_add(size)
            .filter(|&e| e <= dst_buf.size())
            .ok_or_else(|| {
                GpuError::validation(format!(
                    "copy_buffer_to_buffer destination range [{dst_offset}, +{size}) out of bounds (size {})",
                    dst_buf.size()
                ))
            });
        if let Err(e) = dst_end {
            return Err(self.fail(device, e));
        }

        self.referenced.buffers.insert(src);
        self.referenced.buffers.insert(dst);
        self.commands.push(GpuCommand::CopyBufferToBuffer {
            src,
            src_offset,
            dst,
            dst_offset,
            size,
        });
        Ok(())
    }

    /// Records `copyBufferToTexture(source, destination, copySize)`.
    pub fn copy_buffer_to_texture(
        &mut self,
        device: &mut GpuDevice,
        src: TexelCopyBufferInfo,
        dst: TexelCopyTextureInfo,
        copy_size: Extent3d,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        let src_buf = match device.buffer(src.buffer) {
            Some(b) => b,
            None => {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!("Unknown source buffer {}", src.buffer)),
                ));
            }
        };
        if !src_buf.usage().contains(BufferUsage::COPY_SRC) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "Source buffer {} lacks BufferUsage::COPY_SRC",
                    src.buffer
                )),
            ));
        }
        let src_size = src_buf.size();

        let dst_tex = match device.texture(dst.texture) {
            Some(t) => t,
            None => {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!("Unknown destination texture {}", dst.texture)),
                ));
            }
        };
        if !dst_tex.usage().contains(TextureUsage::COPY_DST) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "Destination texture {} lacks TextureUsage::COPY_DST",
                    dst.texture
                )),
            ));
        }
        if dst_tex.sample_count() != 1 {
            return Err(self.fail(
                device,
                GpuError::validation("Cannot copy buffer to multisampled texture"),
            ));
        }
        if let Err(e) = MipLevelCalculator::validate_buffer_texture_copy(
            src_size,
            src.layout,
            dst_tex.format(),
            dst_tex.dimension(),
            dst_tex.size(),
            dst_tex.mip_level_count(),
            dst.mip_level,
            dst.origin,
            copy_size,
            dst.aspect,
            true,
        ) {
            return Err(self.fail(device, e));
        }

        self.referenced.buffers.insert(src.buffer);
        self.referenced.textures.insert(dst.texture);
        self.commands.push(GpuCommand::CopyBufferToTexture {
            src,
            dst,
            copy_size,
        });
        Ok(())
    }

    /// Records `copyTextureToBuffer(source, destination, copySize)`.
    pub fn copy_texture_to_buffer(
        &mut self,
        device: &mut GpuDevice,
        src: TexelCopyTextureInfo,
        dst: TexelCopyBufferInfo,
        copy_size: Extent3d,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        let src_tex = match device.texture(src.texture) {
            Some(t) => t,
            None => {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!("Unknown source texture {}", src.texture)),
                ));
            }
        };
        if !src_tex.usage().contains(TextureUsage::COPY_SRC) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "Source texture {} lacks TextureUsage::COPY_SRC",
                    src.texture
                )),
            ));
        }
        if src_tex.sample_count() != 1 {
            return Err(self.fail(
                device,
                GpuError::validation("Cannot copy multisampled texture to buffer"),
            ));
        }
        let tex_fmt = src_tex.format();
        let tex_dim = src_tex.dimension();
        let tex_size = src_tex.size();
        let tex_mips = src_tex.mip_level_count();

        let dst_buf = match device.buffer(dst.buffer) {
            Some(b) => b,
            None => {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!("Unknown destination buffer {}", dst.buffer)),
                ));
            }
        };
        if !dst_buf.usage().contains(BufferUsage::COPY_DST) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "Destination buffer {} lacks BufferUsage::COPY_DST",
                    dst.buffer
                )),
            ));
        }

        if let Err(e) = MipLevelCalculator::validate_buffer_texture_copy(
            dst_buf.size(),
            dst.layout,
            tex_fmt,
            tex_dim,
            tex_size,
            tex_mips,
            src.mip_level,
            src.origin,
            copy_size,
            src.aspect,
            true,
        ) {
            return Err(self.fail(device, e));
        }

        self.referenced.textures.insert(src.texture);
        self.referenced.buffers.insert(dst.buffer);
        self.commands.push(GpuCommand::CopyTextureToBuffer {
            src,
            dst,
            copy_size,
        });
        Ok(())
    }

    /// Records `copyTextureToTexture(source, destination, copySize)`.
    pub fn copy_texture_to_texture(
        &mut self,
        device: &mut GpuDevice,
        src: TexelCopyTextureInfo,
        dst: TexelCopyTextureInfo,
        copy_size: Extent3d,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        let src_tex = match device.texture(src.texture) {
            Some(t) => t,
            None => {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!("Unknown source texture {}", src.texture)),
                ));
            }
        };
        if !src_tex.usage().contains(TextureUsage::COPY_SRC) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "Source texture {} lacks TextureUsage::COPY_SRC",
                    src.texture
                )),
            ));
        }
        let dst_tex = match device.texture(dst.texture) {
            Some(t) => t,
            None => {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!("Unknown destination texture {}", dst.texture)),
                ));
            }
        };
        if !dst_tex.usage().contains(TextureUsage::COPY_DST) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "Destination texture {} lacks TextureUsage::COPY_DST",
                    dst.texture
                )),
            ));
        }
        if !src_tex.format().is_view_format_compatible(dst_tex.format()) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "copy_texture_to_texture incompatible formats {:?} -> {:?}",
                    src_tex.format(),
                    dst_tex.format()
                )),
            ));
        }
        if src_tex.sample_count() != dst_tex.sample_count() {
            return Err(self.fail(
                device,
                GpuError::validation("copy_texture_to_texture sample counts must match"),
            ));
        }
        if src.mip_level >= src_tex.mip_level_count() || dst.mip_level >= dst_tex.mip_level_count()
        {
            return Err(self.fail(
                device,
                GpuError::validation("copy_texture_to_texture mip_level out of bounds"),
            ));
        }
        let src_ext =
            MipLevelCalculator::mip_extent(src_tex.dimension(), src_tex.size(), src.mip_level);
        let dst_ext =
            MipLevelCalculator::mip_extent(dst_tex.dimension(), dst_tex.size(), dst.mip_level);
        if src.origin.x.saturating_add(copy_size.width) > src_ext.width
            || src.origin.y.saturating_add(copy_size.height) > src_ext.height
            || src.origin.z.saturating_add(copy_size.depth_or_array_layers)
                > src_ext.depth_or_array_layers
            || dst.origin.x.saturating_add(copy_size.width) > dst_ext.width
            || dst.origin.y.saturating_add(copy_size.height) > dst_ext.height
            || dst.origin.z.saturating_add(copy_size.depth_or_array_layers)
                > dst_ext.depth_or_array_layers
        {
            return Err(self.fail(
                device,
                GpuError::validation("copy_texture_to_texture region out of bounds"),
            ));
        }

        self.referenced.textures.insert(src.texture);
        self.referenced.textures.insert(dst.texture);
        self.commands.push(GpuCommand::CopyTextureToTexture {
            src,
            dst,
            copy_size,
        });
        Ok(())
    }

    /// Records `clearBuffer(buffer, offset, size)`.
    pub fn clear_buffer(
        &mut self,
        device: &mut GpuDevice,
        buffer: BufferId,
        offset: u64,
        size: Option<u64>,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        let buf = match device.buffer(buffer) {
            Some(b) => b,
            None => {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!("Unknown buffer {buffer} in clear_buffer")),
                ));
            }
        };
        if !buf.usage().contains(BufferUsage::COPY_DST) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "Buffer {buffer} lacks BufferUsage::COPY_DST for clear_buffer"
                )),
            ));
        }
        if !offset.is_multiple_of(CLEAR_BUFFER_ALIGNMENT) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "clear_buffer offset ({offset}) must be a multiple of {CLEAR_BUFFER_ALIGNMENT}"
                )),
            ));
        }
        if offset > buf.size() {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "clear_buffer offset ({offset}) exceeds buffer size ({})",
                    buf.size()
                )),
            ));
        }
        let clear_size = size.unwrap_or(buf.size() - offset);
        if !clear_size.is_multiple_of(CLEAR_BUFFER_ALIGNMENT) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "clear_buffer size ({clear_size}) must be a multiple of {CLEAR_BUFFER_ALIGNMENT}"
                )),
            ));
        }
        if offset.checked_add(clear_size).is_none_or(|e| e > buf.size()) {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "clear_buffer range [{offset}, +{clear_size}) exceeds buffer size ({})",
                    buf.size()
                )),
            ));
        }

        self.referenced.buffers.insert(buffer);
        self.commands.push(GpuCommand::ClearBuffer {
            buffer,
            offset,
            size: clear_size,
        });
        Ok(())
    }

    /// Pushes a debug group onto the command encoder.
    pub fn push_debug_group(&mut self, device: &mut GpuDevice, label: impl Into<String>) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        self.debug_group_depth += 1;
        self.commands.push(GpuCommand::PushDebugGroup(label.into()));
        Ok(())
    }

    /// Pops a debug group from the command encoder.
    pub fn pop_debug_group(&mut self, device: &mut GpuDevice) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        if self.debug_group_depth == 0 {
            return Err(self.fail(
                device,
                GpuError::validation("pop_debug_group called with no matching push_debug_group"),
            ));
        }
        self.debug_group_depth -= 1;
        self.commands.push(GpuCommand::PopDebugGroup);
        Ok(())
    }

    /// Inserts a debug marker into the command stream.
    pub fn insert_debug_marker(
        &mut self,
        device: &mut GpuDevice,
        label: impl Into<String>,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        self.commands
            .push(GpuCommand::InsertDebugMarker(label.into()));
        Ok(())
    }

    /// Begins a render pass (`encoder.beginRenderPass(descriptor)`), locking this
    /// command encoder until `GpuRenderPassEncoder::end()` is called.
    pub fn begin_render_pass<'a>(
        &'a mut self,
        device: &mut GpuDevice,
        descriptor: RenderPassDescriptor,
    ) -> Result<GpuRenderPassEncoder<'a>, GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        if descriptor.color_attachments.len() as u32 > device.limits().max_color_attachments {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "RenderPass color_attachments count ({}) exceeds max_color_attachments ({})",
                    descriptor.color_attachments.len(),
                    device.limits().max_color_attachments
                )),
            ));
        }

        let mut target_dims: Option<(u32, u32)> = None;
        let mut total_bytes_per_sample = 0u32;

        for (slot, maybe_att) in descriptor.color_attachments.iter().enumerate() {
            let Some(att) = maybe_att else { continue };
            let view = match device.texture_view(att.view) {
                Some(v) => v,
                None => {
                    return Err(self.fail(
                        device,
                        GpuError::validation(format!(
                            "Color attachment {slot} references unknown view {}",
                            att.view
                        )),
                    ));
                }
            };
            if !view.usage().contains(TextureUsage::RENDER_ATTACHMENT) {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!(
                        "Color attachment {slot} view {} lacks TextureUsage::RENDER_ATTACHMENT",
                        att.view
                    )),
                ));
            }
            if view.format().is_depth_stencil() {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!(
                        "Color attachment {slot} cannot use depth/stencil format {:?}",
                        view.format()
                    )),
                ));
            }
            if view.mip_level_count() != 1 || view.array_layer_count() != 1 {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!(
                        "Color attachment {slot} view must have mip_level_count == 1 and array_layer_count == 1"
                    )),
                ));
            }
            total_bytes_per_sample += view.format().color_target_byte_cost();
            let dims = (view.mip_extent().width, view.mip_extent().height);
            if let Some(prev) = target_dims {
                if prev != dims {
                    return Err(self.fail(
                        device,
                        GpuError::validation(format!(
                            "Color attachment {slot} dimensions {:?} do not match prior attachment {:?}",
                            dims, prev
                        )),
                    ));
                }
            } else {
                target_dims = Some(dims);
            }
            self.referenced.texture_views.insert(att.view);
            self.referenced.textures.insert(view.texture());
            if let Some(resolve) = att.resolve_target {
                let rview = match device.texture_view(resolve) {
                    Some(v) => v,
                    None => {
                        return Err(self.fail(
                            device,
                            GpuError::validation(format!(
                                "Resolve target {resolve} in attachment {slot} does not exist"
                            )),
                        ));
                    }
                };
                if view.sample_count() <= 1 || rview.sample_count() != 1 {
                    return Err(self.fail(
                        device,
                        GpuError::validation(
                            "resolve_target requires multisampled color view and single-sampled resolve view",
                        ),
                    ));
                }
                self.referenced.texture_views.insert(resolve);
                self.referenced.textures.insert(rview.texture());
            }
        }

        if total_bytes_per_sample > device.limits().max_color_attachment_bytes_per_sample {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "Total color attachment bytes per sample ({total_bytes_per_sample}) exceeds limit ({})",
                    device.limits().max_color_attachment_bytes_per_sample
                )),
            ));
        }

        if let Some(ds) = &descriptor.depth_stencil_attachment {
            let view = match device.texture_view(ds.view) {
                Some(v) => v,
                None => {
                    return Err(self.fail(
                        device,
                        GpuError::validation(format!(
                            "Depth-stencil attachment references unknown view {}",
                            ds.view
                        )),
                    ));
                }
            };
            if !view.usage().contains(TextureUsage::RENDER_ATTACHMENT) {
                return Err(self.fail(
                    device,
                    GpuError::validation(
                        "Depth-stencil attachment lacks TextureUsage::RENDER_ATTACHMENT",
                    ),
                ));
            }
            if !view.format().is_depth_stencil() {
                return Err(self.fail(
                    device,
                    GpuError::validation(format!(
                        "Depth-stencil attachment format {:?} is not a depth/stencil format",
                        view.format()
                    )),
                ));
            }
            if view.format().has_depth() && !ds.depth_read_only {
                if ds.depth_load_op.is_none() || ds.depth_store_op.is_none() {
                    return Err(self.fail(
                        device,
                        GpuError::validation(
                            "Writable depth attachment must specify depth_load_op and depth_store_op",
                        ),
                    ));
                }
                if let Some(LoadOp::Clear(d)) = ds.depth_load_op
                    && (!(0.0..=1.0).contains(&d) || !d.is_finite())
                {
                    return Err(self.fail(
                        device,
                        GpuError::validation(format!(
                            "depth_clear_value ({d}) must be in [0.0, 1.0]"
                        )),
                    ));
                }
            }
            let dims = (view.mip_extent().width, view.mip_extent().height);
            if let Some(prev) = target_dims {
                if prev != dims {
                    return Err(self.fail(
                        device,
                        GpuError::validation(format!(
                            "Depth-stencil attachment dimensions {:?} do not match color attachments {:?}",
                            dims, prev
                        )),
                    ));
                }
            } else {
                target_dims = Some(dims);
            }
            self.referenced.texture_views.insert(ds.view);
            self.referenced.textures.insert(view.texture());
        }

        let (target_width, target_height) = match target_dims {
            Some(d) => d,
            None => {
                return Err(self.fail(
                    device,
                    GpuError::validation(
                        "RenderPass must have at least one color or depth-stencil attachment",
                    ),
                ));
            }
        };

        self.state = EncoderState::Locked;
        Ok(GpuRenderPassEncoder {
            encoder: self,
            descriptor,
            target_width,
            target_height,
            commands: Vec::new(),
            ended: false,
            debug_group_depth: 0,
        })
    }

    /// Begins a compute pass (`encoder.beginComputePass(descriptor)`), locking
    /// this command encoder until `GpuComputePassEncoder::end()` is called.
    pub fn begin_compute_pass<'a>(
        &'a mut self,
        device: &mut GpuDevice,
        descriptor: ComputePassDescriptor,
    ) -> Result<GpuComputePassEncoder<'a>, GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        self.state = EncoderState::Locked;
        Ok(GpuComputePassEncoder {
            encoder: self,
            descriptor,
            commands: Vec::new(),
            ended: false,
            debug_group_depth: 0,
        })
    }

    /// Finishes recording and produces an immutable `GpuCommandBuffer`.
    pub fn finish(mut self, device: &mut GpuDevice) -> Result<GpuCommandBuffer, GpuError> {
        if let Err(e) = self.ensure_open() {
            return Err(self.fail(device, e));
        }
        if self.debug_group_depth != 0 {
            return Err(self.fail(
                device,
                GpuError::validation(format!(
                    "CommandEncoder {} finished with {} unclosed debug group(s)",
                    self.id, self.debug_group_depth
                )),
            ));
        }
        self.state = EncoderState::Ended;
        if let Some(err) = self.first_error.take() {
            return Err(err);
        }
        let id = device.alloc_command_buffer_id();
        Ok(GpuCommandBuffer {
            id,
            label: self.label,
            device_id: self.device_id,
            commands: self.commands,
            referenced: self.referenced,
            submitted: false,
        })
    }
}

/// Active render pass encoder (`GPURenderPassEncoder`).
pub struct GpuRenderPassEncoder<'a> {
    encoder: &'a mut GpuCommandEncoder,
    descriptor: RenderPassDescriptor,
    target_width: u32,
    target_height: u32,
    commands: Vec<RenderPassCommand>,
    ended: bool,
    debug_group_depth: u32,
}

impl<'a> GpuRenderPassEncoder<'a> {
    fn ensure_active(&self) -> Result<(), GpuError> {
        if self.ended {
            return Err(GpuError::validation("RenderPassEncoder has already ended"));
        }
        Ok(())
    }

    /// Binds a render pipeline (`pass.setPipeline(pipeline)`).
    pub fn set_pipeline(
        &mut self,
        device: &mut GpuDevice,
        pipeline: RenderPipelineId,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        if device.render_pipeline(pipeline).is_none() {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!("Unknown render pipeline {pipeline}")),
            ));
        }
        self.encoder.referenced.render_pipelines.insert(pipeline);
        self.commands.push(RenderPassCommand::SetPipeline(pipeline));
        Ok(())
    }

    /// Binds a bind group at slot `index` (`pass.setBindGroup(index, bindGroup, dynamicOffsets)`).
    pub fn set_bind_group(
        &mut self,
        device: &mut GpuDevice,
        index: u32,
        bind_group: BindGroupId,
        dynamic_offsets: &[u32],
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        if index >= device.limits().max_bind_groups {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "Bind group index ({index}) >= max_bind_groups ({})",
                    device.limits().max_bind_groups
                )),
            ));
        }
        if let Err(e) = device.validate_bind_group_dynamic_offsets(bind_group, dynamic_offsets) {
            return Err(self.encoder.fail(device, e));
        }
        self.encoder.referenced.bind_groups.insert(bind_group);
        self.commands.push(RenderPassCommand::SetBindGroup {
            index,
            bind_group,
            dynamic_offsets: dynamic_offsets.to_vec(),
        });
        Ok(())
    }

    /// Binds a vertex buffer at `slot` (`pass.setVertexBuffer(slot, buffer, offset, size)`).
    pub fn set_vertex_buffer(
        &mut self,
        device: &mut GpuDevice,
        slot: u32,
        buffer: BufferId,
        offset: u64,
        size: Option<u64>,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        if slot >= device.limits().max_vertex_buffers {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "Vertex buffer slot ({slot}) >= max_vertex_buffers ({})",
                    device.limits().max_vertex_buffers
                )),
            ));
        }
        let buf = match device.buffer(buffer) {
            Some(b) => b,
            None => {
                return Err(self.encoder.fail(
                    device,
                    GpuError::validation(format!("Unknown vertex buffer {buffer}")),
                ));
            }
        };
        if !buf.usage().contains(BufferUsage::VERTEX) {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!("Buffer {buffer} lacks BufferUsage::VERTEX")),
            ));
        }
        if !offset.is_multiple_of(4) || offset > buf.size() {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "Vertex buffer offset ({offset}) must be 4-byte aligned and <= buffer size ({})",
                    buf.size()
                )),
            ));
        }
        if let Some(sz) = size
            && offset.checked_add(sz).is_none_or(|e| e > buf.size())
        {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "Vertex buffer range [{offset}, +{sz}) exceeds buffer size ({})",
                    buf.size()
                )),
            ));
        }
        self.encoder.referenced.buffers.insert(buffer);
        self.commands.push(RenderPassCommand::SetVertexBuffer {
            slot,
            buffer,
            offset,
            size,
        });
        Ok(())
    }

    /// Binds an index buffer (`pass.setIndexBuffer(buffer, format, offset, size)`).
    pub fn set_index_buffer(
        &mut self,
        device: &mut GpuDevice,
        buffer: BufferId,
        format: IndexFormat,
        offset: u64,
        size: Option<u64>,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        let buf = match device.buffer(buffer) {
            Some(b) => b,
            None => {
                return Err(self.encoder.fail(
                    device,
                    GpuError::validation(format!("Unknown index buffer {buffer}")),
                ));
            }
        };
        if !buf.usage().contains(BufferUsage::INDEX) {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!("Buffer {buffer} lacks BufferUsage::INDEX")),
            ));
        }
        let align = format.byte_size();
        if !offset.is_multiple_of(align) || offset > buf.size() {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "Index buffer offset ({offset}) must be a multiple of {align} and <= buffer size ({})",
                    buf.size()
                )),
            ));
        }
        if let Some(sz) = size
            && offset.checked_add(sz).is_none_or(|e| e > buf.size())
        {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "Index buffer range [{offset}, +{sz}) exceeds buffer size ({})",
                    buf.size()
                )),
            ));
        }
        self.encoder.referenced.buffers.insert(buffer);
        self.commands.push(RenderPassCommand::SetIndexBuffer {
            buffer,
            format,
            offset,
            size,
        });
        Ok(())
    }

    /// Sets the dynamic viewport (`pass.setViewport(...)`).
    pub fn set_viewport(
        &mut self,
        device: &mut GpuDevice,
        viewport: Viewport,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        if let Err(e) = viewport.validate(self.target_width, self.target_height) {
            return Err(self.encoder.fail(device, e));
        }
        self.commands.push(RenderPassCommand::SetViewport(viewport));
        Ok(())
    }

    /// Sets the dynamic scissor rectangle (`pass.setScissorRect(...)`).
    pub fn set_scissor_rect(
        &mut self,
        device: &mut GpuDevice,
        rect: ScissorRect,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        if let Err(e) = rect.validate(self.target_width, self.target_height) {
            return Err(self.encoder.fail(device, e));
        }
        self.commands.push(RenderPassCommand::SetScissorRect(rect));
        Ok(())
    }

    /// Sets the blend constant color (`pass.setBlendConstant(color)`).
    pub fn set_blend_constant(
        &mut self,
        device: &mut GpuDevice,
        color: Color,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        self.commands
            .push(RenderPassCommand::SetBlendConstant(color));
        Ok(())
    }

    /// Sets the stencil reference value (`pass.setStencilReference(reference)`).
    pub fn set_stencil_reference(
        &mut self,
        device: &mut GpuDevice,
        reference: u32,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        self.commands
            .push(RenderPassCommand::SetStencilReference(reference));
        Ok(())
    }

    /// Records a non-indexed draw call (`pass.draw(...)`).
    pub fn draw(
        &mut self,
        device: &mut GpuDevice,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        self.commands.push(RenderPassCommand::Draw {
            vertex_count,
            instance_count,
            first_vertex,
            first_instance,
        });
        Ok(())
    }

    /// Records an indexed draw call (`pass.drawIndexed(...)`).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_indexed(
        &mut self,
        device: &mut GpuDevice,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        base_vertex: i32,
        first_instance: u32,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        self.commands.push(RenderPassCommand::DrawIndexed {
            index_count,
            instance_count,
            first_index,
            base_vertex,
            first_instance,
        });
        Ok(())
    }

    /// Records an indirect draw call (`pass.drawIndirect(buffer, offset)`).
    pub fn draw_indirect(
        &mut self,
        device: &mut GpuDevice,
        indirect_buffer: BufferId,
        indirect_offset: u64,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        let buf = match device.buffer(indirect_buffer) {
            Some(b) => b,
            None => {
                return Err(self.encoder.fail(
                    device,
                    GpuError::validation(format!("Unknown indirect buffer {indirect_buffer}")),
                ));
            }
        };
        if !buf.usage().contains(BufferUsage::INDIRECT) {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "Buffer {indirect_buffer} lacks BufferUsage::INDIRECT"
                )),
            ));
        }
        if !indirect_offset.is_multiple_of(4)
            || indirect_offset
                .checked_add(DRAW_INDIRECT_ARGS_SIZE)
                .is_none_or(|e| e > buf.size())
        {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "draw_indirect offset ({indirect_offset}) must be 4-byte aligned with {DRAW_INDIRECT_ARGS_SIZE} bytes available"
                )),
            ));
        }
        self.encoder.referenced.buffers.insert(indirect_buffer);
        self.commands.push(RenderPassCommand::DrawIndirect {
            indirect_buffer,
            indirect_offset,
        });
        Ok(())
    }

    /// Records an indexed indirect draw call (`pass.drawIndexedIndirect(buffer, offset)`).
    pub fn draw_indexed_indirect(
        &mut self,
        device: &mut GpuDevice,
        indirect_buffer: BufferId,
        indirect_offset: u64,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        let buf = match device.buffer(indirect_buffer) {
            Some(b) => b,
            None => {
                return Err(self.encoder.fail(
                    device,
                    GpuError::validation(format!("Unknown indirect buffer {indirect_buffer}")),
                ));
            }
        };
        if !buf.usage().contains(BufferUsage::INDIRECT) {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "Buffer {indirect_buffer} lacks BufferUsage::INDIRECT"
                )),
            ));
        }
        if !indirect_offset.is_multiple_of(4)
            || indirect_offset
                .checked_add(DRAW_INDEXED_INDIRECT_ARGS_SIZE)
                .is_none_or(|e| e > buf.size())
        {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "draw_indexed_indirect offset ({indirect_offset}) must be 4-byte aligned with {DRAW_INDEXED_INDIRECT_ARGS_SIZE} bytes available"
                )),
            ));
        }
        self.encoder.referenced.buffers.insert(indirect_buffer);
        self.commands.push(RenderPassCommand::DrawIndexedIndirect {
            indirect_buffer,
            indirect_offset,
        });
        Ok(())
    }

    pub fn push_debug_group(
        &mut self,
        device: &mut GpuDevice,
        label: impl Into<String>,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        self.debug_group_depth += 1;
        self.commands
            .push(RenderPassCommand::PushDebugGroup(label.into()));
        Ok(())
    }

    pub fn pop_debug_group(&mut self, device: &mut GpuDevice) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        if self.debug_group_depth == 0 {
            return Err(self.encoder.fail(
                device,
                GpuError::validation("RenderPass pop_debug_group without matching push"),
            ));
        }
        self.debug_group_depth -= 1;
        self.commands.push(RenderPassCommand::PopDebugGroup);
        Ok(())
    }

    pub fn insert_debug_marker(
        &mut self,
        device: &mut GpuDevice,
        label: impl Into<String>,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        self.commands
            .push(RenderPassCommand::InsertDebugMarker(label.into()));
        Ok(())
    }

    /// Ends the render pass (`pass.end()`) and unlocks the parent command encoder.
    pub fn end(mut self, device: &mut GpuDevice) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        self.ended = true;
        self.encoder.state = EncoderState::Open;
        if self.debug_group_depth != 0 {
            return Err(self.encoder.fail(
                device,
                GpuError::validation("RenderPass ended with unclosed debug group(s)"),
            ));
        }
        self.encoder.commands.push(GpuCommand::RenderPass {
            descriptor: std::mem::take(&mut self.descriptor),
            target_width: self.target_width,
            target_height: self.target_height,
            commands: std::mem::take(&mut self.commands),
        });
        Ok(())
    }
}

impl Drop for GpuRenderPassEncoder<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.encoder.state = EncoderState::Open;
        }
    }
}

/// Active compute pass encoder (`GPUComputePassEncoder`).
pub struct GpuComputePassEncoder<'a> {
    encoder: &'a mut GpuCommandEncoder,
    descriptor: ComputePassDescriptor,
    commands: Vec<ComputePassCommand>,
    ended: bool,
    debug_group_depth: u32,
}

impl<'a> GpuComputePassEncoder<'a> {
    fn ensure_active(&self) -> Result<(), GpuError> {
        if self.ended {
            return Err(GpuError::validation("ComputePassEncoder has already ended"));
        }
        Ok(())
    }

    /// Binds a compute pipeline (`pass.setPipeline(pipeline)`).
    pub fn set_pipeline(
        &mut self,
        device: &mut GpuDevice,
        pipeline: ComputePipelineId,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        if device.compute_pipeline(pipeline).is_none() {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!("Unknown compute pipeline {pipeline}")),
            ));
        }
        self.encoder.referenced.compute_pipelines.insert(pipeline);
        self.commands
            .push(ComputePassCommand::SetPipeline(pipeline));
        Ok(())
    }

    /// Binds a bind group at `index` (`pass.setBindGroup(index, bindGroup, dynamicOffsets)`).
    pub fn set_bind_group(
        &mut self,
        device: &mut GpuDevice,
        index: u32,
        bind_group: BindGroupId,
        dynamic_offsets: &[u32],
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        if index >= device.limits().max_bind_groups {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "Bind group index ({index}) >= max_bind_groups ({})",
                    device.limits().max_bind_groups
                )),
            ));
        }
        if let Err(e) = device.validate_bind_group_dynamic_offsets(bind_group, dynamic_offsets) {
            return Err(self.encoder.fail(device, e));
        }
        self.encoder.referenced.bind_groups.insert(bind_group);
        self.commands.push(ComputePassCommand::SetBindGroup {
            index,
            bind_group,
            dynamic_offsets: dynamic_offsets.to_vec(),
        });
        Ok(())
    }

    /// Records a compute dispatch (`pass.dispatchWorkgroups(x, y, z)`).
    pub fn dispatch_workgroups(
        &mut self,
        device: &mut GpuDevice,
        x: u32,
        y: u32,
        z: u32,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        let max_wg = device.limits().max_compute_workgroups_per_dimension;
        if x > max_wg || y > max_wg || z > max_wg {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "dispatch_workgroups ({x}, {y}, {z}) exceeds max_compute_workgroups_per_dimension ({max_wg})"
                )),
            ));
        }
        self.commands
            .push(ComputePassCommand::DispatchWorkgroups { x, y, z });
        Ok(())
    }

    /// Records an indirect compute dispatch (`pass.dispatchWorkgroupsIndirect(buffer, offset)`).
    pub fn dispatch_workgroups_indirect(
        &mut self,
        device: &mut GpuDevice,
        indirect_buffer: BufferId,
        indirect_offset: u64,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        let buf = match device.buffer(indirect_buffer) {
            Some(b) => b,
            None => {
                return Err(self.encoder.fail(
                    device,
                    GpuError::validation(format!("Unknown indirect buffer {indirect_buffer}")),
                ));
            }
        };
        if !buf.usage().contains(BufferUsage::INDIRECT) {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "Buffer {indirect_buffer} lacks BufferUsage::INDIRECT"
                )),
            ));
        }
        if !indirect_offset.is_multiple_of(4)
            || indirect_offset
                .checked_add(DISPATCH_INDIRECT_ARGS_SIZE)
                .is_none_or(|e| e > buf.size())
        {
            return Err(self.encoder.fail(
                device,
                GpuError::validation(format!(
                    "dispatch_workgroups_indirect offset ({indirect_offset}) must be 4-byte aligned with {DISPATCH_INDIRECT_ARGS_SIZE} bytes available"
                )),
            ));
        }
        self.encoder.referenced.buffers.insert(indirect_buffer);
        self.commands
            .push(ComputePassCommand::DispatchWorkgroupsIndirect {
                indirect_buffer,
                indirect_offset,
            });
        Ok(())
    }

    pub fn push_debug_group(
        &mut self,
        device: &mut GpuDevice,
        label: impl Into<String>,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        self.debug_group_depth += 1;
        self.commands
            .push(ComputePassCommand::PushDebugGroup(label.into()));
        Ok(())
    }

    pub fn pop_debug_group(&mut self, device: &mut GpuDevice) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        if self.debug_group_depth == 0 {
            return Err(self.encoder.fail(
                device,
                GpuError::validation("ComputePass pop_debug_group without matching push"),
            ));
        }
        self.debug_group_depth -= 1;
        self.commands.push(ComputePassCommand::PopDebugGroup);
        Ok(())
    }

    pub fn insert_debug_marker(
        &mut self,
        device: &mut GpuDevice,
        label: impl Into<String>,
    ) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        self.commands
            .push(ComputePassCommand::InsertDebugMarker(label.into()));
        Ok(())
    }

    /// Ends the compute pass (`pass.end()`) and unlocks the parent command encoder.
    pub fn end(mut self, device: &mut GpuDevice) -> Result<(), GpuError> {
        if let Err(e) = self.ensure_active() {
            return Err(self.encoder.fail(device, e));
        }
        self.ended = true;
        self.encoder.state = EncoderState::Open;
        if self.debug_group_depth != 0 {
            return Err(self.encoder.fail(
                device,
                GpuError::validation("ComputePass ended with unclosed debug group(s)"),
            ));
        }
        self.encoder.commands.push(GpuCommand::ComputePass {
            descriptor: std::mem::take(&mut self.descriptor),
            commands: std::mem::take(&mut self.commands),
        });
        Ok(())
    }
}

impl Drop for GpuComputePassEncoder<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.encoder.state = EncoderState::Open;
        }
    }
}

/// Execution telemetry returned by `SoftwareWebGpuExecutor` and `GpuQueue::submit`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecutionStats {
    pub submissions: u64,
    pub commands_executed: u64,
    pub bytes_copied: u64,
    pub render_passes_executed: u64,
    pub draw_calls_executed: u64,
    pub triangles_rasterized: u64,
    pub fragments_shaded: u64,
    pub compute_passes_executed: u64,
    pub workgroups_dispatched: u64,
    pub compute_invocations_executed: u64,
}

impl ExecutionStats {
    pub(crate) fn merge(&mut self, other: Self) {
        self.submissions = self.submissions.saturating_add(other.submissions);
        self.commands_executed = self.commands_executed.saturating_add(other.commands_executed);
        self.bytes_copied = self.bytes_copied.saturating_add(other.bytes_copied);
        self.render_passes_executed = self
            .render_passes_executed
            .saturating_add(other.render_passes_executed);
        self.draw_calls_executed = self
            .draw_calls_executed
            .saturating_add(other.draw_calls_executed);
        self.triangles_rasterized = self
            .triangles_rasterized
            .saturating_add(other.triangles_rasterized);
        self.fragments_shaded = self.fragments_shaded.saturating_add(other.fragments_shaded);
        self.compute_passes_executed = self
            .compute_passes_executed
            .saturating_add(other.compute_passes_executed);
        self.workgroups_dispatched = self
            .workgroups_dispatched
            .saturating_add(other.workgroups_dispatched);
        self.compute_invocations_executed = self
            .compute_invocations_executed
            .saturating_add(other.compute_invocations_executed);
    }
}

/// WebGPU device queue (`GPUQueue`).
#[derive(Debug, Clone)]
pub struct GpuQueue {
    id: QueueId,
    label: Option<String>,
    device_id: DeviceId,
}

impl GpuQueue {
    pub(crate) fn new(id: QueueId, device_id: DeviceId, label: Option<String>) -> Self {
        Self {
            id,
            label,
            device_id,
        }
    }

    pub const fn id(&self) -> QueueId {
        self.id
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub const fn device_id(&self) -> DeviceId {
        self.device_id
    }

    /// Writes `data` directly into `buffer` at `buffer_offset` (`queue.writeBuffer`).
    pub fn write_buffer(
        &self,
        device: &mut GpuDevice,
        buffer: BufferId,
        buffer_offset: u64,
        data: &[u8],
    ) -> Result<(), GpuError> {
        if device.is_destroyed() {
            let err = GpuError::validation("Cannot call queue.write_buffer on a destroyed device");
            device.record_error(err.clone());
            return Err(err);
        }
        if !buffer_offset.is_multiple_of(COPY_BUFFER_ALIGNMENT) {
            let err = GpuError::validation(format!(
                "queue.write_buffer offset ({buffer_offset}) must be a multiple of {COPY_BUFFER_ALIGNMENT}"
            ));
            device.record_error(err.clone());
            return Err(err);
        }
        if !data.len().is_multiple_of(COPY_BUFFER_ALIGNMENT as usize) {
            let err = GpuError::validation(format!(
                "queue.write_buffer data length ({}) must be a multiple of {COPY_BUFFER_ALIGNMENT}",
                data.len()
            ));
            device.record_error(err.clone());
            return Err(err);
        }

        let buf = match device.buffer_mut(buffer) {
            Some(b) => b,
            None => {
                let err = GpuError::validation(format!("Unknown buffer {buffer}"));
                device.record_error(err.clone());
                return Err(err);
            }
        };
        if buf.is_destroyed() {
            let err = GpuError::validation(format!(
                "Cannot write to destroyed buffer {buffer}"
            ));
            device.record_error(err.clone());
            return Err(err);
        }
        if buf.map_state() != BufferMapState::Unmapped {
            let err = GpuError::validation(format!(
                "Cannot call queue.write_buffer on mapped buffer {buffer}"
            ));
            device.record_error(err.clone());
            return Err(err);
        }
        if !buf.usage().contains(BufferUsage::COPY_DST) {
            let err = GpuError::validation(format!(
                "Buffer {buffer} lacks BufferUsage::COPY_DST for queue.write_buffer"
            ));
            device.record_error(err.clone());
            return Err(err);
        }
        let end = buffer_offset
            .checked_add(data.len() as u64)
            .filter(|&e| e <= buf.size());
        let Some(end) = end else {
            let err = GpuError::validation(format!(
                "queue.write_buffer range [{buffer_offset}, +{}) exceeds buffer size ({})",
                data.len(),
                buf.size()
            ));
            device.record_error(err.clone());
            return Err(err);
        };

        let start = buffer_offset as usize;
        let end_usize = end as usize;
        buf.raw_bytes_mut()[start..end_usize].copy_from_slice(data);
        Ok(())
    }

    /// Writes texel `data` directly into a texture subresource (`queue.writeTexture`).
    pub fn write_texture(
        &self,
        device: &mut GpuDevice,
        destination: TexelCopyTextureInfo,
        data: &[u8],
        data_layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) -> Result<(), GpuError> {
        if device.is_destroyed() {
            let err = GpuError::validation("Cannot call queue.write_texture on a destroyed device");
            device.record_error(err.clone());
            return Err(err);
        }
        let tex = match device.texture(destination.texture) {
            Some(t) => t,
            None => {
                let err = GpuError::validation(format!(
                    "Unknown texture {} in queue.write_texture",
                    destination.texture
                ));
                device.record_error(err.clone());
                return Err(err);
            }
        };
        if tex.is_destroyed() {
            let err = GpuError::validation(format!(
                "Cannot write to destroyed texture {}",
                destination.texture
            ));
            device.record_error(err.clone());
            return Err(err);
        }
        if !tex.usage().contains(TextureUsage::COPY_DST) {
            let err = GpuError::validation(format!(
                "Texture {} lacks TextureUsage::COPY_DST for queue.write_texture",
                destination.texture
            ));
            device.record_error(err.clone());
            return Err(err);
        }

        // Per W3C WebGPU spec, queue.writeTexture does NOT require 256-byte bytes_per_row alignment.
        let (bytes_per_row, rows_per_image, bpb) = match MipLevelCalculator::validate_buffer_texture_copy(
            data.len() as u64,
            data_layout,
            tex.format(),
            tex.dimension(),
            tex.size(),
            tex.mip_level_count(),
            destination.mip_level,
            destination.origin,
            size,
            destination.aspect,
            false,
        ) {
            Ok(v) => v,
            Err(e) => {
                device.record_error(e.clone());
                return Err(e);
            }
        };

        if size.is_empty() {
            return Ok(());
        }

        let tex_mut = device
            .texture_mut(destination.texture)
            .ok_or_else(|| GpuError::internal("Texture disappeared"))?;
        copy_linear_bytes_into_texture(
            data,
            data_layout.offset as usize,
            bytes_per_row as usize,
            rows_per_image as usize,
            bpb as usize,
            tex_mut,
            destination.mip_level,
            destination.origin,
            size,
        );
        Ok(())
    }

    /// Submits one or more recorded command buffers for deterministic software execution
    /// (`queue.submit(commandBuffers)`).
    pub fn submit(
        &self,
        device: &mut GpuDevice,
        command_buffers: &mut [GpuCommandBuffer],
    ) -> Result<ExecutionStats, GpuError> {
        if device.is_destroyed() {
            let err = GpuError::validation("Cannot call queue.submit on a destroyed device");
            device.record_error(err.clone());
            return Err(err);
        }

        // Phase 1: Validate every command buffer before executing any command (all-or-nothing).
        for cb in command_buffers.iter() {
            if cb.device_id != self.device_id {
                let err = GpuError::validation(format!(
                    "CommandBuffer {} belongs to {}, not {}",
                    cb.id, cb.device_id, self.device_id
                ));
                device.record_error(err.clone());
                return Err(err);
            }
            if cb.submitted {
                let err = GpuError::validation(format!(
                    "CommandBuffer {} has already been submitted",
                    cb.id
                ));
                device.record_error(err.clone());
                return Err(err);
            }
            if let Err(e) = device.validate_referenced_resources(&cb.referenced) {
                device.record_error(e.clone());
                return Err(e);
            }
        }

        // Phase 2: Mark submitted and execute deterministically via SoftwareWebGpuExecutor.
        let mut total_stats = ExecutionStats {
            submissions: 1,
            ..ExecutionStats::default()
        };
        for cb in command_buffers.iter_mut() {
            cb.submitted = true;
            match SoftwareWebGpuExecutor::execute_command_buffer(device, cb) {
                Ok(stats) => total_stats.merge(stats),
                Err(e) => {
                    device.record_error(e.clone());
                    return Err(e);
                }
            }
        }
        device.stats.merge(total_stats);
        Ok(total_stats)
    }
}

// ============================================================================
// Section 8: GpuDevice Resource Manager & SoftwareWebGpuExecutor
// ============================================================================

/// Logical WebGPU device (`GPUDevice`) managing all resources, validation,
/// error scopes, limits, and software execution state.
pub struct GpuDevice {
    id: DeviceId,
    label: Option<String>,
    features: GpuFeatureSet,
    limits: GpuLimits,
    queue: GpuQueue,
    allocator: IdAllocator,
    error_scopes: ErrorScopeStack,
    destroyed: bool,
    lost_info: Option<DeviceLostInfo>,
    buffers: BTreeMap<BufferId, GpuBuffer>,
    textures: BTreeMap<TextureId, GpuTexture>,
    texture_views: BTreeMap<TextureViewId, GpuTextureView>,
    samplers: BTreeMap<SamplerId, GpuSampler>,
    bind_group_layouts: BTreeMap<BindGroupLayoutId, GpuBindGroupLayout>,
    bind_groups: BTreeMap<BindGroupId, GpuBindGroup>,
    pipeline_layouts: BTreeMap<PipelineLayoutId, GpuPipelineLayout>,
    shader_modules: BTreeMap<ShaderModuleId, GpuShaderModule>,
    render_pipelines: BTreeMap<RenderPipelineId, GpuRenderPipeline>,
    compute_pipelines: BTreeMap<ComputePipelineId, GpuComputePipeline>,
    stats: ExecutionStats,
}

impl GpuDevice {
    pub(crate) fn new_internal(
        id: DeviceId,
        label: Option<String>,
        features: GpuFeatureSet,
        limits: GpuLimits,
        queue_label: Option<String>,
    ) -> Self {
        let queue = GpuQueue::new(QueueId(id.raw()), id, queue_label);
        Self {
            id,
            label,
            features,
            limits,
            queue,
            allocator: IdAllocator::new(),
            error_scopes: ErrorScopeStack::new(),
            destroyed: false,
            lost_info: None,
            buffers: BTreeMap::new(),
            textures: BTreeMap::new(),
            texture_views: BTreeMap::new(),
            samplers: BTreeMap::new(),
            bind_group_layouts: BTreeMap::new(),
            bind_groups: BTreeMap::new(),
            pipeline_layouts: BTreeMap::new(),
            shader_modules: BTreeMap::new(),
            render_pipelines: BTreeMap::new(),
            compute_pipelines: BTreeMap::new(),
            stats: ExecutionStats::default(),
        }
    }

    /// Returns this device's unique identifier.
    pub const fn id(&self) -> DeviceId {
        self.id
    }

    /// Returns the optional debug label.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Returns the features enabled on this device.
    pub fn features(&self) -> &GpuFeatureSet {
        &self.features
    }

    /// Returns the limits enforced by this device.
    pub fn limits(&self) -> &GpuLimits {
        &self.limits
    }

    /// Returns a cloned handle to the device's default `GpuQueue`.
    pub fn queue(&self) -> GpuQueue {
        self.queue.clone()
    }

    /// Returns true if `destroy()` has been called on this device.
    pub const fn is_destroyed(&self) -> bool {
        self.destroyed
    }

    /// Returns device lost metadata if the device has been destroyed or lost.
    pub fn lost_info(&self) -> Option<&DeviceLostInfo> {
        self.lost_info.as_ref()
    }

    /// Returns cumulative execution statistics across all submitted command buffers.
    pub const fn execution_stats(&self) -> ExecutionStats {
        self.stats
    }

    /// Pushes an error scope (`device.pushErrorScope(filter)`).
    pub fn push_error_scope(&mut self, filter: GpuErrorFilter) {
        self.error_scopes.push(filter);
    }

    /// Pops the innermost error scope (`device.popErrorScope()`).
    pub fn pop_error_scope(&mut self) -> Result<Option<GpuError>, GpuError> {
        self.error_scopes.pop()
    }

    /// Returns the current error scope nesting depth.
    pub fn error_scope_depth(&self) -> usize {
        self.error_scopes.depth()
    }

    /// Returns all uncaptured errors recorded on this device.
    pub fn uncaptured_errors(&self) -> &[GpuError] {
        self.error_scopes.uncaptured_errors()
    }

    /// Drains and returns all uncaptured errors recorded on this device.
    pub fn take_uncaptured_errors(&mut self) -> Vec<GpuError> {
        self.error_scopes.take_uncaptured_errors()
    }

    /// Records an error into the device's error scope stack.
    pub fn record_error(&mut self, err: GpuError) {
        self.error_scopes.record(err);
    }

    /// Destroys the device (`device.destroy()`) and all child buffers and textures.
    pub fn destroy(&mut self) {
        if self.destroyed {
            return;
        }
        self.destroyed = true;
        self.lost_info = Some(DeviceLostInfo {
            reason: DeviceLostReason::Destroyed,
            message: format!("Device {} was explicitly destroyed", self.id),
        });
        for buf in self.buffers.values_mut() {
            buf.destroy();
        }
        for tex in self.textures.values_mut() {
            tex.destroy();
        }
    }

    fn ensure_alive(&mut self, op: &str) -> Result<(), GpuError> {
        if self.destroyed {
            let err = GpuError::validation(format!(
                "Cannot execute {op} on destroyed device {}",
                self.id
            ));
            self.record_error(err.clone());
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn alloc_command_buffer_id(&mut self) -> CommandBufferId {
        CommandBufferId(self.allocator.alloc())
    }

    // ---- Resource creation ----

    /// Creates a validated `GpuBuffer` (`device.createBuffer(descriptor)`).
    pub fn create_buffer(&mut self, desc: &BufferDescriptor) -> Result<BufferId, GpuError> {
        self.ensure_alive("create_buffer")?;
        let id = BufferId(self.allocator.alloc());
        match GpuBuffer::new_validated(id, desc, &self.limits) {
            Ok(buf) => {
                self.buffers.insert(id, buf);
                Ok(id)
            }
            Err(e) => {
                self.record_error(e.clone());
                Err(e)
            }
        }
    }

    /// Destroys a buffer owned by this device.
    pub fn destroy_buffer(&mut self, id: BufferId) -> Result<(), GpuError> {
        let Some(buf) = self.buffers.get_mut(&id) else {
            let err = GpuError::validation(format!("Unknown buffer {id}"));
            self.record_error(err.clone());
            return Err(err);
        };
        buf.destroy();
        Ok(())
    }

    /// Creates a validated `GpuTexture` (`device.createTexture(descriptor)`).
    pub fn create_texture(&mut self, desc: &TextureDescriptor) -> Result<TextureId, GpuError> {
        self.ensure_alive("create_texture")?;
        let id = TextureId(self.allocator.alloc());
        match GpuTexture::new_validated(id, desc, &self.limits, &self.features) {
            Ok(tex) => {
                self.textures.insert(id, tex);
                Ok(id)
            }
            Err(e) => {
                self.record_error(e.clone());
                Err(e)
            }
        }
    }

    /// Destroys a texture owned by this device.
    pub fn destroy_texture(&mut self, id: TextureId) -> Result<(), GpuError> {
        let Some(tex) = self.textures.get_mut(&id) else {
            let err = GpuError::validation(format!("Unknown texture {id}"));
            self.record_error(err.clone());
            return Err(err);
        };
        tex.destroy();
        Ok(())
    }

    /// Creates a validated `GpuTextureView` (`texture.createView(descriptor)`).
    pub fn create_texture_view(
        &mut self,
        texture: TextureId,
        desc: &TextureViewDescriptor,
    ) -> Result<TextureViewId, GpuError> {
        self.ensure_alive("create_texture_view")?;
        let tex = match self.textures.get(&texture) {
            Some(t) => t,
            None => {
                let err = GpuError::validation(format!("Unknown texture {texture}"));
                self.record_error(err.clone());
                return Err(err);
            }
        };
        let id = TextureViewId(self.allocator.alloc());
        match GpuTextureView::new_validated(id, tex, desc) {
            Ok(view) => {
                self.texture_views.insert(id, view);
                Ok(id)
            }
            Err(e) => {
                self.record_error(e.clone());
                Err(e)
            }
        }
    }

    /// Creates a validated `GpuSampler` (`device.createSampler(descriptor)`).
    pub fn create_sampler(&mut self, desc: &SamplerDescriptor) -> Result<SamplerId, GpuError> {
        self.ensure_alive("create_sampler")?;
        let id = SamplerId(self.allocator.alloc());
        match GpuSampler::new_validated(id, desc) {
            Ok(sampler) => {
                self.samplers.insert(id, sampler);
                Ok(id)
            }
            Err(e) => {
                self.record_error(e.clone());
                Err(e)
            }
        }
    }

    /// Creates a validated `GpuBindGroupLayout` (`device.createBindGroupLayout(descriptor)`).
    pub fn create_bind_group_layout(
        &mut self,
        desc: &BindGroupLayoutDescriptor,
    ) -> Result<BindGroupLayoutId, GpuError> {
        self.ensure_alive("create_bind_group_layout")?;
        let id = BindGroupLayoutId(self.allocator.alloc());
        match GpuBindGroupLayout::new_validated(id, desc, &self.limits, &self.features) {
            Ok(layout) => {
                self.bind_group_layouts.insert(id, layout);
                Ok(id)
            }
            Err(e) => {
                self.record_error(e.clone());
                Err(e)
            }
        }
    }

    /// Creates a strictly validated `GpuBindGroup` (`device.createBindGroup(descriptor)`).
    pub fn create_bind_group(
        &mut self,
        desc: &BindGroupDescriptor,
    ) -> Result<BindGroupId, GpuError> {
        self.ensure_alive("create_bind_group")?;
        let layout = match self.bind_group_layouts.get(&desc.layout) {
            Some(l) => l.clone(),
            None => {
                let err = GpuError::validation(format!(
                    "Unknown BindGroupLayout {}",
                    desc.layout
                ));
                self.record_error(err.clone());
                return Err(err);
            }
        };

        if desc.entries.len() != layout.entries().len() {
            let err = GpuError::validation(format!(
                "BindGroup entry count ({}) does not match layout {} entry count ({})",
                desc.entries.len(),
                desc.layout,
                layout.entries().len()
            ));
            self.record_error(err.clone());
            return Err(err);
        }

        let mut bindings = BTreeMap::new();
        let mut dynamic_bindings = Vec::new();

        for entry in &desc.entries {
            if bindings.contains_key(&entry.binding) {
                let err = GpuError::validation(format!(
                    "Duplicate binding {} in BindGroup",
                    entry.binding
                ));
                self.record_error(err.clone());
                return Err(err);
            }
            let Some(layout_entry) = layout.entries().get(&entry.binding) else {
                let err = GpuError::validation(format!(
                    "BindGroup binding {} does not exist in layout {}",
                    entry.binding, desc.layout
                ));
                self.record_error(err.clone());
                return Err(err);
            };

            let resolved = match (layout_entry.ty, entry.resource) {
                (BindingType::Buffer(bl), BindingResource::Buffer(bb)) => {
                    let Some(buf) = self.buffers.get(&bb.buffer) else {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {} references unknown buffer {}",
                            entry.binding, bb.buffer
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    };
                    if buf.is_destroyed() {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {} references destroyed buffer {}",
                            entry.binding, bb.buffer
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    let (req_usage, align, max_binding_size) = match bl.ty {
                        BufferBindingType::Uniform => (
                            BufferUsage::UNIFORM,
                            self.limits.min_uniform_buffer_offset_alignment as u64,
                            self.limits.max_uniform_buffer_binding_size,
                        ),
                        BufferBindingType::Storage { .. } => (
                            BufferUsage::STORAGE,
                            self.limits.min_storage_buffer_offset_alignment as u64,
                            self.limits.max_storage_buffer_binding_size,
                        ),
                    };
                    if !buf.usage().contains(req_usage) {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: buffer {} lacks required usage for {:?}",
                            entry.binding, bb.buffer, bl.ty
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if !bb.offset.is_multiple_of(align) {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: buffer offset ({}) must be aligned to {align}",
                            entry.binding, bb.offset
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if bb.offset > buf.size() {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: buffer offset ({}) exceeds buffer size ({})",
                            entry.binding,
                            bb.offset,
                            buf.size()
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    let eff_size = bb.size.unwrap_or(buf.size() - bb.offset);
                    if eff_size == 0 {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: effective buffer binding size must be > 0",
                            entry.binding
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if bb.offset.checked_add(eff_size).is_none_or(|e| e > buf.size()) {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: buffer range [{}, +{}) exceeds buffer size ({})",
                            entry.binding,
                            bb.offset,
                            eff_size,
                            buf.size()
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if eff_size > max_binding_size {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: binding size ({eff_size}) exceeds max ({max_binding_size})",
                            entry.binding
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if eff_size < bl.min_binding_size {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: binding size ({eff_size}) < layout min_binding_size ({})",
                            entry.binding, bl.min_binding_size
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if matches!(bl.ty, BufferBindingType::Storage { .. }) && !eff_size.is_multiple_of(4)
                    {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: storage buffer binding size ({eff_size}) must be a multiple of 4",
                            entry.binding
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if bl.has_dynamic_offset {
                        dynamic_bindings.push(entry.binding);
                    }
                    ResolvedBinding::Buffer {
                        buffer: bb.buffer,
                        offset: bb.offset,
                        size: eff_size,
                        ty: bl.ty,
                        has_dynamic_offset: bl.has_dynamic_offset,
                    }
                }
                (BindingType::Sampler(st), BindingResource::Sampler(sid)) => {
                    let Some(sampler) = self.samplers.get(&sid) else {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {} references unknown sampler {sid}",
                            entry.binding
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    };
                    match st {
                        SamplerBindingType::Comparison => {
                            if !sampler.is_comparison() {
                                let err = GpuError::validation(format!(
                                    "BindGroup binding {} requires a comparison sampler",
                                    entry.binding
                                ));
                                self.record_error(err.clone());
                                return Err(err);
                            }
                        }
                        SamplerBindingType::Filtering => {
                            if sampler.is_comparison() {
                                let err = GpuError::validation(format!(
                                    "BindGroup binding {} requires a non-comparison filtering sampler",
                                    entry.binding
                                ));
                                self.record_error(err.clone());
                                return Err(err);
                            }
                        }
                        SamplerBindingType::NonFiltering => {
                            if sampler.is_comparison() || sampler.is_filtering() {
                                let err = GpuError::validation(format!(
                                    "BindGroup binding {} requires a non-filtering, non-comparison sampler",
                                    entry.binding
                                ));
                                self.record_error(err.clone());
                                return Err(err);
                            }
                        }
                    }
                    ResolvedBinding::Sampler { sampler: sid }
                }
                (BindingType::Texture(tl), BindingResource::TextureView(vid)) => {
                    let Some(view) = self.texture_views.get(&vid) else {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {} references unknown texture view {vid}",
                            entry.binding
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    };
                    let Some(tex) = self.textures.get(&view.texture()) else {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {} view {vid} parent texture missing",
                            entry.binding
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    };
                    if tex.is_destroyed() {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {} references view of destroyed texture {}",
                            entry.binding,
                            tex.id()
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if !view.usage().contains(TextureUsage::TEXTURE_BINDING) {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: view {vid} lacks TextureUsage::TEXTURE_BINDING",
                            entry.binding
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if view.dimension() != tl.view_dimension {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: view dimension {:?} != layout {:?}",
                            entry.binding,
                            view.dimension(),
                            tl.view_dimension
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    let view_ms = view.sample_count() > 1;
                    if view_ms != tl.multisampled {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: view multisampled ({view_ms}) != layout ({})",
                            entry.binding, tl.multisampled
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    let actual_sample = view.format().sample_type(&self.features);
                    let compatible = matches!(
                        (tl.sample_type, actual_sample),
                        (
                            TextureSampleType::Float { filterable: true },
                            TextureSampleType::Float { filterable: true },
                        ) | (
                            TextureSampleType::Float { filterable: false },
                            TextureSampleType::Float { .. },
                        ) | (
                            TextureSampleType::Float { filterable: false },
                            TextureSampleType::Depth,
                        ) | (TextureSampleType::Depth, TextureSampleType::Depth)
                            | (TextureSampleType::Uint, TextureSampleType::Uint)
                            | (TextureSampleType::Sint, TextureSampleType::Sint)
                    );
                    if !compatible {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: texture format {:?} ({:?}) incompatible with layout sample_type {:?}",
                            entry.binding,
                            view.format(),
                            actual_sample,
                            tl.sample_type
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    ResolvedBinding::TextureView {
                        view: vid,
                        texture: view.texture(),
                    }
                }
                (BindingType::StorageTexture(stl), BindingResource::TextureView(vid)) => {
                    let Some(view) = self.texture_views.get(&vid) else {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {} references unknown texture view {vid}",
                            entry.binding
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    };
                    if !view.usage().contains(TextureUsage::STORAGE_BINDING) {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: view {vid} lacks TextureUsage::STORAGE_BINDING",
                            entry.binding
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if view.format() != stl.format {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: storage texture format {:?} != layout {:?}",
                            entry.binding,
                            view.format(),
                            stl.format
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if view.dimension() != stl.view_dimension {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: storage view dimension {:?} != layout {:?}",
                            entry.binding,
                            view.dimension(),
                            stl.view_dimension
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    if view.mip_level_count() != 1 {
                        let err = GpuError::validation(format!(
                            "BindGroup binding {}: storage texture view must have mip_level_count == 1",
                            entry.binding
                        ));
                        self.record_error(err.clone());
                        return Err(err);
                    }
                    ResolvedBinding::TextureView {
                        view: vid,
                        texture: view.texture(),
                    }
                }
                (expected, actual) => {
                    let err = GpuError::validation(format!(
                        "BindGroup binding {} resource type mismatch: layout expects {:?}, got {:?}",
                        entry.binding, expected, actual
                    ));
                    self.record_error(err.clone());
                    return Err(err);
                }
            };
            bindings.insert(entry.binding, resolved);
        }

        dynamic_bindings.sort_unstable();
        let id = BindGroupId(self.allocator.alloc());
        self.bind_groups.insert(
            id,
            GpuBindGroup {
                id,
                label: desc.label.clone(),
                layout: desc.layout,
                bindings,
                dynamic_bindings,
            },
        );
        Ok(id)
    }

    /// Creates a validated `GpuPipelineLayout` (`device.createPipelineLayout(descriptor)`).
    pub fn create_pipeline_layout(
        &mut self,
        desc: &PipelineLayoutDescriptor,
    ) -> Result<PipelineLayoutId, GpuError> {
        self.ensure_alive("create_pipeline_layout")?;
        if desc.bind_group_layouts.len() as u32 > self.limits.max_bind_groups {
            let err = GpuError::validation(format!(
                "PipelineLayout bind_group_layouts count ({}) exceeds max_bind_groups ({})",
                desc.bind_group_layouts.len(),
                self.limits.max_bind_groups
            ));
            self.record_error(err.clone());
            return Err(err);
        }

        let mut total_dyn_uniform = 0u32;
        let mut total_dyn_storage = 0u32;
        let mut v_counts = StageResourceCounts::default();
        let mut f_counts = StageResourceCounts::default();
        let mut c_counts = StageResourceCounts::default();

        for &bgl_id in &desc.bind_group_layouts {
            let Some(bgl) = self.bind_group_layouts.get(&bgl_id) else {
                let err = GpuError::validation(format!(
                    "PipelineLayout references unknown BindGroupLayout {bgl_id}"
                ));
                self.record_error(err.clone());
                return Err(err);
            };
            total_dyn_uniform = total_dyn_uniform.saturating_add(bgl.dynamic_uniform_count);
            total_dyn_storage = total_dyn_storage.saturating_add(bgl.dynamic_storage_count);
            v_counts.add_assign(bgl.vertex_counts);
            f_counts.add_assign(bgl.fragment_counts);
            c_counts.add_assign(bgl.compute_counts);
        }

        if total_dyn_uniform > self.limits.max_dynamic_uniform_buffers_per_pipeline_layout {
            let err = GpuError::validation(format!(
                "PipelineLayout total dynamic uniform buffers ({total_dyn_uniform}) exceeds limit ({})",
                self.limits.max_dynamic_uniform_buffers_per_pipeline_layout
            ));
            self.record_error(err.clone());
            return Err(err);
        }
        if total_dyn_storage > self.limits.max_dynamic_storage_buffers_per_pipeline_layout {
            let err = GpuError::validation(format!(
                "PipelineLayout total dynamic storage buffers ({total_dyn_storage}) exceeds limit ({})",
                self.limits.max_dynamic_storage_buffers_per_pipeline_layout
            ));
            self.record_error(err.clone());
            return Err(err);
        }

        if let Err(e) = v_counts.validate("VERTEX", &self.limits)
            .and_then(|()| f_counts.validate("FRAGMENT", &self.limits))
            .and_then(|()| c_counts.validate("COMPUTE", &self.limits))
        {
            self.record_error(e.clone());
            return Err(e);
        }

        let id = PipelineLayoutId(self.allocator.alloc());
        self.pipeline_layouts.insert(
            id,
            GpuPipelineLayout {
                id,
                label: desc.label.clone(),
                bind_group_layouts: desc.bind_group_layouts.clone(),
            },
        );
        Ok(id)
    }

    /// Creates a validated `GpuShaderModule` (`device.createShaderModule(descriptor)`).
    pub fn create_shader_module(
        &mut self,
        desc: &ShaderModuleDescriptor,
    ) -> Result<ShaderModuleId, GpuError> {
        self.ensure_alive("create_shader_module")?;
        let id = ShaderModuleId(self.allocator.alloc());
        match GpuShaderModule::new_validated(id, desc) {
            Ok(module) => {
                self.shader_modules.insert(id, module);
                Ok(id)
            }
            Err(e) => {
                self.record_error(e.clone());
                Err(e)
            }
        }
    }

    /// Creates a strictly validated `GpuRenderPipeline` (`device.createRenderPipeline(descriptor)`).
    pub fn create_render_pipeline(
        &mut self,
        desc: &RenderPipelineDescriptor,
    ) -> Result<RenderPipelineId, GpuError> {
        self.ensure_alive("create_render_pipeline")?;

        let Some(pl) = self.pipeline_layouts.get(&desc.layout) else {
            let err = GpuError::validation(format!("Unknown PipelineLayout {}", desc.layout));
            self.record_error(err.clone());
            return Err(err);
        };
        let bg_count = pl.bind_group_layouts().len() as u32;

        // Validate vertex module & entry point.
        let Some(vmod) = self.shader_modules.get(&desc.vertex.module) else {
            let err = GpuError::validation(format!(
                "Unknown vertex ShaderModule {}",
                desc.vertex.module
            ));
            self.record_error(err.clone());
            return Err(err);
        };
        match vmod.entry_point(&desc.vertex.entry_point) {
            Some(ep) if ep.stage == ShaderStageKind::Vertex => {}
            _ => {
                let err = GpuError::validation(format!(
                    "Vertex entry point '{}' not found in {}",
                    desc.vertex.entry_point, desc.vertex.module
                ));
                self.record_error(err.clone());
                return Err(err);
            }
        }

        // Validate vertex buffers & attributes.
        let vb_count = desc.vertex.buffers.len() as u32;
        if vb_count > self.limits.max_vertex_buffers {
            let err = GpuError::validation(format!(
                "Vertex buffer count ({vb_count}) exceeds max_vertex_buffers ({})",
                self.limits.max_vertex_buffers
            ));
            self.record_error(err.clone());
            return Err(err);
        }
        if bg_count + vb_count > self.limits.max_bind_groups_plus_vertex_buffers {
            let err = GpuError::validation(format!(
                "bind_groups ({bg_count}) + vertex_buffers ({vb_count}) exceeds max_bind_groups_plus_vertex_buffers ({})",
                self.limits.max_bind_groups_plus_vertex_buffers
            ));
            self.record_error(err.clone());
            return Err(err);
        }

        let mut used_locations = BTreeSet::new();
        let mut total_attrs = 0u32;
        for (slot, vbl) in desc.vertex.buffers.iter().enumerate() {
            if vbl.array_stride > self.limits.max_vertex_buffer_array_stride as u64 {
                let err = GpuError::validation(format!(
                    "Vertex buffer {slot} array_stride ({}) exceeds limit ({})",
                    vbl.array_stride, self.limits.max_vertex_buffer_array_stride
                ));
                self.record_error(err.clone());
                return Err(err);
            }
            if !vbl.array_stride.is_multiple_of(4) {
                let err = GpuError::validation(format!(
                    "Vertex buffer {slot} array_stride ({}) must be a multiple of 4",
                    vbl.array_stride
                ));
                self.record_error(err.clone());
                return Err(err);
            }
            for attr in &vbl.attributes {
                total_attrs += 1;
                if total_attrs > self.limits.max_vertex_attributes {
                    let err = GpuError::validation(format!(
                        "Total vertex attributes ({total_attrs}) exceeds max_vertex_attributes ({})",
                        self.limits.max_vertex_attributes
                    ));
                    self.record_error(err.clone());
                    return Err(err);
                }
                if attr.shader_location >= self.limits.max_vertex_attributes {
                    let err = GpuError::validation(format!(
                        "Vertex attribute shader_location ({}) >= max_vertex_attributes ({})",
                        attr.shader_location, self.limits.max_vertex_attributes
                    ));
                    self.record_error(err.clone());
                    return Err(err);
                }
                if !used_locations.insert(attr.shader_location) {
                    let err = GpuError::validation(format!(
                        "Duplicate vertex attribute shader_location {}",
                        attr.shader_location
                    ));
                    self.record_error(err.clone());
                    return Err(err);
                }
                let align = attr.format.offset_alignment();
                if !attr.offset.is_multiple_of(align) {
                    let err = GpuError::validation(format!(
                        "Vertex attribute location {} offset ({}) must be aligned to {align}",
                        attr.shader_location, attr.offset
                    ));
                    self.record_error(err.clone());
                    return Err(err);
                }
                if vbl.array_stride > 0
                    && attr.offset.saturating_add(attr.format.byte_size()) > vbl.array_stride
                {
                    let err = GpuError::validation(format!(
                        "Vertex attribute location {} [{}, +{}) exceeds array_stride ({})",
                        attr.shader_location,
                        attr.offset,
                        attr.format.byte_size(),
                        vbl.array_stride
                    ));
                    self.record_error(err.clone());
                    return Err(err);
                }
            }
        }

        // Primitive state checks.
        if desc.primitive.strip_index_format.is_some() && !desc.primitive.topology.is_strip() {
            let err = GpuError::validation(
                "strip_index_format may only be set for LineStrip or TriangleStrip topology",
            );
            self.record_error(err.clone());
            return Err(err);
        }
        if desc.primitive.unclipped_depth
            && !self.features.contains(GpuFeatureName::DepthClipControl)
        {
            let err = GpuError::validation(
                "unclipped_depth requires feature 'depth-clip-control'",
            );
            self.record_error(err.clone());
            return Err(err);
        }

        // Multisample checks.
        if desc.multisample.count != 1 && desc.multisample.count != 4 {
            let err = GpuError::validation(format!(
                "Multisample count ({}) must be 1 or 4",
                desc.multisample.count
            ));
            self.record_error(err.clone());
            return Err(err);
        }

        // Depth-stencil checks.
        if let Some(ds) = &desc.depth_stencil {
            if !ds.format.is_depth_stencil() {
                let err = GpuError::validation(format!(
                    "DepthStencilState format {:?} is not a depth/stencil format",
                    ds.format
                ));
                self.record_error(err.clone());
                return Err(err);
            }
            if let Some(req) = ds.format.required_feature()
                && !self.features.contains(req)
            {
                let err = GpuError::validation(format!(
                    "DepthStencilState format {:?} requires feature '{req}'",
                    ds.format
                ));
                self.record_error(err.clone());
                return Err(err);
            }
            if ds.depth_write_enabled && !ds.format.has_depth() {
                let err = GpuError::validation(format!(
                    "depth_write_enabled=true is invalid for format {:?} without depth aspect",
                    ds.format
                ));
                self.record_error(err.clone());
                return Err(err);
            }
        }

        // Fragment stage checks.
        if let Some(frag) = &desc.fragment {
            let Some(fmod) = self.shader_modules.get(&frag.module) else {
                let err = GpuError::validation(format!(
                    "Unknown fragment ShaderModule {}",
                    frag.module
                ));
                self.record_error(err.clone());
                return Err(err);
            };
            match fmod.entry_point(&frag.entry_point) {
                Some(ep) if ep.stage == ShaderStageKind::Fragment => {}
                _ => {
                    let err = GpuError::validation(format!(
                        "Fragment entry point '{}' not found in {}",
                        frag.entry_point, frag.module
                    ));
                    self.record_error(err.clone());
                    return Err(err);
                }
            }
            if frag.targets.len() as u32 > self.limits.max_color_attachments {
                let err = GpuError::validation(format!(
                    "Fragment color target count ({}) exceeds max_color_attachments ({})",
                    frag.targets.len(),
                    self.limits.max_color_attachments
                ));
                self.record_error(err.clone());
                return Err(err);
            }
            let mut total_bytes_per_sample = 0u32;
            for (idx, maybe_target) in frag.targets.iter().enumerate() {
                let Some(target) = maybe_target else {
                    continue;
                };
                if target.format.is_depth_stencil() || !target.format.is_renderable(&self.features)
                {
                    let err = GpuError::validation(format!(
                        "Color target {idx} format {:?} is not a renderable color format",
                        target.format
                    ));
                    self.record_error(err.clone());
                    return Err(err);
                }
                if target.blend.is_some() && !target.format.is_blendable(&self.features) {
                    let err = GpuError::validation(format!(
                        "Color target {idx} format {:?} does not support blending",
                        target.format
                    ));
                    self.record_error(err.clone());
                    return Err(err);
                }
                total_bytes_per_sample += target.format.color_target_byte_cost();
            }
            if total_bytes_per_sample > self.limits.max_color_attachment_bytes_per_sample {
                let err = GpuError::validation(format!(
                    "Pipeline color targets require {total_bytes_per_sample} bytes/sample, exceeding limit ({})",
                    self.limits.max_color_attachment_bytes_per_sample
                ));
                self.record_error(err.clone());
                return Err(err);
            }
        }

        let id = RenderPipelineId(self.allocator.alloc());
        self.render_pipelines.insert(
            id,
            GpuRenderPipeline {
                id,
                label: desc.label.clone(),
                layout: desc.layout,
                vertex: desc.vertex.clone(),
                primitive: desc.primitive,
                depth_stencil: desc.depth_stencil,
                multisample: desc.multisample,
                fragment: desc.fragment.clone(),
            },
        );
        Ok(id)
    }

    /// Creates a strictly validated `GpuComputePipeline` (`device.createComputePipeline(descriptor)`).
    pub fn create_compute_pipeline(
        &mut self,
        desc: &ComputePipelineDescriptor,
    ) -> Result<ComputePipelineId, GpuError> {
        self.ensure_alive("create_compute_pipeline")?;
        if !self.pipeline_layouts.contains_key(&desc.layout) {
            let err = GpuError::validation(format!("Unknown PipelineLayout {}", desc.layout));
            self.record_error(err.clone());
            return Err(err);
        }
        let Some(cmod) = self.shader_modules.get(&desc.compute.module) else {
            let err = GpuError::validation(format!(
                "Unknown compute ShaderModule {}",
                desc.compute.module
            ));
            self.record_error(err.clone());
            return Err(err);
        };
        let wg_size = match cmod.entry_point(&desc.compute.entry_point) {
            Some(ep) if ep.stage == ShaderStageKind::Compute => {
                ep.workgroup_size.unwrap_or([1, 1, 1])
            }
            _ => {
                let err = GpuError::validation(format!(
                    "Compute entry point '{}' not found in {}",
                    desc.compute.entry_point, desc.compute.module
                ));
                self.record_error(err.clone());
                return Err(err);
            }
        };

        if wg_size[0] == 0
            || wg_size[1] == 0
            || wg_size[2] == 0
            || wg_size[0] > self.limits.max_compute_workgroup_size_x
            || wg_size[1] > self.limits.max_compute_workgroup_size_y
            || wg_size[2] > self.limits.max_compute_workgroup_size_z
        {
            let err = GpuError::validation(format!(
                "Compute workgroup_size {:?} out of bounds (max {}, {}, {})",
                wg_size,
                self.limits.max_compute_workgroup_size_x,
                self.limits.max_compute_workgroup_size_y,
                self.limits.max_compute_workgroup_size_z
            ));
            self.record_error(err.clone());
            return Err(err);
        }
        let invocations = (wg_size[0] as u64)
            .saturating_mul(wg_size[1] as u64)
            .saturating_mul(wg_size[2] as u64);
        if invocations > self.limits.max_compute_invocations_per_workgroup as u64 {
            let err = GpuError::validation(format!(
                "Compute workgroup invocations ({invocations}) exceeds max_compute_invocations_per_workgroup ({})",
                self.limits.max_compute_invocations_per_workgroup
            ));
            self.record_error(err.clone());
            return Err(err);
        }

        let id = ComputePipelineId(self.allocator.alloc());
        self.compute_pipelines.insert(
            id,
            GpuComputePipeline {
                id,
                label: desc.label.clone(),
                layout: desc.layout,
                compute: desc.compute.clone(),
                workgroup_size: wg_size,
            },
        );
        Ok(id)
    }

    /// Creates a new `GpuCommandEncoder` (`device.createCommandEncoder(label)`).
    pub fn create_command_encoder(
        &mut self,
        label: Option<&str>,
    ) -> Result<GpuCommandEncoder, GpuError> {
        self.ensure_alive("create_command_encoder")?;
        let id = CommandEncoderId(self.allocator.alloc());
        Ok(GpuCommandEncoder::new(
            id,
            self.id,
            label.map(ToString::to_string),
        ))
    }

    // ---- Resource accessors ----

    pub fn buffer(&self, id: BufferId) -> Option<&GpuBuffer> {
        self.buffers.get(&id)
    }

    pub fn buffer_mut(&mut self, id: BufferId) -> Option<&mut GpuBuffer> {
        self.buffers.get_mut(&id)
    }

    pub fn texture(&self, id: TextureId) -> Option<&GpuTexture> {
        self.textures.get(&id)
    }

    pub fn texture_mut(&mut self, id: TextureId) -> Option<&mut GpuTexture> {
        self.textures.get_mut(&id)
    }

    pub fn texture_view(&self, id: TextureViewId) -> Option<&GpuTextureView> {
        self.texture_views.get(&id)
    }

    pub fn sampler(&self, id: SamplerId) -> Option<&GpuSampler> {
        self.samplers.get(&id)
    }

    pub fn bind_group_layout(&self, id: BindGroupLayoutId) -> Option<&GpuBindGroupLayout> {
        self.bind_group_layouts.get(&id)
    }

    pub fn bind_group(&self, id: BindGroupId) -> Option<&GpuBindGroup> {
        self.bind_groups.get(&id)
    }

    pub fn pipeline_layout(&self, id: PipelineLayoutId) -> Option<&GpuPipelineLayout> {
        self.pipeline_layouts.get(&id)
    }

    pub fn shader_module(&self, id: ShaderModuleId) -> Option<&GpuShaderModule> {
        self.shader_modules.get(&id)
    }

    pub fn render_pipeline(&self, id: RenderPipelineId) -> Option<&GpuRenderPipeline> {
        self.render_pipelines.get(&id)
    }

    pub fn compute_pipeline(&self, id: ComputePipelineId) -> Option<&GpuComputePipeline> {
        self.compute_pipelines.get(&id)
    }

    // ---- Validation helpers ----

    pub(crate) fn validate_bind_group_dynamic_offsets(
        &self,
        bind_group_id: BindGroupId,
        dynamic_offsets: &[u32],
    ) -> Result<(), GpuError> {
        let bg = self
            .bind_groups
            .get(&bind_group_id)
            .ok_or_else(|| GpuError::validation(format!("Unknown BindGroup {bind_group_id}")))?;
        let layout = self.bind_group_layouts.get(&bg.layout()).ok_or_else(|| {
            GpuError::internal(format!("BindGroup {bind_group_id} layout missing"))
        })?;
        if dynamic_offsets.len() != layout.dynamic_offset_count() {
            return Err(GpuError::validation(format!(
                "BindGroup {bind_group_id} expects {} dynamic offset(s), got {}",
                layout.dynamic_offset_count(),
                dynamic_offsets.len()
            )));
        }
        for (&binding_idx, &dyn_off) in bg.dynamic_bindings().iter().zip(dynamic_offsets.iter()) {
            let Some(ResolvedBinding::Buffer {
                buffer,
                offset,
                size,
                ty,
                ..
            }) = bg.bindings().get(&binding_idx)
            else {
                continue;
            };
            let align = match ty {
                BufferBindingType::Uniform => self.limits.min_uniform_buffer_offset_alignment,
                BufferBindingType::Storage { .. } => {
                    self.limits.min_storage_buffer_offset_alignment
                }
            };
            if !dyn_off.is_multiple_of(align) {
                return Err(GpuError::validation(format!(
                    "Dynamic offset ({dyn_off}) for binding {binding_idx} must be aligned to {align}"
                )));
            }
            if let Some(buf) = self.buffers.get(buffer)
                && offset
                    .saturating_add(dyn_off as u64)
                    .saturating_add(*size)
                    > buf.size()
            {
                return Err(GpuError::validation(format!(
                    "Dynamic offset ({dyn_off}) + base offset ({offset}) + size ({size}) exceeds buffer {} size ({})",
                    buffer,
                    buf.size()
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn validate_referenced_resources(
        &self,
        refs: &ReferencedResources,
    ) -> Result<(), GpuError> {
        for &bid in &refs.buffers {
            let buf = self
                .buffers
                .get(&bid)
                .ok_or_else(|| GpuError::validation(format!("Referenced buffer {bid} missing")))?;
            if buf.is_destroyed() {
                return Err(GpuError::validation(format!(
                    "CommandBuffer references destroyed buffer {bid}"
                )));
            }
            if buf.map_state() != BufferMapState::Unmapped {
                return Err(GpuError::validation(format!(
                    "CommandBuffer references mapped buffer {bid} (state {:?})",
                    buf.map_state()
                )));
            }
        }
        for &tid in &refs.textures {
            let tex = self
                .textures
                .get(&tid)
                .ok_or_else(|| GpuError::validation(format!("Referenced texture {tid} missing")))?;
            if tex.is_destroyed() {
                return Err(GpuError::validation(format!(
                    "CommandBuffer references destroyed texture {tid}"
                )));
            }
        }
        for &vid in &refs.texture_views {
            let view = self.texture_views.get(&vid).ok_or_else(|| {
                GpuError::validation(format!("Referenced texture view {vid} missing"))
            })?;
            let tex = self.textures.get(&view.texture()).ok_or_else(|| {
                GpuError::validation(format!(
                    "Referenced texture view {vid} parent texture {} missing",
                    view.texture()
                ))
            })?;
            if tex.is_destroyed() {
                return Err(GpuError::validation(format!(
                    "CommandBuffer references view {vid} of destroyed texture {}",
                    tex.id()
                )));
            }
        }
        for &bgid in &refs.bind_groups {
            let bg = self.bind_groups.get(&bgid).ok_or_else(|| {
                GpuError::validation(format!("Referenced bind group {bgid} missing"))
            })?;
            for resolved in bg.bindings().values() {
                match *resolved {
                    ResolvedBinding::Buffer { buffer, .. } => {
                        let buf = self.buffers.get(&buffer).ok_or_else(|| {
                            GpuError::validation(format!(
                                "BindGroup {bgid} references missing buffer {buffer}"
                            ))
                        })?;
                        if buf.is_destroyed() {
                            return Err(GpuError::validation(format!(
                                "BindGroup {bgid} references destroyed buffer {buffer}"
                            )));
                        }
                        if buf.map_state() != BufferMapState::Unmapped {
                            return Err(GpuError::validation(format!(
                                "BindGroup {bgid} references mapped buffer {buffer}"
                            )));
                        }
                    }
                    ResolvedBinding::TextureView { texture, .. } => {
                        let tex = self.textures.get(&texture).ok_or_else(|| {
                            GpuError::validation(format!(
                                "BindGroup {bgid} references missing texture {texture}"
                            ))
                        })?;
                        if tex.is_destroyed() {
                            return Err(GpuError::validation(format!(
                                "BindGroup {bgid} references destroyed texture {texture}"
                            )));
                        }
                    }
                    ResolvedBinding::Sampler { .. } => {}
                }
            }
        }
        Ok(())
    }
}

// ============================================================================
// Deterministic Software WebGPU Execution Backend
// ============================================================================

/// Deterministic CPU execution engine for recorded `GpuCommandBuffer` streams.
pub struct SoftwareWebGpuExecutor;

impl SoftwareWebGpuExecutor {
    /// Executes all commands in `cb` against `device`'s resource tables.
    pub fn execute_command_buffer(
        device: &mut GpuDevice,
        cb: &GpuCommandBuffer,
    ) -> Result<ExecutionStats, GpuError> {
        let mut stats = ExecutionStats::default();
        for cmd in cb.commands() {
            stats.commands_executed += 1;
            match cmd {
                GpuCommand::CopyBufferToBuffer {
                    src,
                    src_offset,
                    dst,
                    dst_offset,
                    size,
                } => {
                    let s_off = *src_offset as usize;
                    let d_off = *dst_offset as usize;
                    let len = *size as usize;
                    let bytes = {
                        let src_buf = device
                            .buffer(*src)
                            .ok_or_else(|| GpuError::validation(format!("Missing buffer {src}")))?;
                        src_buf.raw_bytes()[s_off..s_off + len].to_vec()
                    };
                    let dst_buf = device
                        .buffer_mut(*dst)
                        .ok_or_else(|| GpuError::validation(format!("Missing buffer {dst}")))?;
                    dst_buf.raw_bytes_mut()[d_off..d_off + len].copy_from_slice(&bytes);
                    stats.bytes_copied = stats.bytes_copied.saturating_add(*size);
                }
                GpuCommand::ClearBuffer {
                    buffer,
                    offset,
                    size,
                } => {
                    let off = *offset as usize;
                    let len = *size as usize;
                    let buf = device
                        .buffer_mut(*buffer)
                        .ok_or_else(|| GpuError::validation(format!("Missing buffer {buffer}")))?;
                    buf.raw_bytes_mut()[off..off + len].fill(0);
                    stats.bytes_copied = stats.bytes_copied.saturating_add(*size);
                }
                GpuCommand::CopyBufferToTexture {
                    src,
                    dst,
                    copy_size,
                } => {
                    if copy_size.is_empty() {
                        continue;
                    }
                    let src_bytes = device
                        .buffer(src.buffer)
                        .ok_or_else(|| {
                            GpuError::validation(format!("Missing buffer {}", src.buffer))
                        })?
                        .raw_bytes()
                        .to_vec();
                    let tex = device.texture_mut(dst.texture).ok_or_else(|| {
                        GpuError::validation(format!("Missing texture {}", dst.texture))
                    })?;
                    let (bpr, rpi, bpb) = MipLevelCalculator::validate_buffer_texture_copy(
                        src_bytes.len() as u64,
                        src.layout,
                        tex.format(),
                        tex.dimension(),
                        tex.size(),
                        tex.mip_level_count(),
                        dst.mip_level,
                        dst.origin,
                        *copy_size,
                        dst.aspect,
                        true,
                    )?;
                    let copied = copy_linear_bytes_into_texture(
                        &src_bytes,
                        src.layout.offset as usize,
                        bpr as usize,
                        rpi as usize,
                        bpb as usize,
                        tex,
                        dst.mip_level,
                        dst.origin,
                        *copy_size,
                    );
                    stats.bytes_copied = stats.bytes_copied.saturating_add(copied);
                }
                GpuCommand::CopyTextureToBuffer {
                    src,
                    dst,
                    copy_size,
                } => {
                    if copy_size.is_empty() {
                        continue;
                    }
                    let (tex_fmt, tex_dim, tex_size, tex_mips, mip_bytes) = {
                        let tex = device.texture(src.texture).ok_or_else(|| {
                            GpuError::validation(format!("Missing texture {}", src.texture))
                        })?;
                        let data = tex
                            .mip_bytes(src.mip_level)
                            .ok_or_else(|| GpuError::validation("Invalid mip level"))?
                            .to_vec();
                        (
                            tex.format(),
                            tex.dimension(),
                            tex.size(),
                            tex.mip_level_count(),
                            data,
                        )
                    };
                    let dst_buf = device.buffer_mut(dst.buffer).ok_or_else(|| {
                        GpuError::validation(format!("Missing buffer {}", dst.buffer))
                    })?;
                    let (bpr, rpi, bpb) = MipLevelCalculator::validate_buffer_texture_copy(
                        dst_buf.size(),
                        dst.layout,
                        tex_fmt,
                        tex_dim,
                        tex_size,
                        tex_mips,
                        src.mip_level,
                        src.origin,
                        *copy_size,
                        src.aspect,
                        true,
                    )?;
                    let copied = copy_texture_into_linear_bytes(
                        &mip_bytes,
                        tex_fmt,
                        tex_dim,
                        tex_size,
                        src.mip_level,
                        src.origin,
                        *copy_size,
                        dst_buf.raw_bytes_mut(),
                        dst.layout.offset as usize,
                        bpr as usize,
                        rpi as usize,
                        bpb as usize,
                    );
                    stats.bytes_copied = stats.bytes_copied.saturating_add(copied);
                }
                GpuCommand::CopyTextureToTexture {
                    src,
                    dst,
                    copy_size,
                } => {
                    if copy_size.is_empty() {
                        continue;
                    }
                    let (src_fmt, src_dim, src_size, src_mip_bytes) = {
                        let t = device.texture(src.texture).ok_or_else(|| {
                            GpuError::validation(format!("Missing texture {}", src.texture))
                        })?;
                        (
                            t.format(),
                            t.dimension(),
                            t.size(),
                            t.mip_bytes(src.mip_level).unwrap_or(&[]).to_vec(),
                        )
                    };
                    let (bw, bh) = src_fmt.block_dimensions();
                    let bpb = src_fmt.bytes_per_block() as usize;
                    let src_ext = MipLevelCalculator::mip_extent(src_dim, src_size, src.mip_level);
                    let src_row_blocks = (src_ext.width.div_ceil(bw)) as usize;
                    let src_rows = (src_ext.height.div_ceil(bh)) as usize;
                    let copy_row_bytes = ((copy_size.width / bw) as usize) * bpb;
                    let copy_rows = (copy_size.height / bh) as usize;

                    let dst_tex = device.texture_mut(dst.texture).ok_or_else(|| {
                        GpuError::validation(format!("Missing texture {}", dst.texture))
                    })?;
                    let dst_ext = MipLevelCalculator::mip_extent(
                        dst_tex.dimension(),
                        dst_tex.size(),
                        dst.mip_level,
                    );
                    let dst_row_blocks = (dst_ext.width.div_ceil(bw)) as usize;
                    let dst_rows = (dst_ext.height.div_ceil(bh)) as usize;
                    let dst_mip_bytes = dst_tex
                        .mip_bytes_mut(dst.mip_level)
                        .ok_or_else(|| GpuError::validation("Invalid dst mip level"))?;

                    let mut copied = 0u64;
                    for z in 0..copy_size.depth_or_array_layers as usize {
                        for row in 0..copy_rows {
                            let sy = (src.origin.y / bh) as usize + row;
                            let sx = (src.origin.x / bw) as usize;
                            let sz = src.origin.z as usize + z;
                            let s_idx = ((sz * src_rows + sy) * src_row_blocks + sx) * bpb;

                            let dy = (dst.origin.y / bh) as usize + row;
                            let dx = (dst.origin.x / bw) as usize;
                            let dz = dst.origin.z as usize + z;
                            let d_idx = ((dz * dst_rows + dy) * dst_row_blocks + dx) * bpb;

                            dst_mip_bytes[d_idx..d_idx + copy_row_bytes]
                                .copy_from_slice(&src_mip_bytes[s_idx..s_idx + copy_row_bytes]);
                            copied += copy_row_bytes as u64;
                        }
                    }
                    stats.bytes_copied = stats.bytes_copied.saturating_add(copied);
                }
                GpuCommand::RenderPass {
                    descriptor,
                    target_width,
                    target_height,
                    commands,
                } => {
                    Self::execute_render_pass(
                        device,
                        descriptor,
                        *target_width,
                        *target_height,
                        commands,
                        &mut stats,
                    )?;
                }
                GpuCommand::ComputePass { commands, .. } => {
                    Self::execute_compute_pass(device, commands, &mut stats)?;
                }
                GpuCommand::PushDebugGroup(_)
                | GpuCommand::PopDebugGroup
                | GpuCommand::InsertDebugMarker(_) => {}
            }
        }
        Ok(stats)
    }

    fn execute_render_pass(
        device: &mut GpuDevice,
        descriptor: &RenderPassDescriptor,
        target_width: u32,
        target_height: u32,
        commands: &[RenderPassCommand],
        stats: &mut ExecutionStats,
    ) -> Result<(), GpuError> {
        stats.render_passes_executed += 1;

        // 1. Perform attachment LoadOp::Clear.
        for att in descriptor.color_attachments.iter().flatten() {
            if let LoadOp::Clear(clear_color) = att.load_op {
                let view = device
                    .texture_view(att.view)
                    .ok_or_else(|| GpuError::validation("Missing color attachment view"))?
                    .clone();
                let tex = device
                    .texture_mut(view.texture())
                    .ok_or_else(|| GpuError::validation("Missing color attachment texture"))?;
                let rgba = clear_color.to_f32_array();
                let mip = view.base_mip_level();
                let layer = view.base_array_layer();
                for y in 0..target_height {
                    for x in 0..target_width {
                        tex.write_texel_rgba(mip, x, y, layer, rgba);
                    }
                }
            }
        }

        if let Some(ds) = &descriptor.depth_stencil_attachment {
            let view = device
                .texture_view(ds.view)
                .ok_or_else(|| GpuError::validation("Missing depth-stencil view"))?
                .clone();
            let tex = device
                .texture_mut(view.texture())
                .ok_or_else(|| GpuError::validation("Missing depth-stencil texture"))?;
            let mip = view.base_mip_level();
            let layer = view.base_array_layer();
            let clear_d = match ds.depth_load_op {
                Some(LoadOp::Clear(d)) => Some(d),
                _ => None,
            };
            let clear_s = match ds.stencil_load_op {
                Some(LoadOp::Clear(s)) => Some((s & 0xFF) as f32),
                _ => None,
            };
            if clear_d.is_some() || clear_s.is_some() {
                for y in 0..target_height {
                    for x in 0..target_width {
                        let cur = tex
                            .read_texel_rgba(mip, x, y, layer)
                            .unwrap_or([1.0, 0.0, 0.0, 1.0]);
                        let d = clear_d.unwrap_or(cur[0]);
                        let s = clear_s.unwrap_or(cur[1]);
                        tex.write_texel_rgba(mip, x, y, layer, [d, s, 0.0, 1.0]);
                    }
                }
            }
        }

        // 2. Dynamic pass state.
        let mut active_pipeline: Option<RenderPipelineId> = None;
        let mut bind_groups: BTreeMap<u32, (BindGroupId, Vec<u32>)> = BTreeMap::new();
        let mut vertex_buffers: BTreeMap<u32, (BufferId, u64, Option<u64>)> = BTreeMap::new();
        let mut index_buffer: Option<(BufferId, IndexFormat, u64, Option<u64>)> = None;
        let mut viewport = Viewport::full(target_width, target_height);
        let mut scissor = ScissorRect::full(target_width, target_height);
        let mut blend_constant = Color::TRANSPARENT;
        let mut stencil_ref: u32 = 0;

        for cmd in commands {
            match cmd {
                RenderPassCommand::SetPipeline(pid) => {
                    active_pipeline = Some(*pid);
                }
                RenderPassCommand::SetBindGroup {
                    index,
                    bind_group,
                    dynamic_offsets,
                } => {
                    bind_groups.insert(*index, (*bind_group, dynamic_offsets.clone()));
                }
                RenderPassCommand::SetVertexBuffer {
                    slot,
                    buffer,
                    offset,
                    size,
                } => {
                    vertex_buffers.insert(*slot, (*buffer, *offset, *size));
                }
                RenderPassCommand::SetIndexBuffer {
                    buffer,
                    format,
                    offset,
                    size,
                } => {
                    index_buffer = Some((*buffer, *format, *offset, *size));
                }
                RenderPassCommand::SetViewport(vp) => viewport = *vp,
                RenderPassCommand::SetScissorRect(sr) => scissor = *sr,
                RenderPassCommand::SetBlendConstant(c) => blend_constant = *c,
                RenderPassCommand::SetStencilReference(r) => stencil_ref = *r,
                RenderPassCommand::Draw {
                    vertex_count,
                    instance_count,
                    first_vertex,
                    first_instance,
                } => {
                    let pid = active_pipeline.ok_or_else(|| {
                        GpuError::validation("RenderPass draw called without an active pipeline")
                    })?;
                    Self::execute_draw_call(
                        device,
                        descriptor,
                        pid,
                        &bind_groups,
                        &vertex_buffers,
                        None,
                        viewport,
                        scissor,
                        blend_constant,
                        stencil_ref,
                        *vertex_count,
                        *instance_count,
                        *first_vertex,
                        0,
                        *first_instance,
                        stats,
                    )?;
                }
                RenderPassCommand::DrawIndexed {
                    index_count,
                    instance_count,
                    first_index,
                    base_vertex,
                    first_instance,
                } => {
                    let pid = active_pipeline.ok_or_else(|| {
                        GpuError::validation(
                            "RenderPass draw_indexed called without an active pipeline",
                        )
                    })?;
                    let ib = index_buffer.ok_or_else(|| {
                        GpuError::validation(
                            "RenderPass draw_indexed called without an active index buffer",
                        )
                    })?;
                    Self::execute_draw_call(
                        device,
                        descriptor,
                        pid,
                        &bind_groups,
                        &vertex_buffers,
                        Some(ib),
                        viewport,
                        scissor,
                        blend_constant,
                        stencil_ref,
                        *index_count,
                        *instance_count,
                        *first_index,
                        *base_vertex,
                        *first_instance,
                        stats,
                    )?;
                }
                RenderPassCommand::DrawIndirect {
                    indirect_buffer,
                    indirect_offset,
                } => {
                    let pid = active_pipeline.ok_or_else(|| {
                        GpuError::validation(
                            "RenderPass draw_indirect called without an active pipeline",
                        )
                    })?;
                    let args = read_indirect_u32s(device, *indirect_buffer, *indirect_offset, 4)?;
                    Self::execute_draw_call(
                        device,
                        descriptor,
                        pid,
                        &bind_groups,
                        &vertex_buffers,
                        None,
                        viewport,
                        scissor,
                        blend_constant,
                        stencil_ref,
                        args[0],
                        args[1],
                        args[2],
                        0,
                        args[3],
                        stats,
                    )?;
                }
                RenderPassCommand::DrawIndexedIndirect {
                    indirect_buffer,
                    indirect_offset,
                } => {
                    let pid = active_pipeline.ok_or_else(|| {
                        GpuError::validation(
                            "RenderPass draw_indexed_indirect called without an active pipeline",
                        )
                    })?;
                    let ib = index_buffer.ok_or_else(|| {
                        GpuError::validation(
                            "RenderPass draw_indexed_indirect called without an active index buffer",
                        )
                    })?;
                    let args = read_indirect_u32s(device, *indirect_buffer, *indirect_offset, 5)?;
                    Self::execute_draw_call(
                        device,
                        descriptor,
                        pid,
                        &bind_groups,
                        &vertex_buffers,
                        Some(ib),
                        viewport,
                        scissor,
                        blend_constant,
                        stencil_ref,
                        args[0],
                        args[1],
                        args[2],
                        args[3] as i32,
                        args[4],
                        stats,
                    )?;
                }
                RenderPassCommand::PushDebugGroup(_)
                | RenderPassCommand::PopDebugGroup
                | RenderPassCommand::InsertDebugMarker(_) => {}
            }
        }

        // 3. Perform attachment StoreOp::Discard (zero out discarded attachments deterministically).
        for att in descriptor.color_attachments.iter().flatten() {
            if att.store_op == StoreOp::Discard {
                let view = device
                    .texture_view(att.view)
                    .ok_or_else(|| GpuError::validation("Missing color attachment view"))?
                    .clone();
                let tex = device
                    .texture_mut(view.texture())
                    .ok_or_else(|| GpuError::validation("Missing color attachment texture"))?;
                let mip = view.base_mip_level();
                let layer = view.base_array_layer();
                for y in 0..target_height {
                    for x in 0..target_width {
                        tex.write_texel_rgba(mip, x, y, layer, [0.0, 0.0, 0.0, 0.0]);
                    }
                }
            }
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_draw_call(
        device: &mut GpuDevice,
        descriptor: &RenderPassDescriptor,
        pipeline_id: RenderPipelineId,
        bind_groups: &BTreeMap<u32, (BindGroupId, Vec<u32>)>,
        vertex_buffers: &BTreeMap<u32, (BufferId, u64, Option<u64>)>,
        index_buffer: Option<(BufferId, IndexFormat, u64, Option<u64>)>,
        viewport: Viewport,
        scissor: ScissorRect,
        blend_constant: Color,
        stencil_ref: u32,
        count: u32,
        instance_count: u32,
        first: u32,
        base_vertex: i32,
        first_instance: u32,
        stats: &mut ExecutionStats,
    ) -> Result<(), GpuError> {
        let pipeline = device
            .render_pipeline(pipeline_id)
            .ok_or_else(|| GpuError::validation(format!("Missing render pipeline {pipeline_id}")))?
            .clone();
        let pl = device
            .pipeline_layout(pipeline.layout())
            .ok_or_else(|| GpuError::validation("Missing pipeline layout"))?
            .clone();

        // Validate required bind groups match pipeline layout.
        for (slot, &expected_bgl_id) in pl.bind_group_layouts().iter().enumerate() {
            let slot_u32 = slot as u32;
            let (bg_id, _) = bind_groups.get(&slot_u32).ok_or_else(|| {
                GpuError::validation(format!(
                    "Draw call missing required bind group at slot {slot_u32}"
                ))
            })?;
            let bg = device
                .bind_group(*bg_id)
                .ok_or_else(|| GpuError::validation(format!("Missing bind group {bg_id}")))?;
            let actual_bgl = device
                .bind_group_layout(bg.layout())
                .ok_or_else(|| GpuError::internal("Missing bind group layout"))?;
            let expected_bgl = device
                .bind_group_layout(expected_bgl_id)
                .ok_or_else(|| GpuError::internal("Missing expected bind group layout"))?;
            if !actual_bgl.is_compatible_with(expected_bgl) {
                return Err(GpuError::validation(format!(
                    "BindGroup {bg_id} at slot {slot_u32} is not compatible with pipeline layout"
                )));
            }
        }

        // Validate color attachment format compatibility.
        if let Some(frag) = pipeline.fragment() {
            for (slot, maybe_target) in frag.targets.iter().enumerate() {
                let Some(target) = maybe_target else {
                    continue;
                };
                let Some(Some(att)) = descriptor.color_attachments.get(slot) else {
                    return Err(GpuError::validation(format!(
                        "Pipeline expects color attachment {slot}, but render pass has none"
                    )));
                };
                let view = device
                    .texture_view(att.view)
                    .ok_or_else(|| GpuError::validation("Missing color attachment view"))?;
                if view.format() != target.format {
                    return Err(GpuError::validation(format!(
                        "Color attachment {slot} format {:?} does not match pipeline target {:?}",
                        view.format(),
                        target.format
                    )));
                }
            }
        }

        // Validate depth attachment compatibility.
        if let Some(ds_state) = pipeline.depth_stencil() {
            let ds_att = descriptor.depth_stencil_attachment.as_ref().ok_or_else(|| {
                GpuError::validation(
                    "Pipeline requires depth-stencil attachment, but render pass has none",
                )
            })?;
            let view = device
                .texture_view(ds_att.view)
                .ok_or_else(|| GpuError::validation("Missing depth-stencil view"))?;
            if view.format() != ds_state.format {
                return Err(GpuError::validation(format!(
                    "Depth-stencil attachment format {:?} does not match pipeline {:?}",
                    view.format(),
                    ds_state.format
                )));
            }
        }

        // Validate all vertex buffer slots required by the pipeline are bound.
        for slot in 0..pipeline.vertex().buffers.len() {
            let slot_u32 = slot as u32;
            if !vertex_buffers.contains_key(&slot_u32) {
                return Err(GpuError::validation(format!(
                    "Draw call missing required vertex buffer at slot {slot_u32}"
                )));
            }
        }

        stats.draw_calls_executed += 1;
        if count == 0 || instance_count == 0 {
            return Ok(());
        }

        // Fetch software vertex & fragment kernels.
        let v_kernel = device
            .shader_module(pipeline.vertex().module)
            .and_then(|m| m.vertex_kernel(&pipeline.vertex().entry_point))
            .cloned()
            .unwrap_or(SoftwareVertexKernel::Passthrough);

        let f_kernel = pipeline
            .fragment()
            .and_then(|f| {
                device
                    .shader_module(f.module)
                    .and_then(|m| m.fragment_kernel(&f.entry_point))
            })
            .cloned()
            .unwrap_or(SoftwareFragmentKernel::InterpolatedColor);

        // Snapshot bound vertex buffers & index buffer for clean borrowing.
        let mut vb_slices: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
        for (&slot, &(bid, off, sz)) in vertex_buffers {
            let buf = device
                .buffer(bid)
                .ok_or_else(|| GpuError::validation(format!("Missing vertex buffer {bid}")))?;
            let start = off as usize;
            let end = sz.map_or(buf.raw_bytes().len(), |s| (off + s) as usize);
            vb_slices.insert(slot, buf.raw_bytes()[start..end].to_vec());
        }

        let indices: Option<Vec<u32>> = if let Some((ib_id, fmt, off, sz)) = index_buffer {
            let buf = device
                .buffer(ib_id)
                .ok_or_else(|| GpuError::validation(format!("Missing index buffer {ib_id}")))?;
            let start = off as usize;
            let end = sz.map_or(buf.raw_bytes().len(), |s| (off + s) as usize);
            let slice = &buf.raw_bytes()[start..end];
            let stride = fmt.byte_size() as usize;
            let mut list = Vec::with_capacity(count as usize);
            for i in 0..count {
                let idx_pos = ((first + i) as usize) * stride;
                if idx_pos + stride > slice.len() {
                    return Err(GpuError::validation(
                        "draw_indexed index range exceeds bound index buffer",
                    ));
                }
                let val = match fmt {
                    IndexFormat::Uint16 => {
                        u16::from_le_bytes([slice[idx_pos], slice[idx_pos + 1]]) as u32
                    }
                    IndexFormat::Uint32 => u32::from_le_bytes([
                        slice[idx_pos],
                        slice[idx_pos + 1],
                        slice[idx_pos + 2],
                        slice[idx_pos + 3],
                    ]),
                };
                list.push(val);
            }
            Some(list)
        } else {
            None
        };

        // Snapshot sampled texture + sampler if fragment kernel is SampleTexture.
        let sampled_tex_and_sampler: Option<(GpuTexture, GpuSampler)> =
            if let SoftwareFragmentKernel::SampleTexture {
                group,
                texture_binding,
                sampler_binding,
            } = &f_kernel
            {
                bind_groups.get(group).and_then(|(bg_id, _)| {
                    let bg = device.bind_group(*bg_id)?;
                    let tex_id = match bg.bindings().get(texture_binding)? {
                        ResolvedBinding::TextureView { texture, .. } => *texture,
                        _ => return None,
                    };
                    let samp_id = match bg.bindings().get(sampler_binding)? {
                        ResolvedBinding::Sampler { sampler } => *sampler,
                        _ => return None,
                    };
                    Some((device.texture(tex_id)?.clone(), device.sampler(samp_id)?.clone()))
                })
            } else {
                None
            };

        let eval_vertex = |v_idx: u32, inst_idx: u32| -> VertexOutput {
            let mut attrs = BTreeMap::new();
            for (slot, layout) in pipeline.vertex().buffers.iter().enumerate() {
                let Some(bytes) = vb_slices.get(&(slot as u32)) else {
                    continue;
                };
                let elem_index = match layout.step_mode {
                    VertexStepMode::Vertex => v_idx as u64,
                    VertexStepMode::Instance => inst_idx as u64,
                };
                let base = elem_index.saturating_mul(layout.array_stride);
                for attr in &layout.attributes {
                    let off = (base.saturating_add(attr.offset)) as usize;
                    let size = attr.format.byte_size() as usize;
                    if off + size <= bytes.len() {
                        attrs.insert(
                            attr.shader_location,
                            attr.format.decode_to_vec4(&bytes[off..off + size]),
                        );
                    }
                }
            }
            match &v_kernel {
                SoftwareVertexKernel::Passthrough => {
                    let pos = attrs.get(&0).copied().unwrap_or([0.0, 0.0, 0.0, 1.0]);
                    let color = attrs.get(&1).copied().unwrap_or([1.0, 1.0, 1.0, 1.0]);
                    let uv4 = attrs.get(&2).copied().unwrap_or([0.0, 0.0, 0.0, 0.0]);
                    VertexOutput {
                        position: pos,
                        color,
                        uv: [uv4[0], uv4[1]],
                    }
                }
                SoftwareVertexKernel::FullscreenTriangle => {
                    let (x, y, u, v) = match v_idx % 3 {
                        0 => (-1.0, -1.0, 0.0, 1.0),
                        1 => (3.0, -1.0, 2.0, 1.0),
                        _ => (-1.0, 3.0, 0.0, -1.0),
                    };
                    VertexOutput {
                        position: [x, y, 0.0, 1.0],
                        color: [1.0, 1.0, 1.0, 1.0],
                        uv: [u, v],
                    }
                }
                SoftwareVertexKernel::Custom(f) => f(v_idx, inst_idx, &attrs),
            }
        };

        let eval_fragment = |input: FragmentInput| -> Option<[f32; 4]> {
            match &f_kernel {
                SoftwareFragmentKernel::InterpolatedColor => Some(input.color),
                SoftwareFragmentKernel::SolidColor(c) => Some(*c),
                SoftwareFragmentKernel::SampleTexture { .. } => {
                    if let Some((tex, samp)) = &sampled_tex_and_sampler {
                        let s = samp.sample_2d(tex, input.uv[0], input.uv[1], 0, 0.0);
                        Some([
                            s[0] * input.color[0],
                            s[1] * input.color[1],
                            s[2] * input.color[2],
                            s[3] * input.color[3],
                        ])
                    } else {
                        Some(input.color)
                    }
                }
                SoftwareFragmentKernel::Custom(f) => f(input),
            }
        };

        // Resolve color target views and depth-stencil view for fast per-fragment writes.
        let mut color_targets: Vec<(TextureId, u32, u32, Option<BlendState>, ColorWrites)> =
            Vec::new();
        if let Some(frag) = pipeline.fragment() {
            for (slot, maybe_target) in frag.targets.iter().enumerate() {
                let Some(target) = maybe_target else { continue };
                if let Some(Some(att)) = descriptor.color_attachments.get(slot)
                    && let Some(view) = device.texture_view(att.view)
                {
                    color_targets.push((
                        view.texture(),
                        view.base_mip_level(),
                        view.base_array_layer(),
                        target.blend,
                        target.write_mask,
                    ));
                }
            }
        }

        let ds_target: Option<(TextureId, u32, u32, DepthStencilState, bool, bool)> =
            if let (Some(ds_state), Some(ds_att)) =
                (pipeline.depth_stencil(), &descriptor.depth_stencil_attachment)
            {
                device.texture_view(ds_att.view).map(|v| {
                    (
                        v.texture(),
                        v.base_mip_level(),
                        v.base_array_layer(),
                        ds_state,
                        ds_att.depth_read_only,
                        ds_att.stencil_read_only,
                    )
                })
            } else {
                None
            };

        let blend_const_f32 = blend_constant.to_f32_array();
        let restart_sentinel = index_buffer.map(|(_, f, _, _)| f.restart_index());

        for inst in 0..instance_count {
            let inst_id = first_instance.saturating_add(inst);
            let mut vertices: Vec<Option<VertexOutput>> = Vec::with_capacity(count as usize);
            for i in 0..count {
                if let Some(ref idx_list) = indices {
                    let raw_idx = idx_list[i as usize];
                    if pipeline.primitive().topology.is_strip()
                        && restart_sentinel == Some(raw_idx)
                    {
                        vertices.push(None);
                        continue;
                    }
                    let v_id = (raw_idx as i64 + base_vertex as i64).max(0) as u32;
                    vertices.push(Some(eval_vertex(v_id, inst_id)));
                } else {
                    vertices.push(Some(eval_vertex(first.saturating_add(i), inst_id)));
                }
            }

            let mut emit_fragment = |device: &mut GpuDevice,
                                     px: u32,
                                     py: u32,
                                     depth: f32,
                                     color: [f32; 4],
                                     uv: [f32; 2],
                                     front_facing: bool| {
                if !scissor.contains(px, py) {
                    return;
                }
                if !pipeline.primitive().unclipped_depth && !(0.0..=1.0).contains(&depth) {
                    return;
                }

                // Depth & stencil test.
                if let Some((ds_tex_id, ds_mip, ds_layer, ds_state, d_ro, s_ro)) = ds_target {
                    let Some(ds_tex) = device.texture_mut(ds_tex_id) else {
                        return;
                    };
                    let cur = ds_tex
                        .read_texel_rgba(ds_mip, px, py, ds_layer)
                        .unwrap_or([1.0, 0.0, 0.0, 1.0]);
                    let cur_depth = cur[0];
                    let cur_stencil = cur[1].clamp(0.0, 255.0) as u8;
                    let face = if front_facing {
                        ds_state.stencil_front
                    } else {
                        ds_state.stencil_back
                    };
                    let ref_u8 = (stencil_ref & 0xFF) as u8;
                    let rmask = (ds_state.stencil_read_mask & 0xFF) as u8;
                    let wmask = (ds_state.stencil_write_mask & 0xFF) as u8;
                    let stencil_pass = face.compare.evaluate_u32(
                        (ref_u8 & rmask) as u32,
                        (cur_stencil & rmask) as u32,
                    );
                    if !stencil_pass {
                        if ds_state.format.has_stencil() && !s_ro {
                            let new_s = face.fail_op.apply(cur_stencil, ref_u8);
                            let masked = (cur_stencil & !wmask) | (new_s & wmask);
                            ds_tex.write_texel_rgba(
                                ds_mip,
                                px,
                                py,
                                ds_layer,
                                [cur_depth, masked as f32, 0.0, 1.0],
                            );
                        }
                        return;
                    }
                    let depth_pass = if ds_state.format.has_depth() {
                        ds_state.depth_compare.evaluate_f32(depth, cur_depth)
                    } else {
                        true
                    };
                    if !depth_pass {
                        if ds_state.format.has_stencil() && !s_ro {
                            let new_s = face.depth_fail_op.apply(cur_stencil, ref_u8);
                            let masked = (cur_stencil & !wmask) | (new_s & wmask);
                            ds_tex.write_texel_rgba(
                                ds_mip,
                                px,
                                py,
                                ds_layer,
                                [cur_depth, masked as f32, 0.0, 1.0],
                            );
                        }
                        return;
                    }
                    let next_depth = if ds_state.format.has_depth()
                        && ds_state.depth_write_enabled
                        && !d_ro
                    {
                        depth
                    } else {
                        cur_depth
                    };
                    let next_stencil = if ds_state.format.has_stencil() && !s_ro {
                        let new_s = face.pass_op.apply(cur_stencil, ref_u8);
                        (cur_stencil & !wmask) | (new_s & wmask)
                    } else {
                        cur_stencil
                    };
                    ds_tex.write_texel_rgba(
                        ds_mip,
                        px,
                        py,
                        ds_layer,
                        [next_depth, next_stencil as f32, 0.0, 1.0],
                    );
                }

                let frag_input = FragmentInput {
                    frag_coord: [px as f32 + 0.5, py as f32 + 0.5, depth, 1.0],
                    color,
                    uv,
                    front_facing,
                };
                let Some(shaded) = eval_fragment(frag_input) else {
                    return;
                };
                stats.fragments_shaded += 1;

                for &(tex_id, mip, layer, blend, mask) in &color_targets {
                    let Some(tex) = device.texture_mut(tex_id) else {
                        continue;
                    };
                    let dst = tex
                        .read_texel_rgba(mip, px, py, layer)
                        .unwrap_or([0.0, 0.0, 0.0, 0.0]);
                    let blended = match blend {
                        Some(bs) => bs.blend_rgba(shaded, dst, blend_const_f32),
                        None => shaded,
                    };
                    let out = [
                        if mask.contains(ColorWrites::RED) {
                            blended[0]
                        } else {
                            dst[0]
                        },
                        if mask.contains(ColorWrites::GREEN) {
                            blended[1]
                        } else {
                            dst[1]
                        },
                        if mask.contains(ColorWrites::BLUE) {
                            blended[2]
                        } else {
                            dst[2]
                        },
                        if mask.contains(ColorWrites::ALPHA) {
                            blended[3]
                        } else {
                            dst[3]
                        },
                    ];
                    tex.write_texel_rgba(mip, px, py, layer, out);
                }
            };

            let to_screen = |v: VertexOutput| -> ([f32; 3], VertexOutput) {
                let inv_w = if v.position[3].abs() > 1e-8 {
                    1.0 / v.position[3]
                } else {
                    1.0
                };
                let ndc_x = v.position[0] * inv_w;
                let ndc_y = v.position[1] * inv_w;
                let ndc_z = v.position[2] * inv_w;
                let sx = viewport.x + (ndc_x * 0.5 + 0.5) * viewport.width;
                let sy = viewport.y + (0.5 - ndc_y * 0.5) * viewport.height;
                let sz = viewport.min_depth + ndc_z * (viewport.max_depth - viewport.min_depth);
                ([sx, sy, sz], v)
            };

            match pipeline.primitive().topology {
                PrimitiveTopology::PointList => {
                    for v in vertices.into_iter().flatten() {
                        let (s, vo) = to_screen(v);
                        if s[0] >= 0.0 && s[1] >= 0.0 {
                            emit_fragment(
                                device,
                                s[0].floor() as u32,
                                s[1].floor() as u32,
                                s[2],
                                vo.color,
                                vo.uv,
                                true,
                            );
                        }
                    }
                }
                PrimitiveTopology::LineList | PrimitiveTopology::LineStrip => {
                    let step = if pipeline.primitive().topology == PrimitiveTopology::LineList {
                        2
                    } else {
                        1
                    };
                    let mut i = 0;
                    while i + 1 < vertices.len() {
                        if let (Some(v0), Some(v1)) = (vertices[i], vertices[i + 1]) {
                            let (s0, vo0) = to_screen(v0);
                            let (s1, vo1) = to_screen(v1);
                            let steps = ((s1[0] - s0[0]).abs().max((s1[1] - s0[1]).abs()).ceil()
                                as u32)
                                .max(1);
                            for k in 0..=steps {
                                let t = k as f32 / steps as f32;
                                let x = s0[0] + (s1[0] - s0[0]) * t;
                                let y = s0[1] + (s1[1] - s0[1]) * t;
                                let z = s0[2] + (s1[2] - s0[2]) * t;
                                if x >= 0.0 && y >= 0.0 {
                                    let col = lerp_vec4(vo0.color, vo1.color, t);
                                    let uv = [
                                        vo0.uv[0] + (vo1.uv[0] - vo0.uv[0]) * t,
                                        vo0.uv[1] + (vo1.uv[1] - vo0.uv[1]) * t,
                                    ];
                                    emit_fragment(
                                        device,
                                        x.floor() as u32,
                                        y.floor() as u32,
                                        z,
                                        col,
                                        uv,
                                        true,
                                    );
                                }
                            }
                        }
                        i += step;
                    }
                }
                PrimitiveTopology::TriangleList | PrimitiveTopology::TriangleStrip => {
                    let mut tris: Vec<(VertexOutput, VertexOutput, VertexOutput)> = Vec::new();
                    if pipeline.primitive().topology == PrimitiveTopology::TriangleList {
                        for chunk in vertices.as_chunks::<3>().0 {
                            if let (Some(a), Some(b), Some(c)) = (chunk[0], chunk[1], chunk[2]) {
                                tris.push((a, b, c));
                            }
                        }
                    } else {
                        let mut flip = false;
                        for w in vertices.windows(3) {
                            if let (Some(a), Some(b), Some(c)) = (w[0], w[1], w[2]) {
                                if flip {
                                    tris.push((a, c, b));
                                } else {
                                    tris.push((a, b, c));
                                }
                                flip = !flip;
                            } else {
                                flip = false;
                            }
                        }
                    }

                    for (v0, v1, v2) in tris {
                        let (s0, vo0) = to_screen(v0);
                        let (s1, vo1) = to_screen(v1);
                        let (s2, vo2) = to_screen(v2);

                        // Signed area in screen coordinates (Y-down).
                        let area = edge_fn(s0[0], s0[1], s1[0], s1[1], s2[0], s2[1]);
                        if area.abs() < 1e-6 {
                            continue;
                        }
                        // In Y-down screen space with edge_fn = (px-ax)*(by-ay) - (py-ay)*(bx-ax),
                        // CCW winding in NDC (Y-up) yields positive signed area.
                        let is_ccw = area > 0.0;
                        let front_facing = match pipeline.primitive().front_face {
                            FrontFace::Ccw => is_ccw,
                            FrontFace::Cw => !is_ccw,
                        };
                        match pipeline.primitive().cull_mode {
                            CullMode::Front if front_facing => continue,
                            CullMode::Back if !front_facing => continue,
                            _ => {}
                        }

                        stats.triangles_rasterized += 1;

                        let min_x = s0[0]
                            .min(s1[0])
                            .min(s2[0])
                            .floor()
                            .max(scissor.x as f32) as u32;
                        let min_y = s0[1]
                            .min(s1[1])
                            .min(s2[1])
                            .floor()
                            .max(scissor.y as f32) as u32;
                        let max_x = (s0[0].max(s1[0]).max(s2[0]).ceil() as u32)
                            .min(scissor.x.saturating_add(scissor.width));
                        let max_y = (s0[1].max(s1[1]).max(s2[1]).ceil() as u32)
                            .min(scissor.y.saturating_add(scissor.height));

                        let inv_area = 1.0 / area;
                        for py in min_y..max_y {
                            for px in min_x..max_x {
                                let cx = px as f32 + 0.5;
                                let cy = py as f32 + 0.5;
                                let w0 = edge_fn(s1[0], s1[1], s2[0], s2[1], cx, cy) * inv_area;
                                let w1 = edge_fn(s2[0], s2[1], s0[0], s0[1], cx, cy) * inv_area;
                                let w2 = edge_fn(s0[0], s0[1], s1[0], s1[1], cx, cy) * inv_area;
                                if w0 >= -1e-5 && w1 >= -1e-5 && w2 >= -1e-5 {
                                    let depth = w0 * s0[2] + w1 * s1[2] + w2 * s2[2];
                                    let col = [
                                        w0 * vo0.color[0] + w1 * vo1.color[0] + w2 * vo2.color[0],
                                        w0 * vo0.color[1] + w1 * vo1.color[1] + w2 * vo2.color[1],
                                        w0 * vo0.color[2] + w1 * vo1.color[2] + w2 * vo2.color[2],
                                        w0 * vo0.color[3] + w1 * vo1.color[3] + w2 * vo2.color[3],
                                    ];
                                    let uv = [
                                        w0 * vo0.uv[0] + w1 * vo1.uv[0] + w2 * vo2.uv[0],
                                        w0 * vo0.uv[1] + w1 * vo1.uv[1] + w2 * vo2.uv[1],
                                    ];
                                    emit_fragment(device, px, py, depth, col, uv, front_facing);
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn execute_compute_pass(
        device: &mut GpuDevice,
        commands: &[ComputePassCommand],
        stats: &mut ExecutionStats,
    ) -> Result<(), GpuError> {
        stats.compute_passes_executed += 1;
        let mut active_pipeline: Option<ComputePipelineId> = None;
        let mut bind_groups: BTreeMap<u32, (BindGroupId, Vec<u32>)> = BTreeMap::new();

        for cmd in commands {
            match cmd {
                ComputePassCommand::SetPipeline(pid) => {
                    active_pipeline = Some(*pid);
                }
                ComputePassCommand::SetBindGroup {
                    index,
                    bind_group,
                    dynamic_offsets,
                } => {
                    bind_groups.insert(*index, (*bind_group, dynamic_offsets.clone()));
                }
                ComputePassCommand::DispatchWorkgroups { x, y, z } => {
                    let pid = active_pipeline.ok_or_else(|| {
                        GpuError::validation(
                            "ComputePass dispatch_workgroups called without an active pipeline",
                        )
                    })?;
                    Self::execute_compute_dispatch(device, pid, &bind_groups, [*x, *y, *z], stats)?;
                }
                ComputePassCommand::DispatchWorkgroupsIndirect {
                    indirect_buffer,
                    indirect_offset,
                } => {
                    let pid = active_pipeline.ok_or_else(|| {
                        GpuError::validation(
                            "ComputePass dispatch_workgroups_indirect called without an active pipeline",
                        )
                    })?;
                    let dims = read_indirect_u32s(device, *indirect_buffer, *indirect_offset, 3)?;
                    let max_wg = device.limits().max_compute_workgroups_per_dimension;
                    if dims[0] > max_wg || dims[1] > max_wg || dims[2] > max_wg {
                        return Err(GpuError::validation(format!(
                            "Indirect dispatch workgroups ({}, {}, {}) exceeds max_compute_workgroups_per_dimension ({max_wg})",
                            dims[0], dims[1], dims[2]
                        )));
                    }
                    Self::execute_compute_dispatch(
                        device,
                        pid,
                        &bind_groups,
                        [dims[0], dims[1], dims[2]],
                        stats,
                    )?;
                }
                ComputePassCommand::PushDebugGroup(_)
                | ComputePassCommand::PopDebugGroup
                | ComputePassCommand::InsertDebugMarker(_) => {}
            }
        }
        Ok(())
    }

    fn execute_compute_dispatch(
        device: &mut GpuDevice,
        pipeline_id: ComputePipelineId,
        bind_groups: &BTreeMap<u32, (BindGroupId, Vec<u32>)>,
        num_workgroups: [u32; 3],
        stats: &mut ExecutionStats,
    ) -> Result<(), GpuError> {
        let pipeline = device
            .compute_pipeline(pipeline_id)
            .ok_or_else(|| GpuError::validation(format!("Missing compute pipeline {pipeline_id}")))?
            .clone();
        let pl = device
            .pipeline_layout(pipeline.layout())
            .ok_or_else(|| GpuError::validation("Missing pipeline layout"))?
            .clone();

        for (slot, &expected_bgl_id) in pl.bind_group_layouts().iter().enumerate() {
            let slot_u32 = slot as u32;
            let (bg_id, _) = bind_groups.get(&slot_u32).ok_or_else(|| {
                GpuError::validation(format!(
                    "Compute dispatch missing required bind group at slot {slot_u32}"
                ))
            })?;
            let bg = device
                .bind_group(*bg_id)
                .ok_or_else(|| GpuError::validation(format!("Missing bind group {bg_id}")))?;
            let actual_bgl = device
                .bind_group_layout(bg.layout())
                .ok_or_else(|| GpuError::internal("Missing bind group layout"))?;
            let expected_bgl = device
                .bind_group_layout(expected_bgl_id)
                .ok_or_else(|| GpuError::internal("Missing expected bind group layout"))?;
            if !actual_bgl.is_compatible_with(expected_bgl) {
                return Err(GpuError::validation(format!(
                    "BindGroup {bg_id} at slot {slot_u32} incompatible with compute pipeline layout"
                )));
            }
        }

        if num_workgroups[0] == 0 || num_workgroups[1] == 0 || num_workgroups[2] == 0 {
            return Ok(());
        }

        let kernel = device
            .shader_module(pipeline.compute().module)
            .and_then(|m| m.compute_kernel(&pipeline.compute().entry_point))
            .cloned();

        // Snapshot bound buffers into working copies keyed by (group, binding).
        struct BoundBufCopy {
            buffer_id: BufferId,
            offset: usize,
            writable: bool,
            bytes: Vec<u8>,
        }
        let mut working: BTreeMap<(u32, u32), BoundBufCopy> = BTreeMap::new();
        for (&group_idx, (bg_id, dyn_offsets)) in bind_groups {
            let Some(bg) = device.bind_group(*bg_id) else {
                continue;
            };
            let mut dyn_cursor = 0usize;
            for (&binding_idx, resolved) in bg.bindings() {
                if let ResolvedBinding::Buffer {
                    buffer,
                    offset,
                    size,
                    ty,
                    has_dynamic_offset,
                } = *resolved
                {
                    let dyn_off = if has_dynamic_offset {
                        let d = dyn_offsets.get(dyn_cursor).copied().unwrap_or(0) as u64;
                        dyn_cursor += 1;
                        d
                    } else {
                        0
                    };
                    let eff_off = (offset + dyn_off) as usize;
                    let eff_len = size as usize;
                    let Some(buf) = device.buffer(buffer) else {
                        continue;
                    };
                    let writable = matches!(ty, BufferBindingType::Storage { read_only: false });
                    working.insert(
                        (group_idx, binding_idx),
                        BoundBufCopy {
                            buffer_id: buffer,
                            offset: eff_off,
                            writable,
                            bytes: buf.raw_bytes()[eff_off..eff_off + eff_len].to_vec(),
                        },
                    );
                }
            }
        }

        let wg_size = pipeline.workgroup_size();
        let total_wg = (num_workgroups[0] as u64)
            .saturating_mul(num_workgroups[1] as u64)
            .saturating_mul(num_workgroups[2] as u64);
        let per_wg = (wg_size[0] as u64)
            .saturating_mul(wg_size[1] as u64)
            .saturating_mul(wg_size[2] as u64);
        stats.workgroups_dispatched = stats.workgroups_dispatched.saturating_add(total_wg);
        stats.compute_invocations_executed = stats
            .compute_invocations_executed
            .saturating_add(total_wg.saturating_mul(per_wg));

        if let Some(kernel) = kernel {
            let view_map: BTreeMap<(u32, u32), (&mut [u8], bool)> = working
                .iter_mut()
                .map(|(&k, v)| (k, (v.bytes.as_mut_slice(), v.writable)))
                .collect();
            let mut bindings_view = ComputeBindingsView { buffers: view_map };

            for wz in 0..num_workgroups[2] {
                for wy in 0..num_workgroups[1] {
                    for wx in 0..num_workgroups[0] {
                        for lz in 0..wg_size[2] {
                            for ly in 0..wg_size[1] {
                                for lx in 0..wg_size[0] {
                                    let inv = ComputeInvocationId {
                                        workgroup_id: [wx, wy, wz],
                                        local_invocation_id: [lx, ly, lz],
                                        global_invocation_id: [
                                            wx * wg_size[0] + lx,
                                            wy * wg_size[1] + ly,
                                            wz * wg_size[2] + lz,
                                        ],
                                        local_invocation_index: lx
                                            + ly * wg_size[0]
                                            + lz * wg_size[0] * wg_size[1],
                                        num_workgroups,
                                        workgroup_size: wg_size,
                                    };
                                    match &kernel {
                                        SoftwareComputeKernel::FillLinearU32 {
                                            group,
                                            binding,
                                            scale,
                                            bias,
                                        } => {
                                            let idx = inv.global_invocation_id[0] as usize;
                                            let val = inv.global_invocation_id[0]
                                                .wrapping_mul(*scale)
                                                .wrapping_add(*bias);
                                            bindings_view.write_u32(*group, *binding, idx, val);
                                        }
                                        SoftwareComputeKernel::ScaleAddF32 {
                                            src_group,
                                            src_binding,
                                            dst_group,
                                            dst_binding,
                                            scale,
                                            bias,
                                        } => {
                                            let idx = inv.global_invocation_id[0] as usize;
                                            if let Some(x) =
                                                bindings_view.read_f32(*src_group, *src_binding, idx)
                                            {
                                                bindings_view.write_f32(
                                                    *dst_group,
                                                    *dst_binding,
                                                    idx,
                                                    x * *scale + *bias,
                                                );
                                            }
                                        }
                                        SoftwareComputeKernel::Custom(f) => {
                                            f(inv, &mut bindings_view);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            drop(bindings_view);
        }

        // Write back modified storage buffers into the device.
        for copy in working.into_values() {
            if copy.writable
                && let Some(buf) = device.buffer_mut(copy.buffer_id)
            {
                let end = copy.offset + copy.bytes.len();
                buf.raw_bytes_mut()[copy.offset..end].copy_from_slice(&copy.bytes);
            }
        }

        Ok(())
    }
}

// ============================================================================
// Internal Geometry & Texel Copy Helpers
// ============================================================================

#[inline]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

#[inline]
fn lerp_vec4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

fn read_indirect_u32s(
    device: &GpuDevice,
    buffer: BufferId,
    offset: u64,
    count: usize,
) -> Result<Vec<u32>, GpuError> {
    let buf = device
        .buffer(buffer)
        .ok_or_else(|| GpuError::validation(format!("Missing indirect buffer {buffer}")))?;
    let start = offset as usize;
    let bytes = buf.raw_bytes();
    if start + count * 4 > bytes.len() {
        return Err(GpuError::validation("Indirect buffer read out of bounds"));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = start + i * 4;
        out.push(u32::from_le_bytes([
            bytes[o],
            bytes[o + 1],
            bytes[o + 2],
            bytes[o + 3],
        ]));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn copy_linear_bytes_into_texture(
    src: &[u8],
    src_offset: usize,
    bytes_per_row: usize,
    rows_per_image: usize,
    bpb: usize,
    tex: &mut GpuTexture,
    mip_level: u32,
    origin: Origin3d,
    copy_size: Extent3d,
) -> u64 {
    let (bw, bh) = tex.format().block_dimensions();
    let mip_ext = MipLevelCalculator::mip_extent(tex.dimension(), tex.size(), mip_level);
    let dst_row_blocks = (mip_ext.width.div_ceil(bw)) as usize;
    let dst_rows = (mip_ext.height.div_ceil(bh)) as usize;
    let copy_row_bytes = ((copy_size.width / bw) as usize) * bpb;
    let copy_rows = (copy_size.height / bh) as usize;
    let Some(dst_mip) = tex.mip_bytes_mut(mip_level) else {
        return 0;
    };

    let mut copied = 0u64;
    for z in 0..copy_size.depth_or_array_layers as usize {
        for row in 0..copy_rows {
            let s_idx = src_offset + (z * rows_per_image + row) * bytes_per_row;
            let dy = (origin.y / bh) as usize + row;
            let dx = (origin.x / bw) as usize;
            let dz = origin.z as usize + z;
            let d_idx = ((dz * dst_rows + dy) * dst_row_blocks + dx) * bpb;
            dst_mip[d_idx..d_idx + copy_row_bytes]
                .copy_from_slice(&src[s_idx..s_idx + copy_row_bytes]);
            copied += copy_row_bytes as u64;
        }
    }
    copied
}

#[allow(clippy::too_many_arguments)]
fn copy_texture_into_linear_bytes(
    src_mip: &[u8],
    format: TextureFormat,
    dimension: TextureDimension,
    texture_size: Extent3d,
    mip_level: u32,
    origin: Origin3d,
    copy_size: Extent3d,
    dst: &mut [u8],
    dst_offset: usize,
    bytes_per_row: usize,
    rows_per_image: usize,
    bpb: usize,
) -> u64 {
    let (bw, bh) = format.block_dimensions();
    let mip_ext = MipLevelCalculator::mip_extent(dimension, texture_size, mip_level);
    let src_row_blocks = (mip_ext.width.div_ceil(bw)) as usize;
    let src_rows = (mip_ext.height.div_ceil(bh)) as usize;
    let copy_row_bytes = ((copy_size.width / bw) as usize) * bpb;
    let copy_rows = (copy_size.height / bh) as usize;

    let mut copied = 0u64;
    for z in 0..copy_size.depth_or_array_layers as usize {
        for row in 0..copy_rows {
            let sy = (origin.y / bh) as usize + row;
            let sx = (origin.x / bw) as usize;
            let sz = origin.z as usize + z;
            let s_idx = ((sz * src_rows + sy) * src_row_blocks + sx) * bpb;
            let d_idx = dst_offset + (z * rows_per_image + row) * bytes_per_row;
            dst[d_idx..d_idx + copy_row_bytes]
                .copy_from_slice(&src_mip[s_idx..s_idx + copy_row_bytes]);
            copied += copy_row_bytes as u64;
        }
    }
    copied
}
