//! `nirvana_webgl` — Sovereign WebGL 1.0 / OpenGL ES 2.0 Graphics Engine (`#![forbid(unsafe_code)]`).
//!
//! Includes:
//! - Full WebGL 1.0 / GLES 2.0 `GLenum` constants (`gl`)
//! - GLSL ES 1.00 preprocessor, reflection extractor & GLSL 4.50 -> Vulkan SPIR-V translator
//!   wired directly to Nirvana's sovereign `nirvana_shader` compiler (`glsl_es`)
//! - Pure-Rust GLSL ES 1.00 parser & shader VM (`float`/`int`/`bool`/`vec2..4`/`mat2..4`,
//!   swizzles, loops, functions, `texture2D`, 40+ math built-ins) (`shader_eval`)
//! - 2D texture storage with wrap modes, bilinear filtering & mipmap pyramid (`texture`)
//! - Clip-space 3D rasterizer with perspective-correct interpolation, depth buffer,
//!   scissor, face culling, and full WebGL blending (`raster`)
//! - Complete `WebGlContext` state machine with buffers, FBOs, renderbuffers, and `readPixels` (`context`).
#![forbid(unsafe_code)]

pub mod context;
pub mod gl;
pub mod glsl_es;
pub mod raster;
pub mod shader_eval;
pub mod texture;

pub use context::{
    ActiveInfo, BufferId, FramebufferId, MAX_TEXTURE_UNITS, MAX_VERTEX_ATTRIBS, ProgramId,
    RenderbufferId, ShaderId, TextureId, WebGlContext,
};
pub use glsl_es::{GlslType, ShaderVarDecl, TranslatedShader, translate_glsl_es};
pub use shader_eval::GlslVal;
pub use texture::Texture2D;
