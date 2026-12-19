//! Display-list renderer on Vulkan.
//!
//! Every display command becomes one or more instanced quads (painter's order is kept;
//! consecutive quads that share a texture form one draw call). Quads are snapped to
//! whole pixels and clipped to the rectangular clip on the CPU exactly as
//! `nirvana_gfx::Canvas` does; the fragment shader reproduces the canvas coverage maths,
//! so the GPU image matches the CPU painter up to ±1 rounding in blending.

use crate::context::{Buffer, Gpu, Image};
use crate::vk::{self, Handle};
use nirvana_core::color::Rgba;
use nirvana_core::geometry::Rect;
use nirvana_font::rasterizer::GlyphBitmap;
use nirvana_gfx::display_list::{DisplayCommand, DisplayList, Layer};
use nirvana_gfx::image::DecodedImage;
use nirvana_gfx::layer::{color_matrix, invert3, mul3};
use nirvana_layout::dimensions::EdgeSizes;
use nirvana_style::effects::FilterOp;
use nirvana_style::values::MixBlendMode;
use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::Instant;

const VERT_SRC: &str = include_str!("shaders/paint.vert");
const FRAG_SRC: &str = include_str!("shaders/paint.frag");

const SOLID: u32 = 0;
const ROUNDED_RECT: u32 = 1;
const ROUNDED_BORDER: u32 = 2;
const GLYPH: u32 = 3;
const IMAGE: u32 = 4;
const LINEAR: u32 = 5;
const RADIAL: u32 = 6;
const TILE: u32 = 7;
const BLUR_H: u32 = 8;
const BLUR_V: u32 = 9;
const LAYER: u32 = 10;
const SHADOW: u32 = 11;
const CONIC: u32 = 12;
const STYLED_BORDER: u32 = 13;
/// Multiplies the layer being drawn by a mask's coverage (CSS Masking 1).
const MASK: u32 = 14;

const INSTANCE_SIZE: usize = 128;
/// `vec4`s per rounded clip in the clip buffer: the box, then the radii of the top
/// corners and of the bottom corners.
const CLIP_STRIDE: usize = 3;
const RAMP_ROWS: u32 = 256;
/// Gradient colour table width: `nirvana_gfx::gradient::LUT_SIZE`.
const RAMP_WIDTH: u32 = nirvana_gfx::gradient::LUT_SIZE as u32;
#[cfg(target_os = "android")]
const ATLAS_SIZE: u32 = 2048;
#[cfg(not(target_os = "android"))]
const ATLAS_SIZE: u32 = 4096;
/// Images not drawn for this many frames are released.
const IMAGE_IDLE_FRAMES: u64 = 240;
const IMAGE_BUDGET_BYTES: usize = 192 * 1024 * 1024;

#[derive(Clone, Copy, Default)]
struct Instance {
    quad: [f32; 4],
    color: [f32; 4],
    p0: [f32; 4],
    p1: [f32; 4],
    p2: [f32; 4],
    /// Corner radii (top-left, top-right) and (bottom-right, bottom-left), `(x, y)` each.
    p3: [f32; 4],
    p4: [f32; 4],
    info: [u32; 4],
}

/// The radii as two `vec4`s: the top corners, then the bottom ones (clockwise).
fn radii_lanes(r: &nirvana_core::Radii) -> ([f32; 4], [f32; 4]) {
    let [tl, tr, br, bl] = r.0;
    ([tl.0, tl.1, tr.0, tr.1], [br.0, br.1, bl.0, bl.1])
}

impl Instance {
    fn write(&self, out: &mut Vec<u8>) {
        for v in self.quad.iter().chain(&self.color).chain(&self.p0).chain(&self.p1).chain(&self.p2).chain(&self.p3).chain(&self.p4) {
            out.extend_from_slice(&v.to_ne_bytes());
        }
        for v in &self.info {
            out.extend_from_slice(&v.to_ne_bytes());
        }
    }
}

/// What a frame drew, for logging and tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    pub instances: usize,
    pub draw_calls: usize,
    pub uploaded_bytes: usize,
    pub build_ms: f32,
    pub gpu_ms: f32,
    pub readback_ms: f32,
}

struct Texture {
    image: Image,
    set: Handle,
    keep: Option<Arc<DecodedImage>>,
    last_used: u64,
    bytes: usize,
}

struct Atlas {
    image: Image,
    size: u32,
    x: u32,
    y: u32,
    row_h: u32,
    map: HashMap<usize, (Arc<GlyphBitmap>, u32, u32)>,
}

impl Atlas {
    fn reset(&mut self) {
        self.x = 0;
        self.y = 0;
        self.row_h = 0;
        self.map.clear();
    }

    /// Shelf allocation with a one-pixel gutter.
    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w + 1 > self.size || h + 1 > self.size {
            return None;
        }
        if self.x + w + 1 > self.size {
            self.x = 0;
            self.y += self.row_h;
            self.row_h = 0;
        }
        if self.y + h + 1 > self.size {
            return None;
        }
        let at = (self.x, self.y);
        self.x += w + 1;
        self.row_h = self.row_h.max(h + 1);
        Some(at)
    }
}

struct Upload {
    image: Handle,
    from_layout: u32,
    regions: Vec<vk::BufferImageCopy>,
}

#[derive(Clone, Copy)]
struct Batch {
    first: u32,
    count: u32,
    set: Option<Handle>,
}

#[derive(Clone, Copy)]
struct BlurCmd {
    x0: i32,
    y0: i32,
    rw: u32,
    rh: u32,
    inst_h: u32,
    inst_v_mid: u32,
    inst_v_final: u32,
}

#[derive(Clone, Copy)]
enum FrameStep {
    Batch(Batch),
    Blur(BlurCmd),
    BeginLayer(u32),
    CompositeLayer { src_id: u32, dst_id: Option<u32>, inst: u32 },
    /// Multiplies the current layer by the coverage image bound as `set`.
    Mask { inst: u32, set: Handle },
    EndLayer(Option<u32>),
}

struct LayerTarget {
    image: Image,
    framebuffer: Handle,
    set: Handle,
}

struct PassSet {
    clear_pass: Handle,
    clear_pipeline: Handle,
    load_pass: Handle,
    load_pipeline: Handle,
    load_blur_pipeline: Handle,
    /// Load pass, blend `dst * src.a`: multiplies what is drawn by a mask's coverage.
    mask_pipeline: Handle,
    blur_pass: Handle,
    blur_pipeline: Handle,
}

struct BlurScratch {
    src: Image,
    src_fb: Handle,
    src_set: Handle,
    tmp: Image,
    tmp_fb: Handle,
    tmp_set: Handle,
}

struct Target {
    image: Image,
    format: u32,
    wide: bool,
    framebuffer: Handle,
    readback: Buffer,
    blur: Option<BlurScratch>,
    layers: Vec<LayerTarget>,
}

struct SurfaceTarget {
    surface: Handle,
    swapchain: Handle,
    images: Vec<Handle>,
    width: u32,
    height: u32,
    img_avail: Handle,
    render_done: Handle,
}

/// The GPU painter. Create once; `render` or `render_to_surface` per frame.
pub struct Renderer {
    /// Pass/pipeline sets for RGBA8 (opaque frames) and RGBA16F (translucent frames).
    passes: [PassSet; 2],
    set_layout0: Handle,
    set_layout1: Handle,
    pipeline_layout: Handle,
    sampler: Handle,
    pool0: Handle,
    set0: Handle,
    pool1: Handle,
    cmd_pool: Handle,
    cmd: vk::CommandBuffer,
    fence: Handle,
    target: Option<Target>,
    surface: Option<SurfaceTarget>,
    instances: Buffer,
    clips: Buffer,
    staging: Buffer,
    atlas: Atlas,
    ramps: Image,
    dummy: Texture,
    images: HashMap<usize, Texture>,
    /// Colour glyphs (emoji) as images, keyed by their pixel buffer.
    color_glyphs: HashMap<usize, (Arc<Vec<u8>>, Arc<DecodedImage>)>,
    /// Mask coverage images by content hash, with the frame they were last used in, so
    /// an unchanged mask is uploaded once.
    mask_images: HashMap<u64, (Arc<DecodedImage>, u64)>,
    temp: Vec<Texture>,
    frame: u64,
    set0_buffer: Handle,
    gpu: Gpu,
}

// SAFETY: all Vulkan objects are owned and only used through `&mut self`.
unsafe impl Send for Renderer {}

fn compile(src: &str, stage: nirvana_shader::Stage) -> Result<Vec<u32>, String> {
    nirvana_shader::compile(src, stage).map_err(|e| format!("shader compile error: {e}"))
}

impl Renderer {
    /// Creates the device, pipeline and atlases. Fails (so the caller keeps the CPU
    /// painter) when no Vulkan driver or adapter is available.
    pub fn new() -> Result<Self, String> {
        let gpu = Gpu::new()?;
        let vert = compile(VERT_SRC, nirvana_shader::Stage::Vertex)?;
        let frag = compile(FRAG_SRC, nirvana_shader::Stage::Fragment)?;
        let dev = gpu.device;
        let d = &gpu.d;
        let h = |r: vk::VkResult, what: &str, out: Handle| -> Result<Handle, String> { vk::check(r, what).map(|_| out) };

        // SAFETY (whole block): every create call receives fully initialised create-info
        // structs that outlive the call; handles are owned by the returned Renderer.
        unsafe {
            let frag_stage = vk::SHADER_STAGE_FRAGMENT;
            let b0 = [
                vk::DescriptorSetLayoutBinding { binding: 0, descriptor_type: vk::DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, descriptor_count: 1, stage_flags: frag_stage, p_immutable_samplers: null() },
                vk::DescriptorSetLayoutBinding { binding: 1, descriptor_type: vk::DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, descriptor_count: 1, stage_flags: frag_stage, p_immutable_samplers: null() },
                vk::DescriptorSetLayoutBinding { binding: 2, descriptor_type: vk::DESCRIPTOR_TYPE_STORAGE_BUFFER, descriptor_count: 1, stage_flags: frag_stage, p_immutable_samplers: null() },
            ];
            let b1 = [vk::DescriptorSetLayoutBinding { binding: 0, descriptor_type: vk::DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, descriptor_count: 1, stage_flags: frag_stage, p_immutable_samplers: null() }];
            let mut set_layout0 = 0;
            let mut set_layout1 = 0;
            let l0 = vk::DescriptorSetLayoutCreateInfo { s_type: vk::st::DESCRIPTOR_SET_LAYOUT_CREATE_INFO, binding_count: 3, p_bindings: b0.as_ptr(), ..Default::default() };
            let l1 = vk::DescriptorSetLayoutCreateInfo { s_type: vk::st::DESCRIPTOR_SET_LAYOUT_CREATE_INFO, binding_count: 1, p_bindings: b1.as_ptr(), ..Default::default() };
            h((d.create_descriptor_set_layout)(dev, &l0, null(), &mut set_layout0), "vkCreateDescriptorSetLayout", 0)?;
            h((d.create_descriptor_set_layout)(dev, &l1, null(), &mut set_layout1), "vkCreateDescriptorSetLayout", 0)?;
            let layouts = [set_layout0, set_layout1];
            let push = vk::PushConstantRange { stage_flags: vk::SHADER_STAGE_VERTEX, offset: 0, size: 8 };
            let plci = vk::PipelineLayoutCreateInfo {
                s_type: vk::st::PIPELINE_LAYOUT_CREATE_INFO,
                set_layout_count: 2,
                p_set_layouts: layouts.as_ptr(),
                push_constant_range_count: 1,
                p_push_constant_ranges: &push,
                ..Default::default()
            };
            let mut pipeline_layout = 0;
            h((d.create_pipeline_layout)(dev, &plci, null(), &mut pipeline_layout), "vkCreatePipelineLayout", 0)?;

            let module = |code: &[u32]| -> Result<Handle, String> {
                let ci = vk::ShaderModuleCreateInfo { s_type: vk::st::SHADER_MODULE_CREATE_INFO, code_size: code.len() * 4, p_code: code.as_ptr(), ..Default::default() };
                let mut m = 0;
                vk::check((d.create_shader_module)(dev, &ci, null(), &mut m), "vkCreateShaderModule").map(|_| m)
            };
            let vs = module(&vert)?;
            let fs = module(&frag)?;
            let p8 = create_pass(&gpu, vk::FORMAT_R8G8B8A8_UNORM, pipeline_layout, vs, fs);
            let p16 = create_pass(&gpu, vk::FORMAT_R16G16B16A16_SFLOAT, pipeline_layout, vs, fs);
            (d.destroy_shader_module)(dev, vs, null());
            (d.destroy_shader_module)(dev, fs, null());
            let passes = [p8?, p16?];

            let sci = vk::SamplerCreateInfo {
                s_type: vk::st::SAMPLER_CREATE_INFO,
                mag_filter: vk::FILTER_NEAREST,
                min_filter: vk::FILTER_NEAREST,
                address_mode_u: vk::SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                address_mode_v: vk::SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                address_mode_w: vk::SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                max_anisotropy: 1.0,
                ..Default::default()
            };
            let mut sampler = 0;
            h((d.create_sampler)(dev, &sci, null(), &mut sampler), "vkCreateSampler", 0)?;

            let sizes0 = [
                vk::DescriptorPoolSize { ty: vk::DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, descriptor_count: 2 },
                vk::DescriptorPoolSize { ty: vk::DESCRIPTOR_TYPE_STORAGE_BUFFER, descriptor_count: 1 },
            ];
            let p0 = vk::DescriptorPoolCreateInfo { s_type: vk::st::DESCRIPTOR_POOL_CREATE_INFO, max_sets: 1, pool_size_count: 2, p_pool_sizes: sizes0.as_ptr(), ..Default::default() };
            let mut pool0 = 0;
            h((d.create_descriptor_pool)(dev, &p0, null(), &mut pool0), "vkCreateDescriptorPool", 0)?;
            let sizes1 = [vk::DescriptorPoolSize { ty: vk::DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, descriptor_count: 4096 }];
            let p1 = vk::DescriptorPoolCreateInfo {
                s_type: vk::st::DESCRIPTOR_POOL_CREATE_INFO,
                flags: vk::DESCRIPTOR_POOL_CREATE_FREE_DESCRIPTOR_SET,
                max_sets: 4096,
                pool_size_count: 1,
                p_pool_sizes: sizes1.as_ptr(),
                ..Default::default()
            };
            let mut pool1 = 0;
            h((d.create_descriptor_pool)(dev, &p1, null(), &mut pool1), "vkCreateDescriptorPool", 0)?;
            let ai = vk::DescriptorSetAllocateInfo { s_type: vk::st::DESCRIPTOR_SET_ALLOCATE_INFO, descriptor_pool: pool0, descriptor_set_count: 1, p_set_layouts: &set_layout0, ..Default::default() };
            let mut set0 = 0;
            h((d.allocate_descriptor_sets)(dev, &ai, &mut set0), "vkAllocateDescriptorSets", 0)?;

            let cpci = vk::CommandPoolCreateInfo { s_type: vk::st::COMMAND_POOL_CREATE_INFO, flags: vk::COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER, queue_family_index: gpu.queue_family, ..Default::default() };
            let mut cmd_pool = 0;
            h((d.create_command_pool)(dev, &cpci, null(), &mut cmd_pool), "vkCreateCommandPool", 0)?;
            let cbai = vk::CommandBufferAllocateInfo { s_type: vk::st::COMMAND_BUFFER_ALLOCATE_INFO, command_pool: cmd_pool, level: vk::COMMAND_BUFFER_LEVEL_PRIMARY, command_buffer_count: 1, ..Default::default() };
            let mut cmd = 0;
            vk::check((d.allocate_command_buffers)(dev, &cbai, &mut cmd), "vkAllocateCommandBuffers")?;
            let fci = vk::FenceCreateInfo { s_type: vk::st::FENCE_CREATE_INFO, ..Default::default() };
            let mut fence = 0;
            h((d.create_fence)(dev, &fci, null(), &mut fence), "vkCreateFence", 0)?;

            let atlas_size = ATLAS_SIZE.min(gpu.max_image_dimension);
            let atlas_image = gpu.image(atlas_size, atlas_size, vk::FORMAT_R8_UNORM, vk::IMAGE_USAGE_SAMPLED | vk::IMAGE_USAGE_TRANSFER_DST)?;
            let ramps = gpu.image(RAMP_WIDTH, RAMP_ROWS, vk::FORMAT_R8G8B8A8_UNORM, vk::IMAGE_USAGE_SAMPLED | vk::IMAGE_USAGE_TRANSFER_DST)?;
            let dummy_image = gpu.image(1, 1, vk::FORMAT_R8G8B8A8_UNORM, vk::IMAGE_USAGE_SAMPLED | vk::IMAGE_USAGE_TRANSFER_DST)?;

            let mut r = Renderer {
                passes,
                set_layout0,
                set_layout1,
                pipeline_layout,
                sampler,
                pool0,
                set0,
                pool1,
                cmd_pool,
                cmd,
                fence,
                target: None,
                surface: None,
                instances: Buffer::default(),
                clips: Buffer::default(),
                staging: Buffer::default(),
                atlas: Atlas { image: atlas_image, size: atlas_size, x: 0, y: 0, row_h: 0, map: HashMap::new() },
                ramps,
                dummy: Texture { image: dummy_image, set: 0, keep: None, last_used: 0, bytes: 4 },
                images: HashMap::new(),
                color_glyphs: HashMap::new(),
                mask_images: HashMap::new(),
                temp: Vec::new(),
                frame: 0,
                set0_buffer: 0,
                gpu,
            };
            r.dummy.set = r.image_set(r.dummy.image.view)?;
            r.init_layouts()?;
            Ok(r)
        }
    }

    /// Adapter name, e.g. "NVIDIA GeForce RTX 3060" or "Adreno (TM) 740".
    pub fn adapter_name(&self) -> &str {
        &self.gpu.name
    }

    /// True for software rasterisers (e.g. SwiftShader, lavapipe), which are slower
    /// than our own CPU painter.
    pub fn is_software(&self) -> bool {
        self.gpu.device_type == 4
    }

    /// Whether direct Vulkan swapchain presentation extensions (`VK_KHR_surface` +
    /// `VK_KHR_swapchain`) are available on this adapter.
    pub fn supports_surface(&self) -> bool {
        self.gpu.wsi.is_some()
    }

    /// Whether an Android `ANativeWindow` surface can be attached directly for
    /// zero-readback swapchain presentation.
    pub fn supports_android_surface(&self) -> bool {
        self.gpu.wsi.as_ref().is_some_and(|w| w.create_android_surface.is_some())
    }

    /// Whether every command of `list` can be drawn on the GPU. What it cannot draw yet:
    /// layers with a blend mode, a clip-path, or a blur or drop-shadow filter, and
    /// backdrop filters other than a plain blur. Those frames are painted on the CPU.
    pub fn supports(list: &DisplayList) -> bool {
        list.commands.iter().all(|cmd| match cmd {
            DisplayCommand::PushLayer(layer) => {
                layer.blend == MixBlendMode::Normal
                    && layer.clip.is_none()
                    && !layer.filters.iter().any(|f| matches!(f, FilterOp::Blur(_) | FilterOp::DropShadow { .. }))
            }
            DisplayCommand::BackdropFilter { filters, opacity, .. } => backdrop_is_blur(filters, *opacity),
            _ => true,
        })
    }

    fn image_set(&self, view: Handle) -> Result<Handle, String> {
        let d = &self.gpu.d;
        let ai = vk::DescriptorSetAllocateInfo { s_type: vk::st::DESCRIPTOR_SET_ALLOCATE_INFO, descriptor_pool: self.pool1, descriptor_set_count: 1, p_set_layouts: &self.set_layout1, ..Default::default() };
        let mut set = 0;
        // SAFETY: pool and layout are live; FREE_DESCRIPTOR_SET pool.
        vk::check(unsafe { (d.allocate_descriptor_sets)(self.gpu.device, &ai, &mut set) }, "vkAllocateDescriptorSets")?;
        let info = vk::DescriptorImageInfo { sampler: self.sampler, image_view: view, image_layout: vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        let w = vk::WriteDescriptorSet {
            s_type: vk::st::WRITE_DESCRIPTOR_SET,
            dst_set: set,
            descriptor_count: 1,
            descriptor_type: vk::DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
            p_image_info: &info,
            ..Default::default()
        };
        // SAFETY: the set is not in use by any pending command buffer.
        unsafe { (d.update_descriptor_sets)(self.gpu.device, 1, &w, 0, null()) };
        Ok(set)
    }

    fn free_texture(&mut self, mut t: Texture) {
        // SAFETY: called only after the fence of the last frame using it was waited on.
        unsafe { (self.gpu.d.free_descriptor_sets)(self.gpu.device, self.pool1, 1, &t.set) };
        self.gpu.destroy_image(&mut t.image);
    }

    /// One-time layout initialisation so every sampled image starts readable.
    fn init_layouts(&mut self) -> Result<(), String> {
        let mut staging = self.gpu.buffer(16, vk::BUFFER_USAGE_TRANSFER_SRC, true)?;
        staging.write(0, &[255, 255, 255, 255]);
        let images = [self.atlas.image.handle, self.ramps.handle];
        let dummy = self.dummy.image.handle;
        let d = &self.gpu.d;
        let cmd = self.cmd;
        // SAFETY: recording into our own command buffer, then waiting for completion.
        unsafe {
            self.begin()?;
            for img in images {
                barrier(d, cmd, img, vk::IMAGE_LAYOUT_UNDEFINED, vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, 0, vk::ACCESS_SHADER_READ, vk::STAGE_TOP_OF_PIPE, vk::STAGE_FRAGMENT_SHADER);
            }
            barrier(d, cmd, dummy, vk::IMAGE_LAYOUT_UNDEFINED, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 0, vk::ACCESS_TRANSFER_WRITE, vk::STAGE_TOP_OF_PIPE, vk::STAGE_TRANSFER);
            let region = vk::BufferImageCopy { image_subresource: vk::ImageSubresourceLayers::color(), image_extent: vk::Extent3D { width: 1, height: 1, depth: 1 }, ..Default::default() };
            (d.cmd_copy_buffer_to_image)(cmd, staging.handle, dummy, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);
            barrier(d, cmd, dummy, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, vk::ACCESS_TRANSFER_WRITE, vk::ACCESS_SHADER_READ, vk::STAGE_TRANSFER, vk::STAGE_FRAGMENT_SHADER);
            self.submit_and_wait()?;
        }
        self.gpu.destroy_buffer(&mut staging);
        Ok(())
    }

    unsafe fn begin(&self) -> Result<(), String> {
        let bi = vk::CommandBufferBeginInfo { s_type: vk::st::COMMAND_BUFFER_BEGIN_INFO, flags: vk::COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT, ..Default::default() };
        // SAFETY: the command buffer is idle (previous submission waited on).
        vk::check(unsafe { (self.gpu.d.begin_command_buffer)(self.cmd, &bi) }, "vkBeginCommandBuffer")
    }

    unsafe fn submit_and_wait(&self) -> Result<(), String> {
        let d = &self.gpu.d;
        // SAFETY: recorded command buffer; fence unsignalled; we block until done.
        unsafe {
            vk::check((d.end_command_buffer)(self.cmd), "vkEndCommandBuffer")?;
            let si = vk::SubmitInfo { s_type: vk::st::SUBMIT_INFO, command_buffer_count: 1, p_command_buffers: &self.cmd, ..Default::default() };
            vk::check((d.queue_submit)(self.gpu.queue, 1, &si, self.fence), "vkQueueSubmit")?;
            let r = (d.wait_for_fences)(self.gpu.device, 1, &self.fence, 1, 10_000_000_000);
            vk::check((d.reset_fences)(self.gpu.device, 1, &self.fence), "vkResetFences")?;
            vk::check(r, "vkWaitForFences")
        }
    }

    fn destroy_target(&mut self) {
        if let Some(mut t) = self.target.take() {
            let d = &self.gpu.d;
            let dev = self.gpu.device;
            if let Some(mut b) = t.blur.take() {
                // SAFETY: previous frames completed (we wait on every submission).
                unsafe {
                    (d.free_descriptor_sets)(dev, self.pool1, 1, &b.src_set);
                    (d.free_descriptor_sets)(dev, self.pool1, 1, &b.tmp_set);
                    (d.destroy_framebuffer)(dev, b.src_fb, null());
                    (d.destroy_framebuffer)(dev, b.tmp_fb, null());
                }
                self.gpu.destroy_image(&mut b.src);
                self.gpu.destroy_image(&mut b.tmp);
            }
            for mut l in t.layers.drain(..) {
                // SAFETY: previous frames completed (we wait on every submission).
                unsafe {
                    (d.free_descriptor_sets)(dev, self.pool1, 1, &l.set);
                    (d.destroy_framebuffer)(dev, l.framebuffer, null());
                }
                self.gpu.destroy_image(&mut l.image);
            }
            // SAFETY: previous frames completed (we wait on every submission).
            unsafe { (d.destroy_framebuffer)(dev, t.framebuffer, null()) };
            self.gpu.destroy_image(&mut t.image);
            self.gpu.destroy_buffer(&mut t.readback);
        }
    }

    fn ensure_target(&mut self, width: u32, height: u32, wide: bool, need_readback: bool, need_blur: bool, need_layers: usize) -> Result<(), String> {
        let same_size = self
            .target
            .as_ref()
            .is_some_and(|t| t.image.width == width && t.image.height == height && t.wide == wide);
        if !same_size {
            self.destroy_target();
            let format = if wide { vk::FORMAT_R16G16B16A16_SFLOAT } else { vk::FORMAT_R8G8B8A8_UNORM };
            let image = self.gpu.image(width, height, format, vk::IMAGE_USAGE_COLOR_ATTACHMENT | vk::IMAGE_USAGE_TRANSFER_SRC)?;
            let fci = vk::FramebufferCreateInfo {
                s_type: vk::st::FRAMEBUFFER_CREATE_INFO,
                render_pass: self.passes[wide as usize].clear_pass,
                attachment_count: 1,
                p_attachments: &image.view,
                width,
                height,
                layers: 1,
                ..Default::default()
            };
            let mut framebuffer = 0;
            // SAFETY: view matches the render pass attachment.
            vk::check(unsafe { (self.gpu.d.create_framebuffer)(self.gpu.device, &fci, null(), &mut framebuffer) }, "vkCreateFramebuffer")?;
            let readback = if need_readback {
                let bpp = if wide { 8 } else { 4 };
                self.gpu.buffer(width as u64 * height as u64 * bpp, vk::BUFFER_USAGE_TRANSFER_DST, true)?
            } else {
                Buffer::default()
            };
            self.target = Some(Target { image, format, wide, framebuffer, readback, blur: None, layers: Vec::new() });
        } else if need_readback && self.target.as_ref().is_some_and(|t| t.readback.handle == 0) {
            let bpp = if wide { 8 } else { 4 };
            let rb = self.gpu.buffer(width as u64 * height as u64 * bpp, vk::BUFFER_USAGE_TRANSFER_DST, true)?;
            if let Some(t) = &mut self.target {
                t.readback = rb;
            }
        }
        if need_blur && self.target.as_ref().is_some_and(|t| t.blur.is_none()) {
            let format = self.target.as_ref().expect("target").format;
            let blur_pass = self.passes[wide as usize].blur_pass;
            let src = self.gpu.image(width, height, format, vk::IMAGE_USAGE_COLOR_ATTACHMENT | vk::IMAGE_USAGE_TRANSFER_DST | vk::IMAGE_USAGE_SAMPLED)?;
            let tmp = match self.gpu.image(width, height, format, vk::IMAGE_USAGE_COLOR_ATTACHMENT | vk::IMAGE_USAGE_SAMPLED) {
                Ok(img) => img,
                Err(e) => {
                    let mut s = src;
                    self.gpu.destroy_image(&mut s);
                    return Err(e);
                }
            };
            let src_set = self.image_set(src.view)?;
            let tmp_set = self.image_set(tmp.view)?;
            let mut src_fb = 0;
            let mut tmp_fb = 0;
            let mk_fb = |view: Handle, fb: &mut Handle| -> Result<(), String> {
                let ci = vk::FramebufferCreateInfo {
                    s_type: vk::st::FRAMEBUFFER_CREATE_INFO,
                    render_pass: blur_pass,
                    attachment_count: 1,
                    p_attachments: &view,
                    width,
                    height,
                    layers: 1,
                    ..Default::default()
                };
                // SAFETY: view matches blur_pass attachment.
                vk::check(unsafe { (self.gpu.d.create_framebuffer)(self.gpu.device, &ci, null(), fb) }, "vkCreateFramebuffer")
            };
            mk_fb(src.view, &mut src_fb)?;
            mk_fb(tmp.view, &mut tmp_fb)?;
            self.target.as_mut().expect("target").blur = Some(BlurScratch { src, src_fb, src_set, tmp, tmp_fb, tmp_set });
        }
        let format = self.target.as_ref().expect("target").format;
        let clear_pass = self.passes[wide as usize].clear_pass;
        while self.target.as_ref().expect("target").layers.len() < need_layers {
            let img = self.gpu.image(width, height, format, vk::IMAGE_USAGE_COLOR_ATTACHMENT | vk::IMAGE_USAGE_TRANSFER_SRC | vk::IMAGE_USAGE_SAMPLED)?;
            let set = match self.image_set(img.view) {
                Ok(s) => s,
                Err(e) => {
                    let mut img = img;
                    self.gpu.destroy_image(&mut img);
                    return Err(e);
                }
            };
            let ci = vk::FramebufferCreateInfo {
                s_type: vk::st::FRAMEBUFFER_CREATE_INFO,
                render_pass: clear_pass,
                attachment_count: 1,
                p_attachments: &img.view,
                width,
                height,
                layers: 1,
                ..Default::default()
            };
            let mut fb = 0;
            // SAFETY: `img.view` matches `clear_pass` attachment format and size.
            if let Err(e) = vk::check(unsafe { (self.gpu.d.create_framebuffer)(self.gpu.device, &ci, null(), &mut fb) }, "vkCreateFramebuffer") {
                // SAFETY: `set` was allocated in this frame setup and is idle.
                unsafe { (self.gpu.d.free_descriptor_sets)(self.gpu.device, self.pool1, 1, &set) };
                let mut img = img;
                self.gpu.destroy_image(&mut img);
                return Err(e);
            }
            self.target.as_mut().expect("target").layers.push(LayerTarget { image: img, framebuffer: fb, set });
        }
        Ok(())
    }

    fn ensure_buffer(gpu: &Gpu, buf: &mut Buffer, need: usize, usage: vk::Flags) -> Result<(), String> {
        if buf.handle != 0 && buf.size as usize >= need {
            return Ok(());
        }
        gpu.destroy_buffer(buf);
        let size = need.max(64 * 1024).next_power_of_two() as u64;
        *buf = gpu.buffer(size, usage, true)?;
        Ok(())
    }

    fn destroy_surface_target(&mut self, destroy_surface: bool) {
        let Some(mut st) = self.surface.take() else { return };
        self.gpu.wait_idle();
        if let Some(wsi) = &self.gpu.wsi {
            // SAFETY: device is idle; swapchain and semaphores belong to this device.
            unsafe {
                if st.swapchain != 0 {
                    (wsi.dev.destroy_swapchain_khr)(self.gpu.device, st.swapchain, null());
                    st.swapchain = 0;
                }
                if st.img_avail != 0 {
                    (self.gpu.d.destroy_semaphore)(self.gpu.device, st.img_avail, null());
                    st.img_avail = 0;
                }
                if st.render_done != 0 {
                    (self.gpu.d.destroy_semaphore)(self.gpu.device, st.render_done, null());
                    st.render_done = 0;
                }
                if destroy_surface && st.surface != 0 {
                    (wsi.inst.destroy_surface_khr)(self.gpu.instance, st.surface, null());
                    st.surface = 0;
                }
            }
        }
        if !destroy_surface && st.surface != 0 {
            self.surface = Some(st);
        }
    }

    /// Detaches any active swapchain and `VkSurfaceKHR` (must be called before the host
    /// window / Android `ANativeWindow` is destroyed).
    pub fn clear_surface(&mut self) {
        self.destroy_surface_target(true);
    }

    fn build_swapchain_for_surface(&mut self, surface: Handle, width: u32, height: u32, old_swapchain: Handle) -> Result<SurfaceTarget, String> {
        let wsi = self.gpu.wsi.as_ref().ok_or_else(|| "Vulkan surface extensions not available".to_string())?;
        let mut supported: vk::Bool32 = 0;
        // SAFETY: valid physical device, queue family, and surface handle.
        vk::check(
            unsafe { (wsi.inst.get_physical_device_surface_support_khr)(self.gpu.physical_device, self.gpu.queue_family, surface, &mut supported) },
            "vkGetPhysicalDeviceSurfaceSupportKHR",
        )?;
        if supported == 0 {
            return Err("graphics queue does not support surface presentation".into());
        }
        let mut caps = vk::SurfaceCapabilitiesKHR::default();
        // SAFETY: valid physical device and surface.
        vk::check(
            unsafe { (wsi.inst.get_physical_device_surface_capabilities_khr)(self.gpu.physical_device, surface, &mut caps) },
            "vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
        )?;
        let mut nfmt = 0u32;
        // SAFETY: two-call Vulkan surface format query.
        vk::check(
            unsafe { (wsi.inst.get_physical_device_surface_formats_khr)(self.gpu.physical_device, surface, &mut nfmt, null_mut()) },
            "vkGetPhysicalDeviceSurfaceFormatsKHR",
        )?;
        let mut fmts = vec![vk::SurfaceFormatKHR::default(); nfmt as usize];
        if nfmt > 0 {
            // SAFETY: `fmts` has capacity for `nfmt` entries.
            vk::check(
                unsafe { (wsi.inst.get_physical_device_surface_formats_khr)(self.gpu.physical_device, surface, &mut nfmt, fmts.as_mut_ptr()) },
                "vkGetPhysicalDeviceSurfaceFormatsKHR",
            )?;
        }
        let chosen = fmts
            .iter()
            .copied()
            .find(|f| f.format == vk::FORMAT_R8G8B8A8_UNORM || f.format == vk::FORMAT_B8G8R8A8_UNORM)
            .or_else(|| fmts.first().copied())
            .unwrap_or(vk::SurfaceFormatKHR {
                format: vk::FORMAT_R8G8B8A8_UNORM,
                color_space: vk::COLOR_SPACE_SRGB_NONLINEAR_KHR,
            });
        let extent = if caps.current_extent.width != u32::MAX && caps.current_extent.width > 0 && caps.current_extent.height > 0 {
            caps.current_extent
        } else {
            vk::Extent2D {
                width: width.clamp(caps.min_image_extent.width.max(1), caps.max_image_extent.width.max(1)),
                height: height.clamp(caps.min_image_extent.height.max(1), caps.max_image_extent.height.max(1)),
            }
        };
        let mut min_images = caps.min_image_count.max(2);
        if caps.max_image_count > 0 {
            min_images = min_images.min(caps.max_image_count);
        }
        let alpha = if caps.supported_composite_alpha & vk::COMPOSITE_ALPHA_OPAQUE_BIT_KHR != 0 {
            vk::COMPOSITE_ALPHA_OPAQUE_BIT_KHR
        } else if caps.supported_composite_alpha & vk::COMPOSITE_ALPHA_INHERIT_BIT_KHR != 0 {
            vk::COMPOSITE_ALPHA_INHERIT_BIT_KHR
        } else {
            let lsb = caps.supported_composite_alpha.trailing_zeros();
            if lsb < 32 { 1u32 << lsb } else { vk::COMPOSITE_ALPHA_OPAQUE_BIT_KHR }
        };
        if caps.supported_usage_flags & vk::IMAGE_USAGE_TRANSFER_DST == 0 {
            return Err("swapchain surface does not support TRANSFER_DST".into());
        }
        let sci = vk::SwapchainCreateInfoKHR {
            s_type: vk::st::SWAPCHAIN_CREATE_INFO_KHR,
            surface,
            min_image_count: min_images,
            image_format: chosen.format,
            image_color_space: chosen.color_space,
            image_extent: extent,
            image_array_layers: 1,
            image_usage: vk::IMAGE_USAGE_COLOR_ATTACHMENT | vk::IMAGE_USAGE_TRANSFER_DST,
            image_sharing_mode: vk::SHARING_MODE_EXCLUSIVE,
            pre_transform: if caps.supported_transforms & vk::SURFACE_TRANSFORM_IDENTITY_BIT_KHR != 0 {
                vk::SURFACE_TRANSFORM_IDENTITY_BIT_KHR
            } else {
                caps.current_transform
            },
            composite_alpha: alpha,
            present_mode: vk::PRESENT_MODE_FIFO_KHR,
            clipped: 1,
            old_swapchain,
            ..Default::default()
        };
        let mut swapchain = 0;
        // SAFETY: valid swapchain create info; `old_swapchain` may be 0 or previous handle.
        vk::check(unsafe { (wsi.dev.create_swapchain_khr)(self.gpu.device, &sci, null(), &mut swapchain) }, "vkCreateSwapchainKHR")?;
        if old_swapchain != 0 {
            // SAFETY: retired swapchain replaced atomically above.
            unsafe { (wsi.dev.destroy_swapchain_khr)(self.gpu.device, old_swapchain, null()) };
        }
        let mut count = 0u32;
        // SAFETY: two-call query for swapchain images.
        vk::check(unsafe { (wsi.dev.get_swapchain_images_khr)(self.gpu.device, swapchain, &mut count, null_mut()) }, "vkGetSwapchainImagesKHR")?;
        let mut images = vec![0u64; count as usize];
        if count > 0 {
            // SAFETY: `images` has capacity for `count` handles.
            vk::check(unsafe { (wsi.dev.get_swapchain_images_khr)(self.gpu.device, swapchain, &mut count, images.as_mut_ptr()) }, "vkGetSwapchainImagesKHR")?;
        }
        let sem_ci = vk::SemaphoreCreateInfo { s_type: vk::st::SEMAPHORE_CREATE_INFO, ..Default::default() };
        let mut img_avail = 0;
        let mut render_done = 0;
        // SAFETY: valid device and create info.
        unsafe {
            vk::check((self.gpu.d.create_semaphore)(self.gpu.device, &sem_ci, null(), &mut img_avail), "vkCreateSemaphore")?;
            vk::check((self.gpu.d.create_semaphore)(self.gpu.device, &sem_ci, null(), &mut render_done), "vkCreateSemaphore")?;
        }
        Ok(SurfaceTarget {
            surface,
            swapchain,
            images,
            width: extent.width,
            height: extent.height,
            img_avail,
            render_done,
        })
    }

    /// Attaches an Android `ANativeWindow` pointer for direct zero-readback GPU presentation.
    ///
    /// # Safety
    /// `window` must be a valid non-null `ANativeWindow*` that stays alive until
    /// `clear_surface` or another `set_android_surface` call returns.
    pub unsafe fn set_android_surface(&mut self, window: *mut std::ffi::c_void, width: u32, height: u32) -> Result<(), String> {
        if window.is_null() {
            return Err("null ANativeWindow".into());
        }
        let create_fn = self
            .gpu
            .wsi
            .as_ref()
            .and_then(|w| w.create_android_surface)
            .ok_or_else(|| "VK_KHR_android_surface not available".to_string())?;
        self.clear_surface();
        let ci = vk::AndroidSurfaceCreateInfoKHR {
            s_type: vk::st::ANDROID_SURFACE_CREATE_INFO_KHR,
            window,
            ..Default::default()
        };
        let mut surface = 0;
        // SAFETY: caller guarantees `window` is a valid ANativeWindow*.
        vk::check(unsafe { create_fn(self.gpu.instance, &ci, null(), &mut surface) }, "vkCreateAndroidSurfaceKHR")?;
        match self.build_swapchain_for_surface(surface, width.max(1), height.max(1), 0) {
            Ok(st) => {
                self.surface = Some(st);
                Ok(())
            }
            Err(e) => {
                if let Some(wsi) = &self.gpu.wsi {
                    // SAFETY: surface creation succeeded and no swapchain holds it.
                    unsafe { (wsi.inst.destroy_surface_khr)(self.gpu.instance, surface, null()) };
                }
                Err(e)
            }
        }
    }

    /// Recreates the swapchain on the attached surface for `(width, height)`.
    pub fn resize_surface(&mut self, width: u32, height: u32) -> Result<(), String> {
        let Some(mut old) = self.surface.take() else {
            return Err("no attached surface".into());
        };
        self.gpu.wait_idle();
        // SAFETY: device idle; semaphores belong to this device.
        unsafe {
            if old.img_avail != 0 {
                (self.gpu.d.destroy_semaphore)(self.gpu.device, old.img_avail, null());
            }
            if old.render_done != 0 {
                (self.gpu.d.destroy_semaphore)(self.gpu.device, old.render_done, null());
            }
        }
        let surface = old.surface;
        let old_sc = old.swapchain;
        old.surface = 0;
        old.swapchain = 0;
        match self.build_swapchain_for_surface(surface, width.max(1), height.max(1), old_sc) {
            Ok(st) => {
                self.surface = Some(st);
                Ok(())
            }
            Err(e) => {
                if let Some(wsi) = &self.gpu.wsi {
                    // SAFETY: clean up surface on failure.
                    unsafe { (wsi.inst.destroy_surface_khr)(self.gpu.instance, surface, null()) };
                }
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_frame(&mut self, list: &DisplayList, width: u32, height: u32, base_x: f32, base_y: f32, scale: f32, wide: bool, need_readback: bool) -> Result<(Frame, f32), String> {
        self.frame += 1;
        for t in std::mem::take(&mut self.temp) {
            self.free_texture(t);
        }
        // Masks not drawn last frame are dropped; their textures go with them.
        let frame = self.frame;
        self.mask_images.retain(|_, (_, used)| frame - *used <= 1);
        self.evict_images();

        let t0 = Instant::now();
        let mut frame = match self.build(list, width, height, base_x, base_y, scale) {
            Err(BuildError::AtlasFull) => {
                self.atlas.reset();
                self.build(list, width, height, base_x, base_y, scale).map_err(|e| e.to_string())?
            }
            r => r.map_err(|e| e.to_string())?,
        };
        let build_ms = t0.elapsed().as_secs_f32() * 1000.0;
        self.ensure_target(width, height, wide, need_readback, frame.has_blur, frame.max_layers)?;

        let mut bytes = Vec::with_capacity(frame.instances.len() * INSTANCE_SIZE);
        for inst in &frame.instances {
            inst.write(&mut bytes);
        }
        let gpu = &self.gpu;
        Self::ensure_buffer(gpu, &mut self.instances, bytes.len().max(INSTANCE_SIZE), vk::BUFFER_USAGE_VERTEX_BUFFER)?;
        if !bytes.is_empty() {
            self.instances.write(0, &bytes);
        }
        if frame.rclips.is_empty() {
            frame.rclips.push([0.0; 4]);
            frame.rclips.push([0.0; 4]);
            frame.rclips.push([0.0; 4]);
        }
        let mut clip_bytes = Vec::with_capacity(frame.rclips.len() * 16);
        for c in &frame.rclips {
            for v in c {
                clip_bytes.extend_from_slice(&v.to_ne_bytes());
            }
        }
        Self::ensure_buffer(gpu, &mut self.clips, clip_bytes.len(), vk::BUFFER_USAGE_STORAGE_BUFFER)?;
        self.clips.write(0, &clip_bytes);
        if !frame.staging.is_empty() {
            Self::ensure_buffer(gpu, &mut self.staging, frame.staging.len(), vk::BUFFER_USAGE_TRANSFER_SRC)?;
            self.staging.write(0, &frame.staging);
        }
        if self.set0_buffer != self.clips.handle {
            self.write_set0();
            self.set0_buffer = self.clips.handle;
        }
        Ok((frame, build_ms))
    }

    /// Paints `list` (scrolled by `base_x/base_y` CSS px, scaled by `scale`) into a
    /// `width x height` RGBA8 image over `background`, writing straight-alpha pixels to
    /// `out` exactly like `Canvas::render_display_list_with_scale` after
    /// `Canvas::clear_with_color(background)`.
    #[allow(clippy::too_many_arguments)]
    pub fn render(&mut self, list: &DisplayList, width: u32, height: u32, base_x: f32, base_y: f32, scale: f32, background: Rgba, out: &mut [u8]) -> Result<FrameStats, String> {
        if width == 0 || height == 0 {
            return Ok(FrameStats::default());
        }
        assert_eq!(out.len(), width as usize * height as usize * 4, "output buffer size");
        if width > self.gpu.max_image_dimension || height > self.gpu.max_image_dimension {
            return Err(format!("{width}x{height} exceeds the GPU image limit"));
        }
        // Opaque backgrounds keep every pixel opaque, so 8 bits are exact; translucent
        // frames use a half-float target so un-premultiplying low alpha stays accurate.
        let (frame, build_ms) = self.prepare_frame(list, width, height, base_x, base_y, scale, background.a != 255, true)?;

        let t1 = Instant::now();
        // SAFETY: recording and submitting our own command buffer; all referenced
        // resources live until the fence wait below returns.
        unsafe { self.record_and_submit(&frame, width, height, background)? };
        let gpu_ms = t1.elapsed().as_secs_f32() * 1000.0;

        let t2 = Instant::now();
        let target = self.target.as_ref().expect("target");
        if target.wide {
            let mut raw = vec![0u8; out.len() * 2];
            target.readback.read(0, &mut raw);
            half_to_straight(&raw, out);
        } else {
            target.readback.read(0, out);
            unpremultiply(out);
        }
        Ok(FrameStats {
            instances: frame.instances.len(),
            draw_calls: frame.draw_calls,
            uploaded_bytes: frame.staging.len(),
            build_ms,
            gpu_ms,
            readback_ms: t2.elapsed().as_secs_f32() * 1000.0,
        })
    }

    /// Paints `list` onto the GPU and presents directly to the attached Vulkan swapchain
    /// without reading pixels back into CPU memory (`readback_ms == 0`).
    #[allow(clippy::too_many_arguments)]
    pub fn render_to_surface(&mut self, list: &DisplayList, width: u32, height: u32, surface_w: u32, surface_h: u32, base_x: f32, base_y: f32, scale: f32, background: Rgba) -> Result<FrameStats, String> {
        if width == 0 || height == 0 {
            return Ok(FrameStats::default());
        }
        if width > self.gpu.max_image_dimension || height > self.gpu.max_image_dimension {
            return Err(format!("{width}x{height} exceeds the GPU image limit"));
        }
        if self.surface.is_none() {
            return Err("no attached Vulkan surface".into());
        }
        let (frame, build_ms) = self.prepare_frame(list, width, height, base_x, base_y, scale, false, false)?;
        let t1 = Instant::now();
        let mut recreated = false;
        loop {
            let (swapchain, sc_w, sc_h, img_avail, render_done, images_len) = {
                let st = self.surface.as_ref().expect("surface");
                (st.swapchain, st.width, st.height, st.img_avail, st.render_done, st.images.len())
            };
            if !recreated && (sc_w != surface_w.max(1) || sc_h != surface_h.max(1)) {
                self.resize_surface(surface_w, surface_h)?;
                recreated = true;
                continue;
            }
            let wsi = self.gpu.wsi.as_ref().ok_or_else(|| "missing WSI".to_string())?;
            let mut img_idx = 0u32;
            // SAFETY: valid swapchain and unsignalled `img_avail` semaphore.
            let ar = unsafe { (wsi.dev.acquire_next_image_khr)(self.gpu.device, swapchain, 5_000_000_000, img_avail, 0, &mut img_idx) };
            if ar == vk::ERROR_OUT_OF_DATE_KHR && !recreated {
                self.resize_surface(surface_w, surface_h)?;
                recreated = true;
                continue;
            }
            if ar != vk::SUCCESS && ar != vk::SUBOPTIMAL_KHR {
                vk::check(ar, "vkAcquireNextImageKHR")?;
            }
            if (img_idx as usize) >= images_len {
                return Err("swapchain image index out of bounds".into());
            }
            let sc_image = self.surface.as_ref().expect("surface").images[img_idx as usize];
            // SAFETY: command buffer records target passes + blit to `sc_image`, synced via semaphores + fence.
            unsafe { self.record_render_and_blit(&frame, width, height, sc_w, sc_h, sc_image, background, img_avail, render_done)? };
            let wsi = self.gpu.wsi.as_ref().expect("wsi");
            let pi = vk::PresentInfoKHR {
                s_type: vk::st::PRESENT_INFO_KHR,
                wait_semaphore_count: 1,
                p_wait_semaphores: &render_done,
                swapchain_count: 1,
                p_swapchains: &swapchain,
                p_image_indices: &img_idx,
                ..Default::default()
            };
            // SAFETY: `render_done` was signalled by the queue submission above.
            let pr = unsafe { (wsi.dev.queue_present_khr)(self.gpu.queue, &pi) };
            if (pr == vk::ERROR_OUT_OF_DATE_KHR || pr == vk::SUBOPTIMAL_KHR) && !recreated {
                self.resize_surface(surface_w, surface_h)?;
                recreated = true;
                continue;
            }
            if pr != vk::SUCCESS && pr != vk::SUBOPTIMAL_KHR {
                vk::check(pr, "vkQueuePresentKHR")?;
            }
            break;
        }
        Ok(FrameStats {
            instances: frame.instances.len(),
            draw_calls: frame.draw_calls,
            uploaded_bytes: frame.staging.len(),
            build_ms,
            gpu_ms: t1.elapsed().as_secs_f32() * 1000.0,
            readback_ms: 0.0,
        })
    }

    fn write_set0(&self) {
        let glyphs = vk::DescriptorImageInfo { sampler: self.sampler, image_view: self.atlas.image.view, image_layout: vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        let ramps = vk::DescriptorImageInfo { sampler: self.sampler, image_view: self.ramps.view, image_layout: vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        let clips = vk::DescriptorBufferInfo { buffer: self.clips.handle, offset: 0, range: vk::WHOLE_SIZE };
        let writes = [
            vk::WriteDescriptorSet { s_type: vk::st::WRITE_DESCRIPTOR_SET, dst_set: self.set0, dst_binding: 0, descriptor_count: 1, descriptor_type: vk::DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, p_image_info: &glyphs, ..Default::default() },
            vk::WriteDescriptorSet { s_type: vk::st::WRITE_DESCRIPTOR_SET, dst_set: self.set0, dst_binding: 1, descriptor_count: 1, descriptor_type: vk::DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, p_image_info: &ramps, ..Default::default() },
            vk::WriteDescriptorSet { s_type: vk::st::WRITE_DESCRIPTOR_SET, dst_set: self.set0, dst_binding: 2, descriptor_count: 1, descriptor_type: vk::DESCRIPTOR_TYPE_STORAGE_BUFFER, p_buffer_info: &clips, ..Default::default() },
        ];
        // SAFETY: set0 is idle between frames.
        unsafe { (self.gpu.d.update_descriptor_sets)(self.gpu.device, writes.len() as u32, writes.as_ptr(), 0, null()) };
    }

    unsafe fn record_frame_steps(&self, frame: &Frame, width: u32, height: u32, background: Rgba) {
        let d = &self.gpu.d;
        let cmd = self.cmd;
        let target = self.target.as_ref().expect("target");
        let ps = &self.passes[target.wide as usize];
        let push = [2.0f32 / width as f32, 2.0 / height as f32];
        let full_viewport = vk::Viewport { x: 0.0, y: 0.0, width: width as f32, height: height as f32, min_depth: 0.0, max_depth: 1.0 };
        let full_scissor = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width, height } };
        let a = background.a as f32 / 255.0;
        let clear = vk::ClearValue { color: [background.r as f32 / 255.0 * a, background.g as f32 / 255.0 * a, background.b as f32 / 255.0 * a, a] };

        let bind_common = |pipe: Handle, scissor: vk::Rect2D| {
            // SAFETY: inside an active render pass in recording state.
            unsafe {
                (d.cmd_set_viewport)(cmd, 0, 1, &full_viewport);
                (d.cmd_set_scissor)(cmd, 0, 1, &scissor);
                (d.cmd_bind_pipeline)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, pipe);
                let offset = 0u64;
                (d.cmd_bind_vertex_buffers)(cmd, 0, 1, &self.instances.handle, &offset);
                (d.cmd_push_constants)(cmd, self.pipeline_layout, vk::SHADER_STAGE_VERTEX, 0, 8, push.as_ptr().cast());
                (d.cmd_bind_descriptor_sets)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, self.pipeline_layout, 0, 1, &self.set0, 0, null());
            }
        };

        // SAFETY: recording into our primary command buffer in the recording state.
        unsafe {
            for up in &frame.uploads {
                barrier(d, cmd, up.image, up.from_layout, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, vk::ACCESS_SHADER_READ, vk::ACCESS_TRANSFER_WRITE, vk::STAGE_FRAGMENT_SHADER | vk::STAGE_TOP_OF_PIPE, vk::STAGE_TRANSFER);
                (d.cmd_copy_buffer_to_image)(cmd, self.staging.handle, up.image, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, up.regions.len() as u32, up.regions.as_ptr());
                barrier(d, cmd, up.image, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, vk::ACCESS_TRANSFER_WRITE, vk::ACCESS_SHADER_READ, vk::STAGE_TRANSFER, vk::STAGE_FRAGMENT_SHADER);
            }

            let rpbi_clear = vk::RenderPassBeginInfo {
                s_type: vk::st::RENDER_PASS_BEGIN_INFO,
                render_pass: ps.clear_pass,
                framebuffer: target.framebuffer,
                render_area: full_scissor,
                clear_value_count: 1,
                p_clear_values: &clear,
                ..Default::default()
            };
            (d.cmd_begin_render_pass)(cmd, &rpbi_clear, vk::SUBPASS_CONTENTS_INLINE);
            let mut pass_open = true;
            let mut pass_is_clear = true;
            let mut pipe_bound = false;
            let mut bound_set1 = 0u64;
            let mut cur_layer: Option<u32> = None;
            let layer_clear = vk::ClearValue { color: [0.0; 4] };

            for step in &frame.steps {
                match *step {
                    FrameStep::Batch(b) => {
                        if !pass_open {
                            let fb = cur_layer.map(|i| target.layers[i as usize].framebuffer).unwrap_or(target.framebuffer);
                            let rpbi_load = vk::RenderPassBeginInfo {
                                s_type: vk::st::RENDER_PASS_BEGIN_INFO,
                                render_pass: ps.load_pass,
                                framebuffer: fb,
                                render_area: full_scissor,
                                ..Default::default()
                            };
                            (d.cmd_begin_render_pass)(cmd, &rpbi_load, vk::SUBPASS_CONTENTS_INLINE);
                            pass_open = true;
                            pass_is_clear = false;
                            pipe_bound = false;
                            bound_set1 = 0;
                        }
                        if !pipe_bound {
                            bind_common(if pass_is_clear { ps.clear_pipeline } else { ps.load_pipeline }, full_scissor);
                            pipe_bound = true;
                        }
                        let set = b.set.unwrap_or(self.dummy.set);
                        if set != bound_set1 {
                            (d.cmd_bind_descriptor_sets)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, self.pipeline_layout, 1, 1, &set, 0, null());
                            bound_set1 = set;
                        }
                        (d.cmd_draw)(cmd, 4, b.count, 0, b.first);
                    }
                    FrameStep::BeginLayer(id) => {
                        if pass_open {
                            (d.cmd_end_render_pass)(cmd);
                        }
                        let rpbi_layer = vk::RenderPassBeginInfo {
                            s_type: vk::st::RENDER_PASS_BEGIN_INFO,
                            render_pass: ps.clear_pass,
                            framebuffer: target.layers[id as usize].framebuffer,
                            render_area: full_scissor,
                            clear_value_count: 1,
                            p_clear_values: &layer_clear,
                            ..Default::default()
                        };
                        (d.cmd_begin_render_pass)(cmd, &rpbi_layer, vk::SUBPASS_CONTENTS_INLINE);
                        cur_layer = Some(id);
                        pass_open = true;
                        pass_is_clear = true;
                        pipe_bound = false;
                        bound_set1 = 0;
                    }
                    FrameStep::CompositeLayer { src_id, dst_id, inst } => {
                        if pass_open {
                            (d.cmd_end_render_pass)(cmd);
                        }
                        let src = &target.layers[src_id as usize];
                        barrier(d, cmd, src.image.handle, vk::IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, vk::ACCESS_COLOR_ATTACHMENT_WRITE, vk::ACCESS_SHADER_READ, vk::STAGE_COLOR_ATTACHMENT_OUTPUT, vk::STAGE_FRAGMENT_SHADER);
                        cur_layer = dst_id;
                        let dst_fb = dst_id.map(|i| target.layers[i as usize].framebuffer).unwrap_or(target.framebuffer);
                        let rpbi_load = vk::RenderPassBeginInfo {
                            s_type: vk::st::RENDER_PASS_BEGIN_INFO,
                            render_pass: ps.load_pass,
                            framebuffer: dst_fb,
                            render_area: full_scissor,
                            ..Default::default()
                        };
                        (d.cmd_begin_render_pass)(cmd, &rpbi_load, vk::SUBPASS_CONTENTS_INLINE);
                        bind_common(ps.load_pipeline, full_scissor);
                        (d.cmd_bind_descriptor_sets)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, self.pipeline_layout, 1, 1, &src.set, 0, null());
                        (d.cmd_draw)(cmd, 4, 1, 0, inst);
                        pass_open = true;
                        pass_is_clear = false;
                        pipe_bound = true;
                        bound_set1 = src.set;
                    }
                    FrameStep::Mask { inst, set } => {
                        // Always in a load pass on the layer being drawn, whose pipelines the
                        // mask pipeline shares.
                        if pass_open {
                            (d.cmd_end_render_pass)(cmd);
                        }
                        let fb = cur_layer.map(|i| target.layers[i as usize].framebuffer).unwrap_or(target.framebuffer);
                        let rpbi_load = vk::RenderPassBeginInfo {
                            s_type: vk::st::RENDER_PASS_BEGIN_INFO,
                            render_pass: ps.load_pass,
                            framebuffer: fb,
                            render_area: full_scissor,
                            ..Default::default()
                        };
                        (d.cmd_begin_render_pass)(cmd, &rpbi_load, vk::SUBPASS_CONTENTS_INLINE);
                        bind_common(ps.mask_pipeline, full_scissor);
                        (d.cmd_bind_descriptor_sets)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, self.pipeline_layout, 1, 1, &set, 0, null());
                        (d.cmd_draw)(cmd, 4, 1, 0, inst);
                        pass_open = true;
                        pass_is_clear = false;
                        // The next batch binds the ordinary pipeline again.
                        pipe_bound = false;
                        bound_set1 = set;
                    }
                    FrameStep::EndLayer(dst_id) => {
                        if pass_open {
                            (d.cmd_end_render_pass)(cmd);
                            pass_open = false;
                        }
                        cur_layer = dst_id;
                        pass_is_clear = false;
                        pipe_bound = false;
                        bound_set1 = 0;
                    }
                    FrameStep::Blur(blur) => {
                        if pass_open {
                            (d.cmd_end_render_pass)(cmd);
                            pass_open = false;
                        }
                        let bs = target.blur.as_ref().expect("blur scratch");
                        let active_img = cur_layer.map(|i| target.layers[i as usize].image.handle).unwrap_or(target.image.handle);
                        let active_fb = cur_layer.map(|i| target.layers[i as usize].framebuffer).unwrap_or(target.framebuffer);
                        let region_rect = vk::Rect2D {
                            offset: vk::Offset2D { x: blur.x0, y: blur.y0 },
                            extent: vk::Extent2D { width: blur.rw, height: blur.rh },
                        };
                        barrier(d, cmd, bs.src.handle, vk::IMAGE_LAYOUT_UNDEFINED, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 0, vk::ACCESS_TRANSFER_WRITE, vk::STAGE_TOP_OF_PIPE | vk::STAGE_FRAGMENT_SHADER, vk::STAGE_TRANSFER);
                        let copy_reg = vk::ImageCopy {
                            src_subresource: vk::ImageSubresourceLayers::color(),
                            src_offset: vk::Offset3D { x: blur.x0, y: blur.y0, z: 0 },
                            dst_subresource: vk::ImageSubresourceLayers::color(),
                            dst_offset: vk::Offset3D { x: blur.x0, y: blur.y0, z: 0 },
                            extent: vk::Extent3D { width: blur.rw, height: blur.rh, depth: 1 },
                        };
                        (d.cmd_copy_image)(cmd, active_img, vk::IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, bs.src.handle, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &copy_reg);
                        barrier(d, cmd, bs.src.handle, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, vk::ACCESS_TRANSFER_WRITE, vk::ACCESS_SHADER_READ, vk::STAGE_TRANSFER, vk::STAGE_FRAGMENT_SHADER);

                        for iter in 0..2 {
                            let rp_h = vk::RenderPassBeginInfo {
                                s_type: vk::st::RENDER_PASS_BEGIN_INFO,
                                render_pass: ps.blur_pass,
                                framebuffer: bs.tmp_fb,
                                render_area: region_rect,
                                ..Default::default()
                            };
                            (d.cmd_begin_render_pass)(cmd, &rp_h, vk::SUBPASS_CONTENTS_INLINE);
                            bind_common(ps.blur_pipeline, region_rect);
                            (d.cmd_bind_descriptor_sets)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, self.pipeline_layout, 1, 1, &bs.src_set, 0, null());
                            (d.cmd_draw)(cmd, 4, 1, 0, blur.inst_h);
                            (d.cmd_end_render_pass)(cmd);

                            if iter == 0 {
                                let rp_v = vk::RenderPassBeginInfo {
                                    s_type: vk::st::RENDER_PASS_BEGIN_INFO,
                                    render_pass: ps.blur_pass,
                                    framebuffer: bs.src_fb,
                                    render_area: region_rect,
                                    ..Default::default()
                                };
                                (d.cmd_begin_render_pass)(cmd, &rp_v, vk::SUBPASS_CONTENTS_INLINE);
                                bind_common(ps.blur_pipeline, region_rect);
                                (d.cmd_bind_descriptor_sets)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, self.pipeline_layout, 1, 1, &bs.tmp_set, 0, null());
                                (d.cmd_draw)(cmd, 4, 1, 0, blur.inst_v_mid);
                                (d.cmd_end_render_pass)(cmd);
                            } else {
                                let rp_v = vk::RenderPassBeginInfo {
                                    s_type: vk::st::RENDER_PASS_BEGIN_INFO,
                                    render_pass: ps.load_pass,
                                    framebuffer: active_fb,
                                    render_area: region_rect,
                                    ..Default::default()
                                };
                                (d.cmd_begin_render_pass)(cmd, &rp_v, vk::SUBPASS_CONTENTS_INLINE);
                                bind_common(ps.load_blur_pipeline, region_rect);
                                (d.cmd_bind_descriptor_sets)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, self.pipeline_layout, 1, 1, &bs.tmp_set, 0, null());
                                (d.cmd_draw)(cmd, 4, 1, 0, blur.inst_v_final);
                                (d.cmd_end_render_pass)(cmd);
                            }
                        }
                    }
                }
            }
            if pass_open {
                (d.cmd_end_render_pass)(cmd);
            }
        }
    }

    unsafe fn record_and_submit(&self, frame: &Frame, width: u32, height: u32, background: Rgba) -> Result<(), String> {
        let d = &self.gpu.d;
        let cmd = self.cmd;
        let target = self.target.as_ref().expect("target");
        // SAFETY: see `render`.
        unsafe {
            self.begin()?;
            self.record_frame_steps(frame, width, height, background);
            let region = vk::BufferImageCopy { image_subresource: vk::ImageSubresourceLayers::color(), image_extent: vk::Extent3D { width, height, depth: 1 }, ..Default::default() };
            (d.cmd_copy_image_to_buffer)(cmd, target.image.handle, vk::IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, target.readback.handle, 1, &region);
            let mb = vk::MemoryBarrier { s_type: vk::st::MEMORY_BARRIER, src_access_mask: vk::ACCESS_TRANSFER_WRITE, dst_access_mask: vk::ACCESS_HOST_READ, ..Default::default() };
            (d.cmd_pipeline_barrier)(cmd, vk::STAGE_TRANSFER, vk::STAGE_HOST, 0, 1, &mb, 0, null(), 0, null());
            self.submit_and_wait()
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn record_render_and_blit(&self, frame: &Frame, width: u32, height: u32, surface_w: u32, surface_h: u32, sc_image: Handle, background: Rgba, wait_sem: Handle, signal_sem: Handle) -> Result<(), String> {
        let d = &self.gpu.d;
        let cmd = self.cmd;
        let target = self.target.as_ref().expect("target");
        // SAFETY: see `render_to_surface`.
        unsafe {
            self.begin()?;
            self.record_frame_steps(frame, width, height, background);
            barrier(d, cmd, sc_image, vk::IMAGE_LAYOUT_UNDEFINED, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 0, vk::ACCESS_TRANSFER_WRITE, vk::STAGE_TOP_OF_PIPE, vk::STAGE_TRANSFER);
            let blit = vk::ImageBlit {
                src_subresource: vk::ImageSubresourceLayers::color(),
                src_offsets: [vk::Offset3D::default(), vk::Offset3D { x: width as i32, y: height as i32, z: 1 }],
                dst_subresource: vk::ImageSubresourceLayers::color(),
                dst_offsets: [vk::Offset3D::default(), vk::Offset3D { x: surface_w as i32, y: surface_h as i32, z: 1 }],
            };
            (d.cmd_blit_image)(cmd, target.image.handle, vk::IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, sc_image, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &blit, vk::FILTER_LINEAR);
            barrier(d, cmd, sc_image, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, vk::IMAGE_LAYOUT_PRESENT_SRC_KHR, vk::ACCESS_TRANSFER_WRITE, 0, vk::STAGE_TRANSFER, vk::STAGE_BOTTOM_OF_PIPE);
            vk::check((d.end_command_buffer)(cmd), "vkEndCommandBuffer")?;
            let wait_stage = vk::STAGE_TRANSFER;
            let si = vk::SubmitInfo {
                s_type: vk::st::SUBMIT_INFO,
                wait_semaphore_count: 1,
                p_wait_semaphores: &wait_sem,
                p_wait_dst_stage_mask: &wait_stage,
                command_buffer_count: 1,
                p_command_buffers: &self.cmd,
                signal_semaphore_count: 1,
                p_signal_semaphores: &signal_sem,
                ..Default::default()
            };
            vk::check((d.queue_submit)(self.gpu.queue, 1, &si, self.fence), "vkQueueSubmit")?;
            let r = (d.wait_for_fences)(self.gpu.device, 1, &self.fence, 1, 10_000_000_000);
            vk::check((d.reset_fences)(self.gpu.device, 1, &self.fence), "vkResetFences")?;
            vk::check(r, "vkWaitForFences")
        }
    }

    fn evict_images(&mut self) {
        let frame = self.frame;
        let mut total: usize = self.images.values().map(|t| t.bytes).sum();
        let mut keys: Vec<(u64, usize)> = self.images.iter().map(|(k, t)| (t.last_used, *k)).collect();
        keys.sort_unstable();
        for (last, key) in keys {
            // An image only this cache still holds can never be drawn again (textures are
            // keyed by the image's address): free it now. Whole-frame images uploaded each
            // scroll frame would otherwise pile up to the budget, 10 MB at a time.
            let orphaned = last < frame
                && self.images.get(&key).and_then(|t| t.keep.as_ref()).is_some_and(|k| Arc::strong_count(k) == 1);
            if (orphaned || frame - last > IMAGE_IDLE_FRAMES || total > IMAGE_BUDGET_BYTES)
                && let Some(t) = self.images.remove(&key) {
                    total -= t.bytes;
                    self.free_texture(t);
                }
        }
    }

    fn build(&mut self, list: &DisplayList, width: u32, height: u32, base_x: f32, base_y: f32, scale: f32) -> Result<Frame, BuildError> {
        let mut b = Builder {
            r: self,
            f: Frame::default(),
            clips: ClipState::new(width, height),
            ramp_rows: HashMap::new(),
            ramp_data: Vec::new(),
            atlas_regions: Vec::new(),
            new_images: Vec::new(),
            width,
        };
        match b.walk(list, base_x, base_y, scale) {
            Ok(()) => b.finish(),
            Err(e) => {
                // Nothing recorded by this attempt reaches the GPU: forget the glyphs and
                // images it added so a later frame re-uploads them.
                let created = std::mem::take(&mut b.new_images);
                drop(b);
                self.atlas.reset();
                for key in created {
                    if let Some(t) = self.images.remove(&key) {
                        self.free_texture(t);
                    }
                }
                Err(e)
            }
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.clear_surface();
        self.gpu.wait_idle();
        for t in std::mem::take(&mut self.temp) {
            self.free_texture(t);
        }
        for (_, t) in std::mem::take(&mut self.images) {
            self.free_texture(t);
        }
        self.destroy_target();
        let g = &self.gpu;
        g.destroy_image(&mut self.atlas.image);
        g.destroy_image(&mut self.ramps);
        g.destroy_image(&mut self.dummy.image);
        g.destroy_buffer(&mut self.instances);
        g.destroy_buffer(&mut self.clips);
        g.destroy_buffer(&mut self.staging);
        let (dev, d) = (g.device, &g.d);
        // SAFETY: device idle; every object below was created by this renderer.
        unsafe {
            (d.destroy_fence)(dev, self.fence, null());
            (d.destroy_command_pool)(dev, self.cmd_pool, null());
            (d.destroy_descriptor_pool)(dev, self.pool0, null());
            (d.destroy_descriptor_pool)(dev, self.pool1, null());
            (d.destroy_sampler)(dev, self.sampler, null());
            for ps in &self.passes {
                (d.destroy_pipeline)(dev, ps.clear_pipeline, null());
                (d.destroy_pipeline)(dev, ps.load_pipeline, null());
                (d.destroy_pipeline)(dev, ps.load_blur_pipeline, null());
                (d.destroy_pipeline)(dev, ps.mask_pipeline, null());
                (d.destroy_pipeline)(dev, ps.blur_pipeline, null());
                (d.destroy_render_pass)(dev, ps.clear_pass, null());
                (d.destroy_render_pass)(dev, ps.load_pass, null());
                (d.destroy_render_pass)(dev, ps.blur_pass, null());
            }
            (d.destroy_pipeline_layout)(dev, self.pipeline_layout, null());
            (d.destroy_descriptor_set_layout)(dev, self.set_layout0, null());
            (d.destroy_descriptor_set_layout)(dev, self.set_layout1, null());
        }
    }
}


/// A render pass for one target format plus the pipeline built against it.
///
/// # Safety
/// `layout`, `vs` and `fs` must be live objects of `gpu`'s device.
unsafe fn create_pass(gpu: &Gpu, format: u32, pipeline_layout: Handle, vs: Handle, fs: Handle) -> Result<PassSet, String> {
    let dev = gpu.device;
    let d = &gpu.d;
    let h = |r: vk::VkResult, what: &str, out: Handle| -> Result<Handle, String> { vk::check(r, what).map(|_| out) };
    // SAFETY: create-info structs are fully initialised and outlive each call.
    unsafe {
        let mk_rp = |load_op: u32, initial_layout: u32, final_layout: u32, dst_stage: u32, dst_access: u32| -> Result<Handle, String> {
            let attachment = vk::AttachmentDescription {
                format,
                samples: vk::SAMPLE_COUNT_1,
                load_op,
                store_op: vk::ATTACHMENT_STORE_OP_STORE,
                stencil_load_op: vk::ATTACHMENT_LOAD_OP_DONT_CARE,
                stencil_store_op: vk::ATTACHMENT_STORE_OP_DONT_CARE,
                initial_layout,
                final_layout,
                ..Default::default()
            };
            let color_ref = vk::AttachmentReference { attachment: 0, layout: vk::IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
            let subpass = vk::SubpassDescription {
                pipeline_bind_point: vk::PIPELINE_BIND_POINT_GRAPHICS,
                color_attachment_count: 1,
                p_color_attachments: &color_ref,
                ..Default::default()
            };
            let deps = [
                vk::SubpassDependency {
                    src_subpass: vk::SUBPASS_EXTERNAL,
                    dst_subpass: 0,
                    src_stage_mask: vk::STAGE_TRANSFER | vk::STAGE_COLOR_ATTACHMENT_OUTPUT | vk::STAGE_FRAGMENT_SHADER,
                    dst_stage_mask: vk::STAGE_COLOR_ATTACHMENT_OUTPUT,
                    src_access_mask: vk::ACCESS_TRANSFER_READ | vk::ACCESS_COLOR_ATTACHMENT_WRITE | vk::ACCESS_SHADER_READ,
                    dst_access_mask: vk::ACCESS_COLOR_ATTACHMENT_WRITE | vk::ACCESS_COLOR_ATTACHMENT_READ,
                    dependency_flags: 0,
                },
                vk::SubpassDependency {
                    src_subpass: 0,
                    dst_subpass: vk::SUBPASS_EXTERNAL,
                    src_stage_mask: vk::STAGE_COLOR_ATTACHMENT_OUTPUT,
                    dst_stage_mask: dst_stage,
                    src_access_mask: vk::ACCESS_COLOR_ATTACHMENT_WRITE,
                    dst_access_mask: dst_access,
                    dependency_flags: 0,
                },
            ];
            let rpci = vk::RenderPassCreateInfo {
                s_type: vk::st::RENDER_PASS_CREATE_INFO,
                attachment_count: 1,
                p_attachments: &attachment,
                subpass_count: 1,
                p_subpasses: &subpass,
                dependency_count: deps.len() as u32,
                p_dependencies: deps.as_ptr(),
                ..Default::default()
            };
            let mut rp = 0;
            h((d.create_render_pass)(dev, &rpci, null(), &mut rp), "vkCreateRenderPass", 0)?;
            Ok(rp)
        };

        let clear_pass = mk_rp(vk::ATTACHMENT_LOAD_OP_CLEAR, vk::IMAGE_LAYOUT_UNDEFINED, vk::IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, vk::STAGE_TRANSFER, vk::ACCESS_TRANSFER_READ)?;
        let load_pass = mk_rp(vk::ATTACHMENT_LOAD_OP_LOAD, vk::IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, vk::IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, vk::STAGE_TRANSFER | vk::STAGE_COLOR_ATTACHMENT_OUTPUT, vk::ACCESS_TRANSFER_READ | vk::ACCESS_COLOR_ATTACHMENT_READ | vk::ACCESS_COLOR_ATTACHMENT_WRITE)?;
        let blur_pass = mk_rp(vk::ATTACHMENT_LOAD_OP_DONT_CARE, vk::IMAGE_LAYOUT_UNDEFINED, vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, vk::STAGE_FRAGMENT_SHADER, vk::ACCESS_SHADER_READ)?;

        let stages = [
            vk::PipelineShaderStageCreateInfo { s_type: vk::st::PIPELINE_SHADER_STAGE_CREATE_INFO, stage: vk::SHADER_STAGE_VERTEX, module: vs, p_name: c"main".as_ptr(), ..Default::default() },
            vk::PipelineShaderStageCreateInfo { s_type: vk::st::PIPELINE_SHADER_STAGE_CREATE_INFO, stage: vk::SHADER_STAGE_FRAGMENT, module: fs, p_name: c"main".as_ptr(), ..Default::default() },
        ];
        let binding = vk::VertexInputBindingDescription { binding: 0, stride: INSTANCE_SIZE as u32, input_rate: vk::VERTEX_INPUT_RATE_INSTANCE };
        let attrs: Vec<vk::VertexInputAttributeDescription> = (0..8)
            .map(|i| vk::VertexInputAttributeDescription {
                location: i,
                binding: 0,
                format: if i == 7 { vk::FORMAT_R32G32B32A32_UINT } else { vk::FORMAT_R32G32B32A32_SFLOAT },
                offset: i * 16,
            })
            .collect();
        let vi = vk::PipelineVertexInputStateCreateInfo {
            s_type: vk::st::PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
            vertex_binding_description_count: 1,
            p_vertex_binding_descriptions: &binding,
            vertex_attribute_description_count: attrs.len() as u32,
            p_vertex_attribute_descriptions: attrs.as_ptr(),
            ..Default::default()
        };
        let ia = vk::PipelineInputAssemblyStateCreateInfo { s_type: vk::st::PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, topology: vk::PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP, ..Default::default() };
        let vp = vk::PipelineViewportStateCreateInfo { s_type: vk::st::PIPELINE_VIEWPORT_STATE_CREATE_INFO, viewport_count: 1, scissor_count: 1, ..Default::default() };
        let rs = vk::PipelineRasterizationStateCreateInfo {
            s_type: vk::st::PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
            polygon_mode: vk::POLYGON_MODE_FILL,
            cull_mode: vk::CULL_MODE_NONE,
            front_face: vk::FRONT_FACE_COUNTER_CLOCKWISE,
            line_width: 1.0,
            ..Default::default()
        };
        let ms = vk::PipelineMultisampleStateCreateInfo { s_type: vk::st::PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, rasterization_samples: vk::SAMPLE_COUNT_1, ..Default::default() };
        let dyn_states = [vk::DYNAMIC_STATE_VIEWPORT, vk::DYNAMIC_STATE_SCISSOR];
        let ds = vk::PipelineDynamicStateCreateInfo { s_type: vk::st::PIPELINE_DYNAMIC_STATE_CREATE_INFO, dynamic_state_count: 2, p_dynamic_states: dyn_states.as_ptr(), ..Default::default() };

        let mk_pipe_with = |rp: Handle, blend_enable: u32, write_mask: vk::Flags, multiply: bool| -> Result<Handle, String> {
            // Source-over for premultiplied colour, or (masks) dst * src.a.
            let (src_f, dst_f) = if multiply {
                (vk::BLEND_FACTOR_ZERO, vk::BLEND_FACTOR_SRC_ALPHA)
            } else {
                (vk::BLEND_FACTOR_ONE, vk::BLEND_FACTOR_ONE_MINUS_SRC_ALPHA)
            };
            let blend = vk::PipelineColorBlendAttachmentState {
                blend_enable,
                src_color_blend_factor: src_f,
                dst_color_blend_factor: dst_f,
                color_blend_op: vk::BLEND_OP_ADD,
                src_alpha_blend_factor: src_f,
                dst_alpha_blend_factor: dst_f,
                alpha_blend_op: vk::BLEND_OP_ADD,
                color_write_mask: write_mask,
            };
            let cb = vk::PipelineColorBlendStateCreateInfo { s_type: vk::st::PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, attachment_count: 1, p_attachments: &blend, ..Default::default() };
            let gpci = vk::GraphicsPipelineCreateInfo {
                s_type: vk::st::GRAPHICS_PIPELINE_CREATE_INFO,
                stage_count: 2,
                p_stages: stages.as_ptr(),
                p_vertex_input_state: &vi,
                p_input_assembly_state: &ia,
                p_viewport_state: &vp,
                p_rasterization_state: &rs,
                p_multisample_state: &ms,
                p_color_blend_state: &cb,
                p_dynamic_state: &ds,
                layout: pipeline_layout,
                render_pass: rp,
                base_pipeline_index: -1,
                ..Default::default()
            };
            let mut pipeline = 0;
            vk::check((d.create_graphics_pipelines)(dev, 0, 1, &gpci, null(), &mut pipeline), "vkCreateGraphicsPipelines")?;
            Ok(pipeline)
        };

        let mk_pipe = |rp: Handle, blend_enable: u32, write_mask: vk::Flags| mk_pipe_with(rp, blend_enable, write_mask, false);
        let clear_pipeline = mk_pipe(clear_pass, 1, vk::COLOR_COMPONENT_RGBA)?;
        let mask_pipeline = mk_pipe_with(load_pass, 1, vk::COLOR_COMPONENT_RGBA, true)?;
        let load_pipeline = mk_pipe(load_pass, 1, vk::COLOR_COMPONENT_RGBA)?;
        let load_blur_pipeline = mk_pipe(load_pass, 0, vk::COLOR_COMPONENT_RGB)?;
        let blur_pipeline = mk_pipe(blur_pass, 0, vk::COLOR_COMPONENT_RGBA)?;
        Ok(PassSet {
            clear_pass,
            clear_pipeline,
            load_pass,
            load_pipeline,
            load_blur_pipeline,
            mask_pipeline,
            blur_pass,
            blur_pipeline,
        })
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn barrier(d: &vk::DeviceFns, cmd: vk::CommandBuffer, image: Handle, old: u32, new: u32, src_access: vk::Flags, dst_access: vk::Flags, src_stage: vk::Flags, dst_stage: vk::Flags) {
    let b = vk::ImageMemoryBarrier {
        s_type: vk::st::IMAGE_MEMORY_BARRIER,
        src_access_mask: src_access,
        dst_access_mask: dst_access,
        old_layout: old,
        new_layout: new,
        src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
        dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
        image,
        subresource_range: vk::ImageSubresourceRange::color(),
        ..Default::default()
    };
    // SAFETY: recording into a command buffer in the recording state.
    unsafe { (d.cmd_pipeline_barrier)(cmd, src_stage, dst_stage, 0, 0, null(), 0, null(), 1, &b) };
}

/// IEEE half → f32 (exact; no hardware support needed).
fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((bits >> 10) & 0x1f) as i32;
    let man = (bits & 0x3ff) as f32;
    sign * match exp {
        0 => man * (1.0 / 16_777_216.0),
        31 => f32::INFINITY,
        e => (1.0 + man / 1024.0) * f32::powi(2.0, e - 15),
    }
}

/// Premultiplied RGBA16F → straight RGBA8.
fn half_to_straight(raw: &[u8], out: &mut [u8]) {
    for (src, dst) in raw.as_chunks::<8>().0.iter().zip(out.as_chunks_mut::<4>().0) {
        let ch = |i: usize| half(u16::from_le_bytes([src[i * 2], src[i * 2 + 1]])).clamp(0.0, 1.0);
        let a = ch(3);
        let a8 = (a * 255.0).round() as u8;
        dst[3] = a8;
        if a8 == 0 {
            dst[..3].fill(0);
            continue;
        }
        for (c, d) in dst[..3].iter_mut().enumerate() {
            *d = ((ch(c) / a).min(1.0) * 255.0).round() as u8;
        }
    }
}

/// Premultiplied → straight alpha, in place.
fn unpremultiply(px: &mut [u8]) {
    for c in px.as_chunks_mut::<4>().0 {
        let a = c[3] as u32;
        if a == 255 {
            continue;
        }
        if a == 0 {
            c[0] = 0;
            c[1] = 0;
            c[2] = 0;
            continue;
        }
        for v in &mut c[..3] {
            *v = ((*v as u32 * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

// ---------------------------------------------------------------------- frame building

#[derive(Default)]
struct Frame {
    instances: Vec<Instance>,
    rclips: Vec<[f32; 4]>,
    steps: Vec<FrameStep>,
    draw_calls: usize,
    has_blur: bool,
    max_layers: usize,
    staging: Vec<u8>,
    uploads: Vec<Upload>,
}

struct ActiveLayer {
    id: u32,
    layer: Layer,
    saved_clips: ClipState,
    off: (f32, f32),
}

#[derive(Debug)]
enum BuildError {
    AtlasFull,
    Gpu(String),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildError::AtlasFull => write!(f, "glyph atlas full"),
            BuildError::Gpu(e) => write!(f, "{e}"),
        }
    }
}

impl From<String> for BuildError {
    fn from(e: String) -> Self {
        BuildError::Gpu(e)
    }
}

/// Mirror of the canvas clip stacks (integer rect clips + rounded clips).
struct ClipState {
    w: u32,
    h: u32,
    rects: Vec<(u32, u32, u32, u32)>,
    rounded: Vec<Option<([f32; 4], nirvana_core::Radii)>>,
    segment: Option<(u32, u32)>,
}

impl ClipState {
    fn new(w: u32, h: u32) -> Self {
        Self { w, h, rects: Vec::new(), rounded: Vec::new(), segment: None }
    }

    fn active(&self) -> (u32, u32, u32, u32) {
        self.rects.last().copied().unwrap_or((0, 0, self.w, self.h))
    }

    /// `Canvas::push_clip`.
    fn push(&mut self, rect: Rect) {
        let (w, h) = (self.w as i64, self.h as i64);
        let x0 = (rect.x().floor() as i64).clamp(0, w) as u32;
        let y0 = (rect.y().floor() as i64).clamp(0, h) as u32;
        let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(0, w) as u32;
        let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(0, h) as u32;
        let (cx0, cy0, cx1, cy1) = match self.rects.last() {
            Some(&(px0, py0, px1, py1)) => (x0.max(px0), y0.max(py0), x1.min(px1), y1.min(py1)),
            None => (x0, y0, x1, y1),
        };
        self.rects.push(if cx0 >= cx1 || cy0 >= cy1 { (0, 0, 0, 0) } else { (cx0, cy0, cx1, cy1) });
        self.rounded.push(None);
    }

    /// `Canvas::push_rounded_clip` with `effects::RoundedClip::new`.
    fn push_rounded(&mut self, rect: Rect, radius: nirvana_core::Radii) {
        self.push(rect);
        let r = radius.fit_uniform(rect.width(), rect.height());
        if let Some(slot) = self.rounded.last_mut() {
            *slot = Some(([rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()], r));
        }
        self.segment = None;
    }

    fn pop(&mut self) {
        self.rects.pop();
        if self.rounded.pop().flatten().is_some() {
            self.segment = None;
        }
    }

    /// (start, count) of the active rounded clips in the frame's clip buffer.
    fn segment(&mut self, out: &mut Vec<[f32; 4]>) -> (u32, u32) {
        if let Some(s) = self.segment {
            return s;
        }
        let start = (out.len() / CLIP_STRIDE) as u32;
        let mut count = 0;
        for (r, rad) in self.rounded.iter().flatten() {
            push_clip(out, *r, rad);
            count += 1;
        }
        let s = if count == 0 { (0, 0) } else { (start, count) };
        self.segment = Some(s);
        s
    }
}

/// Appends one rounded clip (box and radii) to the clip buffer.
fn push_clip(out: &mut Vec<[f32; 4]>, rect: [f32; 4], radii: &nirvana_core::Radii) {
    let (a, b) = radii_lanes(radii);
    out.push(rect);
    out.push(a);
    out.push(b);
}

/// Whether a backdrop filter is one the GPU draws: blurs only, at full opacity.
fn backdrop_is_blur(filters: &[FilterOp], opacity: f32) -> bool {
    opacity >= 0.999 && filters.iter().all(|f| matches!(f, FilterOp::Blur(_)))
}

/// The device-pixel area (x0, y0, x1, y1), within the canvas, where a mask's layers can
/// paint: the union of their commands' rectangles, or the whole canvas when a layer
/// holds anything else (text, transforms, nested layers).
fn mask_paint_area(mask: &nirvana_gfx::display_list::LayerMask, off: (f32, f32), s: f32, cw: u32, ch: u32) -> (i64, i64, i64, i64) {
    let whole = (0, 0, cw as i64, ch as i64);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for paint in &mask.layers {
        for cmd in &paint.list.commands {
            let r = match cmd {
                DisplayCommand::DrawImage { rect, .. }
                | DisplayCommand::Gradient { rect, .. }
                | DisplayCommand::TiledGradient { rect, .. }
                | DisplayCommand::SolidColor { rect, .. }
                | DisplayCommand::RoundedRect { rect, .. } => rect,
                DisplayCommand::PushClip { .. } | DisplayCommand::PushRoundedClip { .. } | DisplayCommand::PopClip | DisplayCommand::HitBox { .. } => continue,
                _ => return whole,
            };
            x0 = x0.min(r.x());
            y0 = y0.min(r.y());
            x1 = x1.max(r.x() + r.width());
            y1 = y1.max(r.y() + r.height());
        }
    }
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) || x1 <= x0 || y1 <= y0 {
        return (0, 0, 0, 0);
    }
    let dx0 = (((x0 + off.0) * s).floor() as i64 - 1).clamp(0, cw as i64);
    let dy0 = (((y0 + off.1) * s).floor() as i64 - 1).clamp(0, ch as i64);
    let dx1 = (((x1 + off.0) * s).ceil() as i64 + 1).clamp(dx0, cw as i64);
    let dy1 = (((y1 + off.1) * s).ceil() as i64 + 1).clamp(dy0, ch as i64);
    (dx0, dy0, dx1, dy1)
}

struct Builder<'a> {
    r: &'a mut Renderer,
    f: Frame,
    clips: ClipState,
    ramp_rows: HashMap<Vec<u8>, u32>,
    ramp_data: Vec<u8>,
    atlas_regions: Vec<vk::BufferImageCopy>,
    new_images: Vec<usize>,
    width: u32,
}

fn col(c: Rgba) -> [f32; 4] {
    [c.r as f32, c.g as f32, c.b as f32, c.a as f32]
}

fn align4(v: &mut Vec<u8>) {
    while !v.len().is_multiple_of(4) {
        v.push(0);
    }
}

impl Builder<'_> {
    /// Pixel bounds `[floor(x0), ceil(x1))` clamped to the active clip (`Canvas` rule).
    fn snap(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Option<[f32; 4]> {
        let (cx0, cy0, cx1, cy1) = self.clips.active();
        let qx0 = (x0.floor() as i64).clamp(cx0 as i64, cx1 as i64);
        let qy0 = (y0.floor() as i64).clamp(cy0 as i64, cy1 as i64);
        let qx1 = (x1.ceil() as i64).clamp(cx0 as i64, cx1 as i64);
        let qy1 = (y1.ceil() as i64).clamp(cy0 as i64, cy1 as i64);
        if qx0 >= qx1 || qy0 >= qy1 {
            return None;
        }
        Some([qx0 as f32, qy0 as f32, qx1 as f32, qy1 as f32])
    }

    #[allow(clippy::too_many_arguments)]
    fn push(&mut self, quad: [f32; 4], color: [f32; 4], kind: u32, p0: [f32; 4], p1: [f32; 4], flags: u32, set: Option<Handle>) {
        let (start, count) = self.clips.segment(&mut self.f.rclips);
        let index = self.f.instances.len() as u32;
        self.f.instances.push(Instance { quad, color, p0, p1, info: [kind, start, count, flags], ..Default::default() });
        match self.f.steps.last_mut() {
            Some(FrameStep::Batch(b)) if set.is_none() || b.set.is_none() || b.set == set => {
                b.count += 1;
                if set.is_some() {
                    b.set = set;
                }
            }
            _ => {
                self.f.steps.push(FrameStep::Batch(Batch { first: index, count: 1, set }));
                self.f.draw_calls += 1;
            }
        }
    }

    /// `Canvas::draw_box_shadow`: the same blurred-rounded-rect formula per fragment.
    #[allow(clippy::too_many_arguments)]
    fn box_shadow(&mut self, rect: Rect, radius: nirvana_core::Radii, ox: f32, oy: f32, blur: f32, spread: f32, color: Rgba, inset: bool) {
        if color.a == 0 {
            return;
        }
        let Some(g) = nirvana_gfx::shadow::shadow_geometry(rect, radius, ox, oy, blur, spread, inset) else { return };
        let (bx0, by0, bx1, by1) = g.bounds;
        let Some(q) = self.snap(bx0, by0, bx1, by1) else { return };
        let sh = g.shape;
        let n = if g.solid { 0 } else { sh.slices() };
        // A sharp shape keeps its own radii per corner; they go in the clip buffer, in
        // a slot of their own whose index rides in the flags.
        let slot = if sh.is_sharp() {
            let k = (self.f.rclips.len() / CLIP_STRIDE) as u32;
            push_clip(&mut self.f.rclips, [sh.x0, sh.y0, sh.x1, sh.y1], &sh.radii);
            k
        } else {
            0
        };
        let flags = inset as u32 | (g.solid as u32) << 1 | slot << 2;
        self.push(q, col(color), SHADOW, [sh.x0, sh.y0, sh.x1, sh.y1], [sh.radius, sh.sigma, g.clip.4, n as f32], flags, None);
        let (a, b) = radii_lanes(&g.clip_radii);
        if let Some(i) = self.f.instances.last_mut() {
            i.p2 = [g.clip.0, g.clip.1, g.clip.2, g.clip.3];
            i.p3 = a;
            i.p4 = b;
        }
    }

    fn backdrop_blur(&mut self, rect: Rect, radius: nirvana_core::Radii, blur_px: f32) {
        let rad = (blur_px.round() as i32).clamp(1, 24);
        let (w, h) = (self.clips.w as i64, self.clips.h as i64);
        let x0 = (rect.x().floor() as i64).clamp(0, w) as i32;
        let y0 = (rect.y().floor() as i64).clamp(0, h) as i32;
        let x1 = ((rect.x() + rect.width()).ceil() as i64).clamp(0, w) as i32;
        let y1 = ((rect.y() + rect.height()).ceil() as i64).clamp(0, h) as i32;
        if x1 <= x0 + 1 || y1 <= y0 + 1 {
            return;
        }
        let quad = [x0 as f32, y0 as f32, x1 as f32, y1 as f32];
        let p0 = [x0 as f32, y0 as f32, (x1 - 1) as f32, (y1 - 1) as f32];
        let p1 = [rad as f32, 0.0, 0.0, 0.0];
        let r = radius.fit_uniform(rect.width(), rect.height());
        let (clip_start, clip_count) = if r.max_radius() > 0.5 {
            let start = (self.f.rclips.len() / CLIP_STRIDE) as u32;
            push_clip(&mut self.f.rclips, [rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()], &r);
            (start, 1)
        } else {
            (0, 0)
        };
        let inst_h = self.f.instances.len() as u32;
        self.f.instances.push(Instance { quad, color: [0.0; 4], p0, p1, info: [BLUR_H, 0, 0, 0], ..Default::default() });
        let inst_v_mid = self.f.instances.len() as u32;
        self.f.instances.push(Instance { quad, color: [0.0; 4], p0, p1, info: [BLUR_V, 0, 0, 0], ..Default::default() });
        let inst_v_final = self.f.instances.len() as u32;
        self.f.instances.push(Instance { quad, color: [0.0; 4], p0, p1, info: [BLUR_V, clip_start, clip_count, 0], ..Default::default() });
        self.f.has_blur = true;
        self.f.draw_calls += 4;
        self.f.steps.push(FrameStep::Blur(BlurCmd {
            x0,
            y0,
            rw: (x1 - x0) as u32,
            rh: (y1 - y0) as u32,
            inst_h,
            inst_v_mid,
            inst_v_final,
        }));
    }

    // ---- primitives (each mirrors the Canvas method of the same name)

    fn fill_rect(&mut self, rect: Rect, color: Rgba) {
        if color.a == 0 || !rect.width().is_finite() || !rect.height().is_finite() || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        if let Some(q) = self.snap(rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()) {
            self.push(q, col(color), SOLID, [0.0; 4], [0.0; 4], 0, None);
        }
    }

    fn draw_borders(&mut self, rect: Rect, widths: EdgeSizes, color: Rgba) {
        if color.a == 0 {
            return;
        }
        let (rx, ry, rw, rh) = (rect.x(), rect.y(), rect.width(), rect.height());
        if widths.top > 0.0 {
            self.fill_rect(Rect::new(rx, ry, rw, widths.top), color);
        }
        if widths.bottom > 0.0 {
            self.fill_rect(Rect::new(rx, ry + rh - widths.bottom, rw, widths.bottom), color);
        }
        let v_height = (rh - widths.top - widths.bottom).max(0.0);
        if widths.left > 0.0 && v_height > 0.0 {
            self.fill_rect(Rect::new(rx, ry + widths.top, widths.left, v_height), color);
        }
        if widths.right > 0.0 && v_height > 0.0 {
            self.fill_rect(Rect::new(rx + rw - widths.right, ry + widths.top, widths.right, v_height), color);
        }
    }

    /// `Canvas::fill_rounded_rect`: the middle rows are a plain span; the rows of the
    /// corner bands are cut by each corner's own curve.
    fn fill_rounded_rect(&mut self, rect: Rect, radius: nirvana_core::Radii, color: Rgba) {
        if color.a == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let radii = radius.fit_uniform(rect.width(), rect.height());
        if radii.max_radius() <= 0.5 {
            self.fill_rect(rect, color);
            return;
        }
        let Some(q) = self.snap(rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()) else { return };
        let [tl, tr, br, bl] = radii.0;
        let (x0, y0, x1, y1) = (q[0] as i64, q[1] as i64, q[2] as i64, q[3] as i64);
        let band_top = rect.y() + tl.1.max(tr.1);
        let band_bottom = rect.y() + rect.height() - bl.1.max(br.1);
        let mid_y0 = (band_top.ceil() as i64).clamp(y0, y1);
        let mid_y1 = (band_bottom.floor() as i64).clamp(mid_y0, y1);
        let solid_l = rect.x() + tl.0.max(bl.0);
        let solid_r = rect.x() + rect.width() - tr.0.max(br.0);
        let il_u = (solid_l.ceil() as i64).clamp(x0, x1);
        let ir_u = (solid_r.floor() as i64).clamp(il_u, x1);
        let p0 = [rect.x(), rect.y(), rect.width(), rect.height()];
        let p1 = [il_u as f32, ir_u as f32, mid_y0 as f32, mid_y1 as f32];
        self.push(q, col(color), ROUNDED_RECT, p0, p1, 0, None);
        let (a, b) = radii_lanes(&radii);
        if let Some(i) = self.f.instances.last_mut() {
            i.p3 = a;
            i.p4 = b;
        }
    }

    /// `Canvas::draw_rounded_borders`: the outer rounded edge's coverage less the inner
    /// (padding) edge's, whose radii are the outer ones less the adjacent widths.
    fn draw_rounded_borders(&mut self, rect: Rect, radius: nirvana_core::Radii, widths: EdgeSizes, color: Rgba) {
        if color.a == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let outer = radius.fit_uniform(rect.width(), rect.height());
        let stroke = widths.top.max(widths.right).max(widths.bottom).max(widths.left);
        if outer.max_radius() <= 1.0 || stroke <= 0.0 {
            self.draw_borders(rect, widths, color);
            return;
        }
        let Some(q) = self.snap(rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()) else { return };
        let p0 = [rect.x(), rect.y(), rect.width(), rect.height()];
        let p1 = [widths.top, widths.right, widths.bottom, widths.left];
        self.push(q, col(color), ROUNDED_BORDER, p0, p1, 0, None);
        let (a, b) = radii_lanes(&outer);
        if let Some(i) = self.f.instances.last_mut() {
            i.p3 = a;
            i.p4 = b;
        }
    }

    /// `Canvas::draw_styled_border`: one instance per piece, evaluated by the same
    /// sample function as `nirvana_gfx::border`.
    fn draw_styled_border(&mut self, rect: Rect, radius: nirvana_core::Radii, widths: EdgeSizes, sides: &[nirvana_gfx::border::BorderSide; 4]) {
        use nirvana_gfx::border::{self, Pattern};
        let g = border::Geometry::new(
            rect.x(),
            rect.y(),
            rect.width(),
            rect.height(),
            [widths.top, widths.right, widths.bottom, widths.left],
            radius,
        );
        // Depth bands are thirds or halves; the shader gets them as codes.
        let code = |d: f32| -> u32 {
            match d {
                d if d <= 0.0 => 0,
                d if (d - 1.0 / 3.0).abs() < 1e-6 => 1,
                d if (d - 0.5).abs() < 1e-6 => 2,
                d if (d - 2.0 / 3.0).abs() < 1e-6 => 3,
                _ => 4,
            }
        };
        for piece in border::pieces(&g, sides) {
            let (bx0, by0, bx1, by1) = border::side_bounds(&g, piece.side);
            let Some(q) = self.snap(bx0, by0, bx1, by1) else { continue };
            let (kind, dash, period) = match piece.pattern {
                Pattern::None => (0u32, 0.0, 0.0),
                Pattern::Dash { dash, period } => (1, dash, period),
                Pattern::Dot { period } => (2, 0.0, period),
            };
            let flags = piece.side as u32 | kind << 2 | code(piece.d0) << 4 | code(piece.d1) << 8;
            self.push(q, col(piece.color), STYLED_BORDER, [g.x0, g.y0, g.x1, g.y1], g.w, flags, None);
            let (a, b) = radii_lanes(&g.radii);
            if let Some(i) = self.f.instances.last_mut() {
                i.p2 = [g.radius, dash, period, 0.0];
                i.p3 = a;
                i.p4 = b;
            }
        }
    }

    fn ramp_row(&mut self, lut: &[Rgba]) -> Result<u32, BuildError> {
        let mut key = Vec::with_capacity(RAMP_WIDTH as usize * 4);
        for c in lut {
            key.extend_from_slice(&[c.r, c.g, c.b, c.a]);
        }
        if let Some(&row) = self.ramp_rows.get(&key) {
            return Ok(row);
        }
        let row = self.ramp_rows.len() as u32;
        if row >= RAMP_ROWS {
            return Err(BuildError::Gpu("more than 256 distinct gradients in one frame".into()));
        }
        self.ramp_data.extend_from_slice(&key);
        self.ramp_rows.insert(key, row);
        Ok(row)
    }

    /// `Canvas::fill_gradient_scaled`, with the same geometry from `nirvana_gfx::gradient`.
    fn fill_gradient(&mut self, rect: Rect, g: &nirvana_css::ast::Gradient, scale: f32) -> Result<(), BuildError> {
        let Some(res) = nirvana_gfx::gradient::resolve(g, (rect.x(), rect.y(), rect.width(), rect.height()), scale) else {
            return Ok(());
        };
        let Some(q) = self.snap(rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()) else { return Ok(()) };
        let row = self.ramp_row(&res.lut)? as f32;
        use nirvana_gfx::gradient::Geometry;
        let (kind, p0) = match res.geometry {
            Geometry::Linear { cx, cy, dx, dy } => (LINEAR, [cx, cy, dx, dy]),
            Geometry::Radial { cx, cy, irx, iry } => (RADIAL, [cx, cy, irx, iry]),
            Geometry::Conic { cx, cy, from } => (CONIC, [cx, cy, from, 0.0]),
        };
        self.push(q, [0.0; 4], kind, p0, [res.t_off, res.inv, 0.0, row], res.repeating as u32, None);
        Ok(())
    }

    fn new_texture(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<Texture, BuildError> {
        let gpu = &self.r.gpu;
        let image = gpu.image(w, h, vk::FORMAT_R8G8B8A8_UNORM, vk::IMAGE_USAGE_SAMPLED | vk::IMAGE_USAGE_TRANSFER_DST)?;
        let set = self.r.image_set(image.view)?;
        align4(&mut self.f.staging);
        let offset = self.f.staging.len() as u64;
        self.f.staging.extend_from_slice(&rgba[..w as usize * h as usize * 4]);
        self.f.uploads.push(Upload {
            image: image.handle,
            from_layout: vk::IMAGE_LAYOUT_UNDEFINED,
            regions: vec![vk::BufferImageCopy {
                buffer_offset: offset,
                image_subresource: vk::ImageSubresourceLayers::color(),
                image_extent: vk::Extent3D { width: w, height: h, depth: 1 },
                ..Default::default()
            }],
        });
        Ok(Texture { image, set, keep: None, last_used: self.r.frame, bytes: w as usize * h as usize * 4 })
    }

    fn fill_tiled_gradient(&mut self, rect: Rect, tile_w: f32, tile_h: f32, g: &nirvana_css::ast::Gradient, scale: f32) -> Result<(), BuildError> {
        let tw = (tile_w.round() as usize).clamp(2, 256);
        let th = (tile_h.round() as usize).clamp(2, 256);
        let Some(q) = self.snap(rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()) else { return Ok(()) };
        let mut tile = Vec::with_capacity(tw * th * 4);
        for c in nirvana_gfx::gradient::tile(g, tw, th, scale) {
            tile.extend_from_slice(&[c.r, c.g, c.b, c.a]);
        }
        let tex = self.new_texture(tw as u32, th as u32, &tile)?;
        let set = tex.set;
        self.r.temp.push(tex);
        let p0 = [rect.x().floor(), rect.y().floor(), tw as f32, th as f32];
        self.push(q, [0.0; 4], TILE, p0, [0.0; 4], 0, Some(set));
        Ok(())
    }

    fn draw_image(&mut self, rect: Rect, image: &Arc<DecodedImage>) -> Result<(), BuildError> {
        if image.width == 0 || image.height == 0 || !rect.x().is_finite() || !rect.y().is_finite() || !rect.width().is_finite() || !rect.height().is_finite() || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return Ok(());
        }
        if image.rgba_pixels.len() < image.width as usize * image.height as usize * 4 {
            return Ok(());
        }
        let Some(q) = self.snap(rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()) else { return Ok(()) };
        let max = self.r.gpu.max_image_dimension;
        if image.width > max || image.height > max {
            return Err(BuildError::Gpu(format!("image {}x{} exceeds the GPU limit", image.width, image.height)));
        }
        let set = self.image_set_for(image)?;
        let inv_w = image.width as f32 / rect.width();
        let inv_h = image.height as f32 / rect.height();
        let p0 = [rect.x(), rect.y(), inv_w, inv_h];
        let p1 = [(image.width - 1) as f32, (image.height - 1) as f32, 0.0, 0.0];
        self.push(q, [0.0; 4], IMAGE, p0, p1, 0, Some(set));
        Ok(())
    }

    /// The descriptor set of `image`'s texture, uploading it the first time it is drawn.
    fn image_set_for(&mut self, image: &Arc<DecodedImage>) -> Result<Handle, BuildError> {
        let key = Arc::as_ptr(image) as usize;
        let frame = self.r.frame;
        Ok(match self.r.images.get_mut(&key) {
            Some(t) => {
                t.last_used = frame;
                t.set
            }
            None => {
                let mut tex = self.new_texture(image.width, image.height, &image.rgba_pixels)?;
                tex.keep = Some(image.clone());
                let set = tex.set;
                self.r.images.insert(key, tex);
                self.new_images.push(key);
                set
            }
        })
    }

    /// `Canvas` masking (`nirvana_gfx::canvas::mask_coverage`): the mask's coverage is
    /// worked out the same way over the area its layers can paint, uploaded as an
    /// image, and multiplied into layer `id`; outside that area the layer is cleared.
    fn mask_layer(&mut self, mask: &nirvana_gfx::display_list::LayerMask, off: (f32, f32), s: f32) -> Result<(), BuildError> {
        let (cw, ch) = (self.width, self.clips.h);
        let (rx0, ry0, rx1, ry1) = mask_paint_area(mask, off, s, cw, ch);
        let (rw, rh) = ((rx1 - rx0) as u32, (ry1 - ry0) as u32);
        let max = self.r.gpu.max_image_dimension;
        if rw > max || rh > max {
            return Err(BuildError::Gpu(format!("mask {rw}x{rh} exceeds the GPU limit")));
        }
        let set = if rw == 0 || rh == 0 {
            self.r.dummy.set
        } else {
            let base = (off.0 - rx0 as f32 / s, off.1 - ry0 as f32 / s);
            let cov = nirvana_gfx::canvas::mask_coverage(mask, rw, rh, base, s, (0, 0, rw as usize, rh as usize));
            let mut rgba = vec![255u8; cov.len() * 4];
            for (px, c) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(&cov) {
                px[3] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            let key = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (rw, rh).hash(&mut h);
                rgba.hash(&mut h);
                h.finish()
            };
            let frame = self.r.frame;
            let image = match self.r.mask_images.get_mut(&key) {
                Some((img, used)) => {
                    *used = frame;
                    img.clone()
                }
                None => {
                    let img = Arc::new(DecodedImage::new(rw, rh, rgba));
                    self.r.mask_images.insert(key, (img.clone(), frame));
                    img
                }
            };
            self.image_set_for(&image)?
        };
        let inst = self.f.instances.len() as u32;
        self.f.instances.push(Instance {
            quad: [0.0, 0.0, cw as f32, ch as f32],
            p0: [rx0 as f32, ry0 as f32, rw as f32, rh as f32],
            info: [MASK, 0, 0, 0],
            ..Default::default()
        });
        self.f.steps.push(FrameStep::Mask { inst, set });
        self.f.draw_calls += 1;
        Ok(())
    }

    fn glyph_slot(&mut self, bmp: &Arc<GlyphBitmap>) -> Result<(u32, u32), BuildError> {
        let key = Arc::as_ptr(bmp) as usize;
        if let Some(&(_, x, y)) = self.r.atlas.map.get(&key) {
            return Ok((x, y));
        }
        let (w, h) = (bmp.width as u32, bmp.height as u32);
        let Some((x, y)) = self.r.atlas.alloc(w, h) else {
            return Err(BuildError::AtlasFull);
        };
        align4(&mut self.f.staging);
        let offset = self.f.staging.len() as u64;
        self.f.staging.extend_from_slice(&bmp.alpha_mask[..bmp.width * bmp.height]);
        align4(&mut self.f.staging);
        self.atlas_regions.push(vk::BufferImageCopy {
            buffer_offset: offset,
            buffer_row_length: w,
            buffer_image_height: h,
            image_subresource: vk::ImageSubresourceLayers::color(),
            image_offset: vk::Offset3D { x: x as i32, y: y as i32, z: 0 },
            image_extent: vk::Extent3D { width: w, height: h, depth: 1 },
        });
        self.r.atlas.map.insert(key, (bmp.clone(), x, y));
        Ok((x, y))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(&mut self, font: &nirvana_font::ResolvedFont, text: &str, origin_x: f32, origin_y: f32, font_size_px: f32, color: Rgba, letter_spacing: f32, underline: bool, rtl: bool) -> Result<(), BuildError> {
        if color.a == 0 || text.is_empty() || !font_size_px.is_finite() {
            return Ok(());
        }
        let face = &font.face.font;
        let baseline_y = origin_y + face.ascent(font_size_px);
        let bold_strength = if font.synthetic_bold { (font_size_px / 14.0).clamp(1.0, 3.0) } else { 0.0 };
        let shear = if font.synthetic_italic { 0.22 } else { 0.0 };
        let glyphs = nirvana_font::rasterize_run_directed(font, text, font_size_px, letter_spacing, rtl);
        let (cx0, cy0, cx1, cy1) = self.clips.active();
        if cx0 >= cx1 || cy0 >= cy1 {
            return Ok(());
        }
        let smear_count = if bold_strength > 0.0 { bold_strength.round() as i64 + 1 } else { 1 };
        let shear_at = |y: i64| -> i64 { if shear > 0.0 { ((baseline_y - y as f32) * shear).round() as i64 } else { 0 } };
        let mut run_width = 0.0f32;
        for placed in &glyphs {
            run_width = placed.x + placed.advance;
            let g = &placed.bitmap;
            if g.width == 0 || g.height == 0 {
                continue;
            }
            let gx_base = (origin_x + placed.x + g.xmin as f32).round() as i64;
            let gy_base = (baseline_y - placed.y - (g.ymin as f32 + g.height as f32)).round() as i64;
            let gy_end = gy_base + g.height as i64;
            if gy_base >= cy1 as i64 || gy_end <= cy0 as i64 {
                continue;
            }
            if let Some(rgba) = &g.color {
                let key = Arc::as_ptr(rgba) as usize;
                let img = match self.r.color_glyphs.get(&key) {
                    Some((_, img)) => img.clone(),
                    None => {
                        let img = Arc::new(DecodedImage::new(g.width as u32, g.height as u32, rgba.to_vec()));
                        self.r.color_glyphs.insert(key, (rgba.clone(), img.clone()));
                        img
                    }
                };
                self.draw_image(Rect::new(gx_base as f32, gy_base as f32, g.width as f32, g.height as f32), &img)?;
                continue;
            }
            let (s_top, s_bot) = (shear_at(gy_base), shear_at(gy_end - 1));
            let (s_min, s_max) = (s_top.min(s_bot), s_top.max(s_bot));
            let (ax, ay) = self.glyph_slot(g)?;
            // Synthetic bold: one instance that takes the strongest coverage of the
            // `smear_count` glyph pixels reaching each pixel (`Canvas::draw_text`).
            let x0 = gx_base + s_min;
            let x1 = gx_base + smear_count - 1 + g.width as i64 + s_max;
            if let Some(q) = self.snap(x0 as f32, gy_base as f32, x1 as f32, gy_end as f32) {
                let p0 = [gx_base as f32, gy_base as f32, g.width as f32, g.height as f32];
                let p1 = [ax as f32, ay as f32, baseline_y, shear];
                self.push(q, col(color), GLYPH, p0, p1, 0, None);
                if let Some(i) = self.f.instances.last_mut() {
                    i.p2 = [smear_count as f32, 0.0, 0.0, 0.0];
                }
            }
        }
        if underline {
            let y = (baseline_y + face.descent(font_size_px).abs().max(font_size_px * 0.14) * 0.72).round();
            if font_size_px < 12.0 {
                let cov = (font_size_px / 12.0).clamp(0.38, 1.0);
                let eff_a = ((color.a as f32) * cov).round().clamp(1.0, 255.0) as u8;
                self.fill_rect(Rect::new(origin_x, y, run_width.max(1.0), 1.0), Rgba::new(color.r, color.g, color.b, eff_a));
            } else {
                let thickness = (font_size_px / 15.0).round().clamp(1.0, 2.5);
                self.fill_rect(Rect::new(origin_x, y, run_width.max(1.0), thickness), color);
            }
        }
        Ok(())
    }

    fn finish_layer(&mut self, active: ActiveLayer, dst_id: Option<u32>, s: f32) -> Result<(), BuildError> {
        let ActiveLayer { id, layer, saved_clips, off } = active;
        self.clips = saved_clips;

        let mut opacity = layer.opacity.clamp(0.0, 1.0);
        let mut cm = [1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        let mut co = [0.0f32; 3];
        let mut has_color = false;
        for f in &layer.filters {
            match *f {
                FilterOp::Opacity(a) => opacity *= a.clamp(0.0, 1.0),
                FilterOp::Blur(_) | FilterOp::DropShadow { .. } => {
                    return Err(BuildError::Gpu("blur/drop-shadow layer filters are painted on the CPU".into()));
                }
                ref other => {
                    let (m2, o2) = color_matrix(other);
                    let o2n = [o2[0] / 255.0, o2[1] / 255.0, o2[2] / 255.0];
                    co = [
                        m2[0] * co[0] + m2[1] * co[1] + m2[2] * co[2] + o2n[0],
                        m2[3] * co[0] + m2[4] * co[1] + m2[5] * co[2] + o2n[1],
                        m2[6] * co[0] + m2[7] * co[1] + m2[8] * co[2] + o2n[2],
                    ];
                    cm = mul3(&m2, &cm);
                    has_color = true;
                }
            }
        }

        if opacity <= 0.0005 {
            self.f.steps.push(FrameStep::EndLayer(dst_id));
            return Ok(());
        }
        if let Some(mask) = &layer.mask {
            self.mask_layer(mask, off, s)?;
        }

        let inv_matrix = if let Some(m) = layer.matrix {
            let a = [s, 0.0, s * off.0, 0.0, s, s * off.1, 0.0, 0.0, 1.0];
            let b = [1.0 / s, 0.0, -off.0, 0.0, 1.0 / s, -off.1, 0.0, 0.0, 1.0];
            let fwd = mul3(&a, &mul3(&m, &b));
            match invert3(&fwd) {
                Some(inv) => Some(inv),
                None => {
                    self.f.steps.push(FrameStep::EndLayer(dst_id));
                    return Ok(());
                }
            }
        } else {
            None
        };

        let (cw, ch) = (self.width as f32, self.clips.h as f32);
        let Some(dst_quad) = self.snap(0.0, 0.0, cw, ch) else {
            self.f.steps.push(FrameStep::EndLayer(dst_id));
            return Ok(());
        };
        let (clip_start, clip_count) = self.clips.segment(&mut self.f.rclips);

        #[allow(clippy::too_many_arguments)]
        fn push_comp(f: &mut Frame, quad: [f32; 4], opacity_val: f32, p0: [f32; 4], p1: [f32; 4], p2: [f32; 4], cs: u32, cc: u32, flags: u32, src_id: u32, target_dst: Option<u32>) {
            let inst = f.instances.len() as u32;
            f.instances.push(Instance {
                quad,
                color: [0.0, 0.0, 0.0, opacity_val],
                p0,
                p1,
                p2,
                info: [LAYER, cs, cc, flags],
                ..Default::default()
            });
            f.steps.push(FrameStep::CompositeLayer { src_id, dst_id: target_dst, inst });
            f.draw_calls += 1;
        }

        match (has_color, inv_matrix) {
            (true, Some(inv)) => {
                // Apply color filter to an unused sibling scratch layer, then sample it
                // projectively into `dst_id` under the parent's clip.
                let tmp_id = id + 1;
                self.f.max_layers = self.f.max_layers.max(tmp_id as usize + 1);
                self.f.steps.push(FrameStep::BeginLayer(tmp_id));
                push_comp(
                    &mut self.f,
                    [0.0, 0.0, cw, ch],
                    1.0,
                    [cm[0], cm[1], cm[2], co[0]],
                    [cm[3], cm[4], cm[5], co[1]],
                    [cm[6], cm[7], cm[8], co[2]],
                    0,
                    0,
                    1,
                    id,
                    Some(tmp_id),
                );
                push_comp(
                    &mut self.f,
                    dst_quad,
                    opacity,
                    [inv[0], inv[1], inv[2], cw],
                    [inv[3], inv[4], inv[5], ch],
                    [inv[6], inv[7], inv[8], 0.0],
                    clip_start,
                    clip_count,
                    2,
                    tmp_id,
                    dst_id,
                );
            }
            (true, None) => {
                push_comp(
                    &mut self.f,
                    dst_quad,
                    opacity,
                    [cm[0], cm[1], cm[2], co[0]],
                    [cm[3], cm[4], cm[5], co[1]],
                    [cm[6], cm[7], cm[8], co[2]],
                    clip_start,
                    clip_count,
                    1,
                    id,
                    dst_id,
                );
            }
            (false, Some(inv)) => {
                push_comp(
                    &mut self.f,
                    dst_quad,
                    opacity,
                    [inv[0], inv[1], inv[2], cw],
                    [inv[3], inv[4], inv[5], ch],
                    [inv[6], inv[7], inv[8], 0.0],
                    clip_start,
                    clip_count,
                    2,
                    id,
                    dst_id,
                );
            }
            (false, None) => {
                push_comp(
                    &mut self.f,
                    dst_quad,
                    opacity,
                    [0.0; 4],
                    [0.0; 4],
                    [0.0; 4],
                    clip_start,
                    clip_count,
                    0,
                    id,
                    dst_id,
                );
            }
        }
        Ok(())
    }

    /// `Canvas::render_display_list_band_with_scale_origin` over the whole canvas.
    fn walk(&mut self, list: &DisplayList, base_x: f32, base_y: f32, scale: f32) -> Result<(), BuildError> {
        let s = scale.max(0.1);
        let cw = self.width as f32;
        let cy1_f = self.clips.h as f32;
        let visible = |r: &Rect, ox: f32, oy: f32, moved: bool| -> bool {
            if moved {
                return true;
            }
            let (x, y, w, h) = ((r.x() + ox) * s, (r.y() + oy) * s, r.width() * s, r.height() * s);
            w > 0.0 && h > 0.0 && x + w >= 0.0 && y + h >= 0.0 && x < cw && y < cy1_f
        };
        let sr = |r: &Rect, ox: f32, oy: f32| Rect::new((r.x() + ox) * s, (r.y() + oy) * s, r.width() * s, r.height() * s);
        let sw = |w: &EdgeSizes| EdgeSizes::new(w.top * s, w.right * s, w.bottom * s, w.left * s);
        let mut fixed_depth = 0usize;
        let mut sticky: Vec<(f32, f32, f32)> = Vec::new();
        let mut tx_stack: Vec<(f32, f32)> = Vec::new();
        let (mut tx_acc, mut ty_acc) = (0.0f32, 0.0f32);
        let mut active_layers: Vec<ActiveLayer> = Vec::new();
        let mut moved_layers = 0usize;
        for cmd in &list.commands {
            let (raw_ox, raw_oy) = if fixed_depth > 0 {
                (0.0, 0.0)
            } else if let Some(&(natural_y, sticky_top, max_y)) = sticky.last() {
                let pinned_y = (-base_y + sticky_top).clamp(natural_y, max_y.max(natural_y));
                (base_x, base_y + (pinned_y - natural_y))
            } else {
                (base_x, base_y)
            };
            let (ox, oy) = (raw_ox + tx_acc, raw_oy + ty_acc);
            match cmd {
                DisplayCommand::HitBox { .. } => {}
                DisplayCommand::FixedBegin => fixed_depth += 1,
                DisplayCommand::FixedEnd => fixed_depth = fixed_depth.saturating_sub(1),
                DisplayCommand::StickyBegin { natural_y, sticky_top, max_y } => sticky.push((*natural_y, *sticky_top, *max_y)),
                DisplayCommand::StickyEnd => {
                    sticky.pop();
                }
                DisplayCommand::SolidColor { rect, color } | DisplayCommand::Caret { rect, color } | DisplayCommand::TextSelection { rect, color } => {
                    if visible(rect, ox, oy, moved_layers > 0) {
                        self.fill_rect(sr(rect, ox, oy), *color);
                    }
                }
                DisplayCommand::Border { rect, widths, color } => {
                    if visible(rect, ox, oy, moved_layers > 0) {
                        self.draw_borders(sr(rect, ox, oy), sw(widths), *color);
                    }
                }
                DisplayCommand::RoundedRect { rect, radius, color } => {
                    if visible(rect, ox, oy, moved_layers > 0) {
                        self.fill_rounded_rect(sr(rect, ox, oy), *radius * s, *color);
                    }
                }
                DisplayCommand::StyledBorder { rect, radius, widths, sides } => {
                    if visible(rect, ox, oy, moved_layers > 0) {
                        self.draw_styled_border(sr(rect, ox, oy), *radius * s, sw(widths), sides);
                    }
                }
                DisplayCommand::RoundedBorder { rect, radius, widths, color } => {
                    if visible(rect, ox, oy, moved_layers > 0) {
                        self.draw_rounded_borders(sr(rect, ox, oy), *radius * s, sw(widths), *color);
                    }
                }
                DisplayCommand::Text { text, origin, color, font_size, font, letter_spacing, underline, rtl } => {
                    let (tx, ty, fs) = ((origin.x + ox) * s, (origin.y + oy) * s, *font_size * s);
                    if moved_layers == 0 && (ty + fs * 1.6 < 0.0 || ty - fs * 0.4 >= cy1_f || tx >= cw) {
                        continue;
                    }
                    self.draw_text(font, text, tx, ty, fs, *color, *letter_spacing * s, *underline, *rtl)?;
                }
                DisplayCommand::Gradient { rect, gradient } => {
                    if visible(rect, ox, oy, moved_layers > 0) {
                        self.fill_gradient(sr(rect, ox, oy), gradient, s)?;
                    }
                }
                DisplayCommand::TiledGradient { rect, tile_w, tile_h, gradient } => {
                    if visible(rect, ox, oy, moved_layers > 0) {
                        self.fill_tiled_gradient(sr(rect, ox, oy), *tile_w * s, *tile_h * s, gradient, s)?;
                    }
                }
                DisplayCommand::DrawImage { rect, image } => {
                    if visible(rect, ox, oy, moved_layers > 0) {
                        self.draw_image(sr(rect, ox, oy), image)?;
                    }
                }
                DisplayCommand::PushClip { rect } => self.clips.push(sr(rect, ox, oy)),
                DisplayCommand::PushRoundedClip { rect, radius } => self.clips.push_rounded(sr(rect, ox, oy), *radius * s),
                DisplayCommand::PopClip => self.clips.pop(),
                DisplayCommand::BackdropBlur { rect, radius, blur_px } => {
                    if visible(rect, ox, oy, moved_layers > 0) {
                        self.backdrop_blur(sr(rect, ox, oy), *radius * s, *blur_px * s);
                    }
                }
                // The GPU draws a backdrop filter that is a plain blur; other functions
                // send the frame to the CPU painter.
                DisplayCommand::BackdropFilter { rect, radius, filters, opacity } => {
                    if !backdrop_is_blur(filters, *opacity) {
                        return Err(BuildError::Gpu("backdrop filters other than blur are painted on the CPU".into()));
                    }
                    let blur: f32 = filters
                        .iter()
                        .map(|f| match f {
                            nirvana_style::effects::FilterOp::Blur(r) => *r,
                            _ => 0.0,
                        })
                        .sum();
                    if blur > 0.5 && *opacity > 0.5 && visible(rect, ox, oy, moved_layers > 0) {
                        self.backdrop_blur(sr(rect, ox, oy), *radius * s, blur * s);
                    }
                }
                DisplayCommand::BoxShadow { rect, radius, offset_x, offset_y, blur, spread, color, inset } => {
                    let reach = if *inset { 0.0 } else { spread.max(0.0) + blur * 2.0 + 1.0 };
                    let area = Rect::new(
                        rect.x() + offset_x.min(0.0) - reach,
                        rect.y() + offset_y.min(0.0) - reach,
                        rect.width() + offset_x.abs() + 2.0 * reach,
                        rect.height() + offset_y.abs() + 2.0 * reach,
                    );
                    if visible(&area, ox, oy, moved_layers > 0) {
                        self.box_shadow(sr(rect, ox, oy), *radius * s, *offset_x * s, *offset_y * s, *blur * s, *spread * s, *color, *inset);
                    }
                }
                DisplayCommand::PushTransform { tx, ty, .. } => {
                    tx_stack.push((*tx, *ty));
                    tx_acc += *tx;
                    ty_acc += *ty;
                }
                DisplayCommand::PopTransform => {
                    if let Some((tx, ty)) = tx_stack.pop() {
                        tx_acc -= tx;
                        ty_acc -= ty;
                    }
                }
                DisplayCommand::PushLayer(layer) => {
                    if layer.blend != MixBlendMode::Normal {
                        return Err(BuildError::Gpu("compositing blend modes are painted on the CPU".into()));
                    }
                    if layer.clip.is_some() {
                        return Err(BuildError::Gpu("clip-path layers are painted on the CPU".into()));
                    }
                    if layer.filters.iter().any(|f| matches!(f, FilterOp::Blur(_) | FilterOp::DropShadow { .. })) {
                        return Err(BuildError::Gpu("blur/drop-shadow layer filters are painted on the CPU".into()));
                    }
                    if layer.matrix.is_some() {
                        moved_layers += 1;
                    }
                    let id = active_layers.len() as u32;
                    self.f.max_layers = self.f.max_layers.max(id as usize + 1);
                    let clips_h = self.clips.h;
                    let saved_clips = std::mem::replace(&mut self.clips, ClipState::new(self.width, clips_h));
                    active_layers.push(ActiveLayer { id, layer: (**layer).clone(), saved_clips, off: (ox, oy) });
                    self.f.steps.push(FrameStep::BeginLayer(id));
                }
                DisplayCommand::PopLayer => {
                    if let Some(active) = active_layers.pop() {
                        if active.layer.matrix.is_some() {
                            moved_layers = moved_layers.saturating_sub(1);
                        }
                        let dst_id = active_layers.last().map(|l| l.id);
                        self.finish_layer(active, dst_id, s)?;
                    }
                }
            }
        }
        while let Some(active) = active_layers.pop() {
            if active.layer.matrix.is_some() {
                moved_layers = moved_layers.saturating_sub(1);
            }
            let dst_id = active_layers.last().map(|l| l.id);
            self.finish_layer(active, dst_id, s)?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Frame, BuildError> {
        if !self.atlas_regions.is_empty() {
            self.f.uploads.push(Upload {
                image: self.r.atlas.image.handle,
                from_layout: vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                regions: std::mem::take(&mut self.atlas_regions),
            });
        }
        if !self.ramp_data.is_empty() {
            align4(&mut self.f.staging);
            let offset = self.f.staging.len() as u64;
            let rows = (self.ramp_data.len() / (RAMP_WIDTH as usize * 4)) as u32;
            self.f.staging.extend_from_slice(&self.ramp_data);
            self.f.uploads.push(Upload {
                image: self.r.ramps.handle,
                from_layout: vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                regions: vec![vk::BufferImageCopy {
                    buffer_offset: offset,
                    image_subresource: vk::ImageSubresourceLayers::color(),
                    image_extent: vk::Extent3D { width: RAMP_WIDTH, height: rows, depth: 1 },
                    ..Default::default()
                }],
            });
        }
        Ok(self.f)
    }
}
