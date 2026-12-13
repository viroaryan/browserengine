//! Vulkan GPU Separable Gaussian Backdrop-Blur Pipeline Compiler & Descriptor Planner.
//!
//! Compiles genuine GLSL 4.50 vertex and fragment shaders directly into Vulkan SPIR-V 1.0
//! bytecode via `nirvana_shader::compile` (no external glslang/shaderc dependency), generates
//! hardware-bilinear-folded Gaussian tap kernels, and plans multi-pass downscale + ping-pong
//! horizontal/vertical blur + frosted-glass composite dispatches with ROI UV clamping and
//! std430/push-constant layouts.
#![forbid(unsafe_code)]

use nirvana_shader::{CompileError, Stage};
use std::fmt;

/// Official Khronos SPIR-V magic number (`0x07230203`).
pub const SPIRV_MAGIC: u32 = 0x0723_0203;

/// Maximum hardware-bilinear-folded taps per side (supports sigma up to ~32 at current mip).
pub const MAX_HALF_TAPS: usize = 32;

/// Vulkan descriptor type identifiers matching `VkDescriptorType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescriptorKind {
    CombinedImageSampler = 1,
    StorageBuffer = 7,
}

/// Shader stage bitflags matching `VkShaderStageFlagBits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderStageMask(pub u32);

impl ShaderStageMask {
    pub const VERTEX: Self = Self(0x0000_0001);
    pub const FRAGMENT: Self = Self(0x0000_0010);
    pub const VERTEX_AND_FRAGMENT: Self = Self(0x0000_0011);
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. Genuine GLSL 4.50 Shaders (Compiled by `nirvana_shader::compile`)
// ─────────────────────────────────────────────────────────────────────────────

/// Fullscreen / ROI quad vertex shader driven by `gl_VertexIndex` (4-vertex triangle strip).
pub const BACKDROP_BLUR_VERT_GLSL: &str = r#"#version 450
layout(push_constant) uniform BlurVertPC {
    vec4 dst_ndc_rect;
    vec4 uv_rect;
} pc;

layout(location = 0) out vec2 v_uv;

void main() {
    int i = gl_VertexIndex;
    vec2 corner = vec2(float(i & 1), float((i >> 1) & 1));
    vec2 ndc = mix(pc.dst_ndc_rect.xy, pc.dst_ndc_rect.zw, corner);
    gl_Position = vec4(ndc, 0.0, 1.0);
    v_uv = mix(pc.uv_rect.xy, pc.uv_rect.zw, corner);
}
"#;

/// 2x2 bilinear box downscale fragment shader with ROI UV clamping (prevents bleed outside ROI).
pub const BACKDROP_DOWNSCALE_FRAG_GLSL: &str = r#"#version 450
layout(location = 0) in vec2 v_uv;
layout(set = 0, binding = 0) uniform sampler2D u_src;

layout(push_constant) uniform DownscalePC {
    vec4 uv_clamp;
    vec2 texel_size;
    float pad0;
    float pad1;
} pc;

layout(location = 0) out vec4 o_color;

vec2 clamp_roi(vec2 uv) {
    return clamp(uv, pc.uv_clamp.xy, pc.uv_clamp.zw);
}

void main() {
    vec2 d = pc.texel_size * 0.5;
    vec4 c0 = texture(u_src, clamp_roi(v_uv + vec2(-d.x, -d.y)));
    vec4 c1 = texture(u_src, clamp_roi(v_uv + vec2( d.x, -d.y)));
    vec4 c2 = texture(u_src, clamp_roi(v_uv + vec2(-d.x,  d.y)));
    vec4 c3 = texture(u_src, clamp_roi(v_uv + vec2( d.x,  d.y)));
    o_color = (c0 + c1 + c2 + c3) * 0.25;
}
"#;

/// Separable 1D Gaussian blur fragment shader reading hardware-bilinear-folded `(offset, weight)`
/// pairs from a `std430` storage buffer, with symmetric positive/negative taps and ROI UV clamping.
pub const BACKDROP_BLUR_FRAG_GLSL: &str = r#"#version 450
layout(location = 0) in vec2 v_uv;
layout(set = 0, binding = 0) uniform sampler2D u_src;
layout(std430, set = 0, binding = 1) readonly buffer KernelBuf {
    vec4 taps[];
} kernel;

layout(push_constant) uniform BlurPC {
    vec4 uv_clamp;
    vec2 step_uv;
    uint tap_count;
    float pad0;
} pc;

layout(location = 0) out vec4 o_color;

vec2 clamp_roi(vec2 uv) {
    return clamp(uv, pc.uv_clamp.xy, pc.uv_clamp.zw);
}

void main() {
    vec4 t0 = kernel.taps[0u];
    vec4 acc = texture(u_src, clamp_roi(v_uv)) * t0.y;
    for (uint i = 1u; i < pc.tap_count; ++i) {
        vec4 tap = kernel.taps[i];
        vec2 delta = pc.step_uv * tap.x;
        vec4 pos_c = texture(u_src, clamp_roi(v_uv + delta));
        vec4 neg_c = texture(u_src, clamp_roi(v_uv - delta));
        acc += (pos_c + neg_c) * tap.y;
    }
    o_color = acc;
}
"#;

/// Frosted-glass composite fragment shader: samples the final blurred backdrop, applies
/// saturation/brightness and frosted tint, and clips cleanly to a rounded-rectangle SDF.
pub const BACKDROP_COMPOSITE_FRAG_GLSL: &str = r#"#version 450
layout(location = 0) in vec2 v_uv;
layout(set = 0, binding = 0) uniform sampler2D u_blurred;

layout(push_constant) uniform CompositePC {
    vec4 rect_px;
    vec4 tint_rgba;
    vec4 uv_clamp;
    float corner_radius;
    float saturation;
    float brightness;
    float pad0;
} pc;

layout(location = 0) out vec4 o_color;

float rounded_rect_sdf(vec2 p, vec4 r, float rad) {
    vec2 center = (r.xy + r.zw) * 0.5;
    vec2 half_ext = (r.zw - r.xy) * 0.5;
    float rr = min(rad, min(half_ext.x, half_ext.y));
    vec2 q = abs(p - center) - (half_ext - vec2(rr, rr));
    return length(max(q, vec2(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - rr;
}

void main() {
    vec2 uv = clamp(v_uv, pc.uv_clamp.xy, pc.uv_clamp.zw);
    vec4 bg = texture(u_blurred, uv);
    float lum = bg.r * 0.2126 + bg.g * 0.7152 + bg.b * 0.0722;
    vec3 sat_rgb = mix(vec3(lum, lum, lum), bg.rgb, pc.saturation) * pc.brightness;
    vec3 tinted = mix(sat_rgb, pc.tint_rgba.rgb, pc.tint_rgba.a);
    float d = rounded_rect_sdf(gl_FragCoord.xy, pc.rect_px, pc.corner_radius);
    float cov = clamp(0.5 - d, 0.0, 1.0);
    o_color = vec4(tinted * cov, cov);
}
"#;

// ─────────────────────────────────────────────────────────────────────────────
// 2. SPIR-V Compilation & Header Validation
// ─────────────────────────────────────────────────────────────────────────────

/// Errors produced during backdrop-blur shader compilation or plan validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackdropBlurError {
    ShaderCompile {
        shader_name: &'static str,
        error: CompileError,
    },
    InvalidSpirvHeader(&'static str),
    InvalidViewport,
}

impl fmt::Display for BackdropBlurError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShaderCompile { shader_name, error } => {
                write!(f, "failed to compile {shader_name}: {error}")
            }
            Self::InvalidSpirvHeader(msg) => write!(f, "invalid SPIR-V header: {msg}"),
            Self::InvalidViewport => write!(f, "viewport width and height must be non-zero"),
        }
    }
}

impl std::error::Error for BackdropBlurError {}

/// Decoded 5-word SPIR-V 1.0 binary header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpirvHeader {
    pub magic: u32,
    pub version_major: u8,
    pub version_minor: u8,
    pub generator: u32,
    pub id_bound: u32,
    pub schema: u32,
}

/// Validates and parses the 5-word SPIR-V header from a compiled word stream.
pub fn parse_spirv_header(words: &[u32]) -> Result<SpirvHeader, BackdropBlurError> {
    if words.len() < 5 {
        return Err(BackdropBlurError::InvalidSpirvHeader(
            "SPIR-V module shorter than 5 words",
        ));
    }
    if words[0] != SPIRV_MAGIC {
        return Err(BackdropBlurError::InvalidSpirvHeader(
            "SPIR-V magic word mismatch (expected 0x07230203)",
        ));
    }
    let version = words[1];
    let version_major = ((version >> 16) & 0xFF) as u8;
    let version_minor = ((version >> 8) & 0xFF) as u8;
    if version_major < 1 {
        return Err(BackdropBlurError::InvalidSpirvHeader(
            "SPIR-V major version must be >= 1",
        ));
    }
    if words[3] == 0 {
        return Err(BackdropBlurError::InvalidSpirvHeader(
            "SPIR-V id_bound must be > 0",
        ));
    }
    Ok(SpirvHeader {
        magic: words[0],
        version_major,
        version_minor,
        generator: words[2],
        id_bound: words[3],
        schema: words[4],
    })
}

/// A compiled Vulkan SPIR-V shader module ready for `vkCreateShaderModule`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledShader {
    pub name: &'static str,
    pub stage: Stage,
    pub words: Vec<u32>,
    pub header: SpirvHeader,
}

impl CompiledShader {
    /// Returns the SPIR-V bytecode length in bytes (`words.len() * 4`).
    #[inline]
    pub fn byte_len(&self) -> usize {
        self.words.len() * 4
    }

    /// Serializes the SPIR-V words to little-endian bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        nirvana_shader::to_bytes(&self.words)
    }
}

/// Complete set of compiled SPIR-V shaders for the Vulkan backdrop-blur pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledBackdropShaders {
    pub vert: CompiledShader,
    pub downscale_frag: CompiledShader,
    pub blur_frag: CompiledShader,
    pub composite_frag: CompiledShader,
}

fn compile_checked(
    name: &'static str,
    source: &str,
    stage: Stage,
) -> Result<CompiledShader, BackdropBlurError> {
    let words = nirvana_shader::compile(source, stage).map_err(|error| {
        BackdropBlurError::ShaderCompile {
            shader_name: name,
            error,
        }
    })?;
    let header = parse_spirv_header(&words)?;
    Ok(CompiledShader {
        name,
        stage,
        words,
        header,
    })
}

/// Compiles all four GLSL 4.50 backdrop-blur shaders into validated Vulkan SPIR-V 1.0 bytecode.
pub fn compile_backdrop_blur_shaders() -> Result<CompiledBackdropShaders, BackdropBlurError> {
    Ok(CompiledBackdropShaders {
        vert: compile_checked("backdrop_blur.vert", BACKDROP_BLUR_VERT_GLSL, Stage::Vertex)?,
        downscale_frag: compile_checked(
            "backdrop_downscale.frag",
            BACKDROP_DOWNSCALE_FRAG_GLSL,
            Stage::Fragment,
        )?,
        blur_frag: compile_checked(
            "backdrop_blur.frag",
            BACKDROP_BLUR_FRAG_GLSL,
            Stage::Fragment,
        )?,
        composite_frag: compile_checked(
            "backdrop_composite.frag",
            BACKDROP_COMPOSITE_FRAG_GLSL,
            Stage::Fragment,
        )?,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. Hardware-Bilinear-Folded Gaussian Kernel Generator
// ─────────────────────────────────────────────────────────────────────────────

/// A single symmetric Gaussian tap (offset in texels, normalized weight).
/// Index 0 is always the center tap (`offset = 0.0`); indices `1..` are sampled at `+offset` and `-offset`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GaussianTap {
    pub offset: f32,
    pub weight: f32,
}

/// Separable 1D Gaussian kernel optimized for GPU `VK_FILTER_LINEAR` bilinear tap folding.
#[derive(Debug, Clone, PartialEq)]
pub struct GaussianKernel {
    pub sigma: f32,
    pub discrete_radius: u32,
    /// Center tap (`taps[0]`) followed by paired positive/negative taps (`taps[1..]`).
    pub taps: Vec<GaussianTap>,
}

impl GaussianKernel {
    /// Generates a normalized, hardware-bilinear-folded Gaussian kernel for `sigma`.
    ///
    /// Adjacent discrete tap pairs `(i, w_i)` and `(i+1, w_{i+1})` are folded into a single
    /// linear-filtered sample at `offset = (i * w_i + (i+1) * w_{i+1}) / (w_i + w_{i+1})`
    /// with combined weight `w_i + w_{i+1}`, cutting GPU texture fetches nearly in half!
    pub fn from_sigma(sigma: f32) -> Self {
        if !sigma.is_finite() || sigma <= 0.15 {
            return Self {
                sigma: sigma.max(0.0),
                discrete_radius: 0,
                taps: vec![GaussianTap {
                    offset: 0.0,
                    weight: 1.0,
                }],
            };
        }

        let max_discrete = (MAX_HALF_TAPS * 2 - 1) as u32;
        let radius = (sigma * 3.0).ceil().clamp(1.0, max_discrete as f32) as u32;
        let inv_2s2 = 1.0 / (2.0 * sigma * sigma);

        // Compute normalized discrete half-kernel w[0..=radius]
        let mut discrete = Vec::with_capacity((radius + 1) as usize);
        let mut total = 0.0f32;
        for i in 0..=radius {
            let w = (-((i * i) as f32) * inv_2s2).exp();
            discrete.push(w);
            total += if i == 0 { w } else { 2.0 * w };
        }
        let inv_total = 1.0 / total;
        for w in &mut discrete {
            *w *= inv_total;
        }

        // Fold pairs (1,2), (3,4), ... into bilinear taps
        let mut taps = Vec::with_capacity((radius as usize).div_ceil(2) + 1);
        taps.push(GaussianTap {
            offset: 0.0,
            weight: discrete[0],
        });

        let mut i = 1usize;
        while i <= radius as usize {
            if i + 1 <= radius as usize {
                let w1 = discrete[i];
                let w2 = discrete[i + 1];
                let w_sum = w1 + w2;
                let off = if w_sum > 1e-9 {
                    (i as f32 * w1 + (i + 1) as f32 * w2) / w_sum
                } else {
                    i as f32
                };
                taps.push(GaussianTap {
                    offset: off,
                    weight: w_sum,
                });
                i += 2;
            } else {
                taps.push(GaussianTap {
                    offset: i as f32,
                    weight: discrete[i],
                });
                i += 1;
            }
        }

        Self {
            sigma,
            discrete_radius: radius,
            taps,
        }
    }

    /// Returns the total integrated weight (`taps[0].weight + 2 * sum(taps[1..].weight)`),
    /// which is always `1.0` within floating-point precision.
    pub fn total_weight(&self) -> f32 {
        if self.taps.is_empty() {
            return 0.0;
        }
        let side: f32 = self.taps[1..].iter().map(|t| t.weight).sum();
        self.taps[0].weight + 2.0 * side
    }

    /// Serializes the kernel taps into `std430` `vec4 taps[]` bytes for the GPU storage buffer.
    pub fn to_std430_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.taps.len() * 16);
        for t in &self.taps {
            out.extend_from_slice(&t.offset.to_ne_bytes());
            out.extend_from_slice(&t.weight.to_ne_bytes());
            out.extend_from_slice(&0.0f32.to_ne_bytes());
            out.extend_from_slice(&0.0f32.to_ne_bytes());
        }
        out
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. Region-of-Interest, Push Constants & Multi-Pass Dispatch Planner
// ─────────────────────────────────────────────────────────────────────────────

/// Pixel-aligned Region of Interest (ROI) in framebuffer coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionOfInterest {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl RegionOfInterest {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Expands this ROI by `margin` pixels on all four sides and clamps to `(vp_w, vp_h)`.
    pub fn expand_and_clamp(self, margin: u32, vp_w: u32, vp_h: u32) -> Self {
        let x0 = self.x.saturating_sub(margin).min(vp_w);
        let y0 = self.y.saturating_sub(margin).min(vp_h);
        let x1 = self.x.saturating_add(self.width).saturating_add(margin).min(vp_w);
        let y1 = self.y.saturating_add(self.height).saturating_add(margin).min(vp_h);
        Self {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0),
            height: y1.saturating_sub(y0),
        }
    }

    /// Computes normalized `[u_min, v_min, u_max, v_max]` UV clamp bounds inset by 0.5 texel
    /// so bilinear filtering never samples pixels outside the ROI.
    pub fn uv_clamp(self, tex_w: u32, tex_h: u32) -> [f32; 4] {
        let iw = 1.0 / tex_w.max(1) as f32;
        let ih = 1.0 / tex_h.max(1) as f32;
        let u0 = (self.x as f32 + 0.5) * iw;
        let v0 = (self.y as f32 + 0.5) * ih;
        let u1 = ((self.x + self.width) as f32 - 0.5).max(self.x as f32 + 0.5) * iw;
        let v1 = ((self.y + self.height) as f32 - 0.5).max(self.y as f32 + 0.5) * ih;
        [u0.clamp(0.0, 1.0), v0.clamp(0.0, 1.0), u1.clamp(0.0, 1.0), v1.clamp(0.0, 1.0)]
    }

    /// Computes Vulkan NDC `[x0, y0, x1, y1]` in `[-1, 1]` for rendering into `(vp_w, vp_h)`.
    pub fn ndc_rect(self, vp_w: u32, vp_h: u32) -> [f32; 4] {
        let iw = 2.0 / vp_w.max(1) as f32;
        let ih = 2.0 / vp_h.max(1) as f32;
        [
            self.x as f32 * iw - 1.0,
            self.y as f32 * ih - 1.0,
            (self.x + self.width) as f32 * iw - 1.0,
            (self.y + self.height) as f32 * ih - 1.0,
        ]
    }
}

/// Push-constant payload for `BACKDROP_BLUR_FRAG_GLSL` (32 bytes, std430-aligned).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlurPushConstants {
    pub uv_clamp: [f32; 4],
    pub step_uv: [f32; 2],
    pub tap_count: u32,
    pub pad0: f32,
}

impl BlurPushConstants {
    pub const BYTE_SIZE: usize = 32;

    pub fn to_bytes(&self) -> [u8; Self::BYTE_SIZE] {
        let mut b = [0u8; Self::BYTE_SIZE];
        for (i, v) in self.uv_clamp.iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&v.to_ne_bytes());
        }
        b[16..20].copy_from_slice(&self.step_uv[0].to_ne_bytes());
        b[20..24].copy_from_slice(&self.step_uv[1].to_ne_bytes());
        b[24..28].copy_from_slice(&self.tap_count.to_ne_bytes());
        b[28..32].copy_from_slice(&self.pad0.to_ne_bytes());
        b
    }
}

/// Push-constant payload for `BACKDROP_DOWNSCALE_FRAG_GLSL` (32 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DownscalePushConstants {
    pub uv_clamp: [f32; 4],
    pub texel_size: [f32; 2],
    pub pad0: f32,
    pub pad1: f32,
}

impl DownscalePushConstants {
    pub const BYTE_SIZE: usize = 32;

    pub fn to_bytes(&self) -> [u8; Self::BYTE_SIZE] {
        let mut b = [0u8; Self::BYTE_SIZE];
        for (i, v) in self.uv_clamp.iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&v.to_ne_bytes());
        }
        b[16..20].copy_from_slice(&self.texel_size[0].to_ne_bytes());
        b[20..24].copy_from_slice(&self.texel_size[1].to_ne_bytes());
        b[24..28].copy_from_slice(&self.pad0.to_ne_bytes());
        b[28..32].copy_from_slice(&self.pad1.to_ne_bytes());
        b
    }
}

/// Push-constant payload for `BACKDROP_COMPOSITE_FRAG_GLSL` (64 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompositePushConstants {
    pub rect_px: [f32; 4],
    pub tint_rgba: [f32; 4],
    pub uv_clamp: [f32; 4],
    pub corner_radius: f32,
    pub saturation: f32,
    pub brightness: f32,
    pub pad0: f32,
}

impl CompositePushConstants {
    pub const BYTE_SIZE: usize = 64;

    pub fn to_bytes(&self) -> [u8; Self::BYTE_SIZE] {
        let mut b = [0u8; Self::BYTE_SIZE];
        let vals = [
            self.rect_px[0],
            self.rect_px[1],
            self.rect_px[2],
            self.rect_px[3],
            self.tint_rgba[0],
            self.tint_rgba[1],
            self.tint_rgba[2],
            self.tint_rgba[3],
            self.uv_clamp[0],
            self.uv_clamp[1],
            self.uv_clamp[2],
            self.uv_clamp[3],
            self.corner_radius,
            self.saturation,
            self.brightness,
            self.pad0,
        ];
        for (i, v) in vals.iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&v.to_ne_bytes());
        }
        b
    }
}

/// Descriptor binding specification for `vkCreateDescriptorSetLayout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescriptorBindingSpec {
    pub set: u32,
    pub binding: u32,
    pub kind: DescriptorKind,
    pub count: u32,
    pub stages: ShaderStageMask,
}

/// Descriptor set layout plan for the backdrop-blur pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescriptorSetLayoutPlan {
    pub bindings: Vec<DescriptorBindingSpec>,
    pub push_constant_bytes: u32,
}

/// Render target allocation descriptor for intermediate downscale / ping-pong surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderTargetSpec {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub downscale_level: u32,
}

/// Type of GPU pass inside a `BackdropBlurPlan`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BlurPassKind {
    Downscale(DownscalePushConstants),
    BlurHorizontal(BlurPushConstants),
    BlurVertical(BlurPushConstants),
    Composite(CompositePushConstants),
}

/// Single render pass in the multi-pass backdrop blur execution schedule.
#[derive(Debug, Clone, PartialEq)]
pub struct BlurPass {
    pub kind: BlurPassKind,
    /// Source render target ID (`0` = main scene backdrop framebuffer).
    pub src_target: u32,
    /// Destination render target ID (`0` = main output framebuffer).
    pub dst_target: u32,
    pub dst_width: u32,
    pub dst_height: u32,
    pub vertex_count: u32,
}

/// Configuration input for planning a GPU backdrop blur.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackdropBlurConfig {
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub roi: RegionOfInterest,
    /// Gaussian blur radius (`sigma`) in device pixels.
    pub sigma_px: f32,
    pub corner_radius_px: f32,
    pub tint_rgba: [f32; 4],
    pub saturation: f32,
    pub brightness: f32,
}

/// Complete multi-pass GPU execution plan for a CSS `backdrop-filter: blur(...)` region.
#[derive(Debug, Clone, PartialEq)]
pub struct BackdropBlurPlan {
    pub downscale_levels: u32,
    pub expanded_roi: RegionOfInterest,
    pub kernel: GaussianKernel,
    pub targets: Vec<RenderTargetSpec>,
    pub passes: Vec<BlurPass>,
    pub descriptor_layout: DescriptorSetLayoutPlan,
}

impl BackdropBlurPlan {
    /// Selects the optimal power-of-2 downscale level count (`0..=3`) for `sigma_px`
    /// so the effective kernel stays compact and cache-friendly without aliasing.
    pub fn choose_downscale_levels(sigma_px: f32) -> u32 {
        if !sigma_px.is_finite() || sigma_px <= 4.0 {
            0
        } else if sigma_px <= 12.0 {
            1
        } else if sigma_px <= 28.0 {
            2
        } else {
            3
        }
    }

    /// Plans the complete multi-pass downscale + ping-pong H/V Gaussian blur + frosted-glass
    /// composite pipeline for `cfg`.
    pub fn build(cfg: BackdropBlurConfig) -> Result<Self, BackdropBlurError> {
        if cfg.viewport_width == 0 || cfg.viewport_height == 0 {
            return Err(BackdropBlurError::InvalidViewport);
        }
        let sigma = cfg.sigma_px.max(0.0);
        let levels = Self::choose_downscale_levels(sigma);
        let margin = (sigma * 3.0).ceil() as u32;
        let expanded_roi = cfg
            .roi
            .expand_and_clamp(margin, cfg.viewport_width, cfg.viewport_height);

        let scale = 1u32 << levels;
        let effective_sigma = sigma / scale as f32;
        let kernel = GaussianKernel::from_sigma(effective_sigma);

        let mut targets = Vec::new();
        let mut passes = Vec::new();
        let mut next_target_id = 1u32;

        // 1. Progressive 2x2 downscale chain (target 0 -> mip1 -> ... -> mipN)
        let mut cur_src = 0u32;
        let mut cur_w = cfg.viewport_width;
        let mut cur_h = cfg.viewport_height;
        let mut cur_roi = expanded_roi;

        for lvl in 1..=levels {
            let dst_w = cur_w.div_ceil(2).max(1);
            let dst_h = cur_h.div_ceil(2).max(1);
            let dst_id = next_target_id;
            next_target_id += 1;

            targets.push(RenderTargetSpec {
                id: dst_id,
                width: dst_w,
                height: dst_h,
                downscale_level: lvl,
            });

            let pc = DownscalePushConstants {
                uv_clamp: cur_roi.uv_clamp(cur_w, cur_h),
                texel_size: [1.0 / cur_w as f32, 1.0 / cur_h as f32],
                pad0: 0.0,
                pad1: 0.0,
            };
            passes.push(BlurPass {
                kind: BlurPassKind::Downscale(pc),
                src_target: cur_src,
                dst_target: dst_id,
                dst_width: dst_w,
                dst_height: dst_h,
                vertex_count: 4,
            });

            cur_src = dst_id;
            cur_w = dst_w;
            cur_h = dst_h;
            cur_roi = RegionOfInterest {
                x: cur_roi.x / 2,
                y: cur_roi.y / 2,
                width: cur_roi.width.div_ceil(2).max(1),
                height: cur_roi.height.div_ceil(2).max(1),
            };
        }

        // 2. Allocate ping-pong targets at the working blur resolution
        let ping_id = next_target_id;
        next_target_id += 1;
        let pong_id = next_target_id;
        targets.push(RenderTargetSpec {
            id: ping_id,
            width: cur_w,
            height: cur_h,
            downscale_level: levels,
        });
        targets.push(RenderTargetSpec {
            id: pong_id,
            width: cur_w,
            height: cur_h,
            downscale_level: levels,
        });

        let blur_uv_clamp = cur_roi.uv_clamp(cur_w, cur_h);
        let tap_count = kernel.taps.len() as u32;

        // 3. Horizontal separable Gaussian blur pass (cur_src -> ping_id)
        passes.push(BlurPass {
            kind: BlurPassKind::BlurHorizontal(BlurPushConstants {
                uv_clamp: blur_uv_clamp,
                step_uv: [1.0 / cur_w as f32, 0.0],
                tap_count,
                pad0: 0.0,
            }),
            src_target: cur_src,
            dst_target: ping_id,
            dst_width: cur_w,
            dst_height: cur_h,
            vertex_count: 4,
        });

        // 4. Vertical separable Gaussian blur pass (ping_id -> pong_id)
        passes.push(BlurPass {
            kind: BlurPassKind::BlurVertical(BlurPushConstants {
                uv_clamp: blur_uv_clamp,
                step_uv: [0.0, 1.0 / cur_h as f32],
                tap_count,
                pad0: 0.0,
            }),
            src_target: ping_id,
            dst_target: pong_id,
            dst_width: cur_w,
            dst_height: cur_h,
            vertex_count: 4,
        });

        // 5. Final frosted-glass composite pass (pong_id -> main framebuffer 0)
        passes.push(BlurPass {
            kind: BlurPassKind::Composite(CompositePushConstants {
                rect_px: [
                    cfg.roi.x as f32,
                    cfg.roi.y as f32,
                    (cfg.roi.x + cfg.roi.width) as f32,
                    (cfg.roi.y + cfg.roi.height) as f32,
                ],
                tint_rgba: cfg.tint_rgba,
                uv_clamp: blur_uv_clamp,
                corner_radius: cfg.corner_radius_px,
                saturation: cfg.saturation,
                brightness: cfg.brightness,
                pad0: 0.0,
            }),
            src_target: pong_id,
            dst_target: 0,
            dst_width: cfg.viewport_width,
            dst_height: cfg.viewport_height,
            vertex_count: 4,
        });

        let descriptor_layout = DescriptorSetLayoutPlan {
            bindings: vec![
                DescriptorBindingSpec {
                    set: 0,
                    binding: 0,
                    kind: DescriptorKind::CombinedImageSampler,
                    count: 1,
                    stages: ShaderStageMask::FRAGMENT,
                },
                DescriptorBindingSpec {
                    set: 0,
                    binding: 1,
                    kind: DescriptorKind::StorageBuffer,
                    count: 1,
                    stages: ShaderStageMask::FRAGMENT,
                },
            ],
            push_constant_bytes: CompositePushConstants::BYTE_SIZE as u32,
        };

        Ok(Self {
            downscale_levels: levels,
            expanded_roi,
            kernel,
            targets,
            passes,
            descriptor_layout,
        })
    }

    /// Total intermediate render-target RGBA8 VRAM footprint in bytes.
    pub fn estimated_vram_bytes(&self) -> usize {
        self.targets
            .iter()
            .map(|t| (t.width as usize) * (t.height as usize) * 4)
            .sum()
    }
}
