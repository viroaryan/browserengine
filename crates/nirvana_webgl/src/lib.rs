//! `nirvana_webgl` — Sovereign WebGL 1.0 / OpenGL ES 2.0 Graphics Engine (`#![forbid(unsafe_code)]`).
//!
//! Includes:
//! - Full WebGL 1.0 / GLES 2.0 `GLenum` constants (`gl`)
//! - GLSL ES 1.00 preprocessor, reflection extractor & GLSL 4.50 -> Vulkan SPIR-V translator
//!   wired directly to Nirvana's sovereign `nirvana_shader` compiler (`glsl_es`)
//! - Pure-Rust GLSL ES 1.00 parser & shader VM (`float`/`int`/`bool`/`vec2..4`/`mat2..4`,
//!   swizzles, loops, functions, `texture2D`, 40+ math built-ins) (`shader_eval`)
//! - 2D texture storage with wrap modes, bilinear filtering & mipmap pyramid (`texture`)
//! - `TEXTURE_CUBE_MAP` 6-face storage, mipmap generation, exact Table 3.19 projection,
//!   seamless/trilinear sampling, completeness checking & IBL utilities (`cubemap`)
//! - OpenGL ES 2.0 stencil buffer, per-fragment pipeline, `POLYGON_OFFSET_FILL`, and
//!   `OES_standard_derivatives` 2x2 quad derivatives (`stencil`)
//! - GLSL ES 1.00 static semantic validator & vertex-to-fragment link verifier (`glsl_validate`)
//! - Clip-space 3D rasterizer with perspective-correct interpolation, depth buffer,
//!   scissor, face culling, and full WebGL blending (`raster`)
//! - Complete `WebGlContext` state machine with buffers, FBOs, renderbuffers, and `readPixels` (`context`).
#![forbid(unsafe_code)]

pub mod context;
pub mod cubemap;
pub mod gl;
pub mod glsl_es;
pub mod glsl_validate;
pub mod raster;
pub mod shader_eval;
pub mod stencil;
pub mod texture;

pub use context::{
    ActiveInfo, BufferId, FramebufferId, MAX_TEXTURE_UNITS, MAX_VERTEX_ATTRIBS, ProgramId,
    RenderbufferId, ShaderId, TextureId, WebGlContext,
};
pub use cubemap::{
    CubeAtlasLayout, CubeCompletenessReport, CubeError, CubeFace, CubeMapId, CubeMapManager,
    CubeMipLevel, CubeProjection, MipFilter, SphericalHarmonicsL2, TextureCubeMap, UnpackParams,
    project_direction_to_cube,
};
pub use glsl_es::{GlslType, ShaderVarDecl, TranslatedShader, translate_glsl_es};
pub use glsl_validate::{
    DiagnosticCode, GlslLimits, LinkValidationReport, PrecisionQualifier, ShaderStage,
    StorageQualifier, ValType, ValidatedVar, ValidationDiagnostic, ValidationReport,
    validate_glsl_es, validate_program_link, validate_swizzle,
};
pub use shader_eval::GlslVal;
pub use stencil::{
    CompareFunc, DepthBuffer, DepthSlopeMetric, DepthState, DerivativeExtensionState,
    DerivativeHint, FragmentFacing, FragmentTestResult, PerFragmentPipeline, PolygonOffsetState,
    Quad2x2, QuadDerivativeGrid, QuadFragmentInvocation, QuadRasterizer, QuadVertex,
    SampleCoverageState, ScissorRect, ShadowVolumeMode, StencilBuffer, StencilClipStack,
    StencilError, StencilFaceState, StencilOp, StencilOutcome, StencilShadowVolume, StencilState,
    TriangleDepthPlane, dfdx, dfdy, fwidth,
};
pub use texture::Texture2D;
