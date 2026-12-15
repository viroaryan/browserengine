//! Nirvana's own GPU painter.
//!
//! * `vk` — hand-written Vulkan 1.0 bindings and a dynamic loader (no ash, no wgpu).
//! * `context` — instance/device creation, buffers and images.
//! * `renderer` — draws a `nirvana_gfx::DisplayList` with one instanced uber-shader whose
//!   GLSL is compiled at start-up by our own compiler (`nirvana_shader`).
//!
//! The renderer reproduces `nirvana_gfx::Canvas` (the CPU painter) pixel for pixel up to
//! ±1 rounding, so either can draw any frame. When Vulkan is missing, `Renderer::new`
//! fails and callers keep the CPU painter.
//!
//! `unsafe` here is limited to the Vulkan FFI calls (the only other crate that uses it is
//! `nirvana_android`, for JNI); the shader compiler and everything above the driver are safe Rust.

pub mod backdrop_blur;
pub mod webgpu_device;
mod context;
mod renderer;
mod vk;

pub use renderer::{FrameStats, Renderer};
pub use webgpu_device::{
    BlendState, BufferDescriptor, BufferId, BufferMapState, BufferUsage, Color,
    ComputePipelineDescriptor, ComputePipelineId, DepthStencilState, DeviceDescriptor,
    DeviceLostReason, ExecutionStats, Extent3d, GpuAdapter, GpuBindGroup, GpuBindGroupLayout,
    GpuBuffer, GpuCommandBuffer, GpuCommandEncoder, GpuComputePassEncoder, GpuComputePipeline,
    GpuDevice, GpuError, GpuErrorFilter, GpuErrorScope, GpuFeatureName, GpuFeatureSet,
    GpuInstance, GpuLimits, GpuPipelineLayout, GpuQueue, GpuRenderPassEncoder, GpuRenderPipeline,
    GpuSampler, GpuShaderModule, GpuTexture, GpuTextureView, MipLevelCalculator,
    RenderPipelineDescriptor, RenderPipelineId, SamplerDescriptor, SamplerId, ScissorRect,
    ShaderModuleDescriptor, ShaderModuleId, SoftwareWebGpuExecutor, TextureDescriptor,
    TextureFormat, TextureId, TextureUsage, TextureViewDescriptor, TextureViewId,
    VertexBufferLayout, Viewport,
};
