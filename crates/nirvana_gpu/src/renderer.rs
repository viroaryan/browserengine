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
use nirvana_gfx::display_list::{DisplayCommand, DisplayList};
use nirvana_gfx::image::DecodedImage;
use nirvana_layout::dimensions::EdgeSizes;
use std::collections::HashMap;
use std::ptr::null;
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

const INSTANCE_SIZE: usize = 96;
const RAMP_ROWS: u32 = 256;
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
    info: [u32; 4],
}

impl Instance {
    fn write(&self, out: &mut Vec<u8>) {
        for v in self.quad.iter().chain(&self.color).chain(&self.p0).chain(&self.p1).chain(&self.p2) {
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

struct Target {
    image: Image,
    wide: bool,
    framebuffer: Handle,
    readback: Buffer,
}

/// The GPU painter. Create once; `render` per frame.
pub struct Renderer {
    /// (render pass, pipeline) for RGBA8 (opaque frames) and RGBA16F (translucent frames).
    passes: [(Handle, Handle); 2],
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
    instances: Buffer,
    clips: Buffer,
    staging: Buffer,
    atlas: Atlas,
    ramps: Image,
    dummy: Texture,
    images: HashMap<usize, Texture>,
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
            let ramps = gpu.image(256, RAMP_ROWS, vk::FORMAT_R8G8B8A8_UNORM, vk::IMAGE_USAGE_SAMPLED | vk::IMAGE_USAGE_TRANSFER_DST)?;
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
                instances: Buffer::default(),
                clips: Buffer::default(),
                staging: Buffer::default(),
                atlas: Atlas { image: atlas_image, size: atlas_size, x: 0, y: 0, row_h: 0, map: HashMap::new() },
                ramps,
                dummy: Texture { image: dummy_image, set: 0, keep: None, last_used: 0, bytes: 4 },
                images: HashMap::new(),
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

    /// Whether every command of `list` can be drawn on the GPU (backdrop blur still
    /// needs the CPU painter).
    pub fn supports(list: &DisplayList) -> bool {
        !list.commands.iter().any(|c| matches!(c, DisplayCommand::BackdropBlur { .. }))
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

    fn ensure_target(&mut self, width: u32, height: u32, wide: bool) -> Result<(), String> {
        if let Some(t) = &self.target
            && t.image.width == width && t.image.height == height && t.wide == wide {
                return Ok(());
            }
        if let Some(mut t) = self.target.take() {
            // SAFETY: previous frames completed (we wait on every submission).
            unsafe { (self.gpu.d.destroy_framebuffer)(self.gpu.device, t.framebuffer, null()) };
            self.gpu.destroy_image(&mut t.image);
            self.gpu.destroy_buffer(&mut t.readback);
        }
        let format = if wide { vk::FORMAT_R16G16B16A16_SFLOAT } else { vk::FORMAT_R8G8B8A8_UNORM };
        let image = self.gpu.image(width, height, format, vk::IMAGE_USAGE_COLOR_ATTACHMENT | vk::IMAGE_USAGE_TRANSFER_SRC)?;
        let fci = vk::FramebufferCreateInfo {
            s_type: vk::st::FRAMEBUFFER_CREATE_INFO,
            render_pass: self.passes[wide as usize].0,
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
        let bpp = if wide { 8 } else { 4 };
        let readback = self.gpu.buffer(width as u64 * height as u64 * bpp, vk::BUFFER_USAGE_TRANSFER_DST, true)?;
        self.target = Some(Target { image, wide, framebuffer, readback });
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
        if !Self::supports(list) {
            return Err("display list needs backdrop blur".into());
        }
        self.frame += 1;
        for t in std::mem::take(&mut self.temp) {
            self.free_texture(t);
        }
        self.evict_images();
        // Opaque backgrounds keep every pixel opaque, so 8 bits are exact; translucent
        // frames use a half-float target so un-premultiplying low alpha stays accurate.
        self.ensure_target(width, height, background.a != 255)?;

        let t0 = Instant::now();
        let mut frame = match self.build(list, width, height, base_x, base_y, scale) {
            Err(BuildError::AtlasFull) => {
                self.atlas.reset();
                self.build(list, width, height, base_x, base_y, scale).map_err(|e| e.to_string())?
            }
            r => r.map_err(|e| e.to_string())?,
        };
        let build_ms = t0.elapsed().as_secs_f32() * 1000.0;

        let mut bytes = Vec::with_capacity(frame.instances.len() * INSTANCE_SIZE);
        for inst in &frame.instances {
            inst.write(&mut bytes);
        }
        let gpu = &self.gpu;
        Self::ensure_buffer(gpu, &mut self.instances, bytes.len().max(INSTANCE_SIZE), vk::BUFFER_USAGE_VERTEX_BUFFER)?;
        self.instances.write(0, &bytes);
        if frame.rclips.is_empty() {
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
            draw_calls: frame.batches.len(),
            uploaded_bytes: frame.staging.len(),
            build_ms,
            gpu_ms,
            readback_ms: t2.elapsed().as_secs_f32() * 1000.0,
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

    unsafe fn record_and_submit(&self, frame: &Frame, width: u32, height: u32, background: Rgba) -> Result<(), String> {
        let d = &self.gpu.d;
        let cmd = self.cmd;
        let target = self.target.as_ref().expect("target");
        let (render_pass, pipeline) = self.passes[target.wide as usize];
        // SAFETY: see `render`.
        unsafe {
            self.begin()?;
            for up in &frame.uploads {
                barrier(d, cmd, up.image, up.from_layout, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, vk::ACCESS_SHADER_READ, vk::ACCESS_TRANSFER_WRITE, vk::STAGE_FRAGMENT_SHADER | vk::STAGE_TOP_OF_PIPE, vk::STAGE_TRANSFER);
                (d.cmd_copy_buffer_to_image)(cmd, self.staging.handle, up.image, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, up.regions.len() as u32, up.regions.as_ptr());
                barrier(d, cmd, up.image, vk::IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, vk::ACCESS_TRANSFER_WRITE, vk::ACCESS_SHADER_READ, vk::STAGE_TRANSFER, vk::STAGE_FRAGMENT_SHADER);
            }
            let a = background.a as f32 / 255.0;
            let clear = vk::ClearValue { color: [background.r as f32 / 255.0 * a, background.g as f32 / 255.0 * a, background.b as f32 / 255.0 * a, a] };
            let rpbi = vk::RenderPassBeginInfo {
                s_type: vk::st::RENDER_PASS_BEGIN_INFO,
                render_pass,
                framebuffer: target.framebuffer,
                render_area: vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width, height } },
                clear_value_count: 1,
                p_clear_values: &clear,
                ..Default::default()
            };
            (d.cmd_begin_render_pass)(cmd, &rpbi, vk::SUBPASS_CONTENTS_INLINE);
            if !frame.instances.is_empty() {
                let viewport = vk::Viewport { x: 0.0, y: 0.0, width: width as f32, height: height as f32, min_depth: 0.0, max_depth: 1.0 };
                let scissor = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width, height } };
                (d.cmd_set_viewport)(cmd, 0, 1, &viewport);
                (d.cmd_set_scissor)(cmd, 0, 1, &scissor);
                (d.cmd_bind_pipeline)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, pipeline);
                let offset = 0u64;
                (d.cmd_bind_vertex_buffers)(cmd, 0, 1, &self.instances.handle, &offset);
                let push = [2.0f32 / width as f32, 2.0 / height as f32];
                (d.cmd_push_constants)(cmd, self.pipeline_layout, vk::SHADER_STAGE_VERTEX, 0, 8, push.as_ptr().cast());
                (d.cmd_bind_descriptor_sets)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, self.pipeline_layout, 0, 1, &self.set0, 0, null());
                let mut bound = 0;
                for b in &frame.batches {
                    let set = b.set.unwrap_or(self.dummy.set);
                    if set != bound {
                        (d.cmd_bind_descriptor_sets)(cmd, vk::PIPELINE_BIND_POINT_GRAPHICS, self.pipeline_layout, 1, 1, &set, 0, null());
                        bound = set;
                    }
                    (d.cmd_draw)(cmd, 4, b.count, 0, b.first);
                }
            }
            (d.cmd_end_render_pass)(cmd);
            let region = vk::BufferImageCopy { image_subresource: vk::ImageSubresourceLayers::color(), image_extent: vk::Extent3D { width, height, depth: 1 }, ..Default::default() };
            (d.cmd_copy_image_to_buffer)(cmd, target.image.handle, vk::IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, target.readback.handle, 1, &region);
            let mb = vk::MemoryBarrier { s_type: vk::st::MEMORY_BARRIER, src_access_mask: vk::ACCESS_TRANSFER_WRITE, dst_access_mask: vk::ACCESS_HOST_READ, ..Default::default() };
            (d.cmd_pipeline_barrier)(cmd, vk::STAGE_TRANSFER, vk::STAGE_HOST, 0, 1, &mb, 0, null(), 0, null());
            self.submit_and_wait()
        }
    }

    fn evict_images(&mut self) {
        let frame = self.frame;
        let mut total: usize = self.images.values().map(|t| t.bytes).sum();
        let mut keys: Vec<(u64, usize)> = self.images.iter().map(|(k, t)| (t.last_used, *k)).collect();
        keys.sort_unstable();
        for (last, key) in keys {
            if (frame - last > IMAGE_IDLE_FRAMES || total > IMAGE_BUDGET_BYTES)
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
        self.gpu.wait_idle();
        for t in std::mem::take(&mut self.temp) {
            self.free_texture(t);
        }
        for (_, t) in std::mem::take(&mut self.images) {
            self.free_texture(t);
        }
        let g = &self.gpu;
        if let Some(mut t) = self.target.take() {
            // SAFETY: device idle.
            unsafe { (g.d.destroy_framebuffer)(g.device, t.framebuffer, null()) };
            g.destroy_image(&mut t.image);
            g.destroy_buffer(&mut t.readback);
        }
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
            for (render_pass, pipeline) in self.passes {
                (d.destroy_pipeline)(dev, pipeline, null());
                (d.destroy_render_pass)(dev, render_pass, null());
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
unsafe fn create_pass(gpu: &Gpu, format: u32, pipeline_layout: Handle, vs: Handle, fs: Handle) -> Result<(Handle, Handle), String> {
    let dev = gpu.device;
    let d = &gpu.d;
    let h = |r: vk::VkResult, what: &str, out: Handle| -> Result<Handle, String> { vk::check(r, what).map(|_| out) };
    // SAFETY: create-info structs are fully initialised and outlive each call.
    unsafe {
            // Render pass: one RGBA8 colour attachment, cleared, then copied out.
            let attachment = vk::AttachmentDescription {
                format,
                samples: vk::SAMPLE_COUNT_1,
                load_op: vk::ATTACHMENT_LOAD_OP_CLEAR,
                store_op: vk::ATTACHMENT_STORE_OP_STORE,
                stencil_load_op: vk::ATTACHMENT_LOAD_OP_DONT_CARE,
                stencil_store_op: vk::ATTACHMENT_STORE_OP_DONT_CARE,
                initial_layout: vk::IMAGE_LAYOUT_UNDEFINED,
                final_layout: vk::IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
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
                    src_stage_mask: vk::STAGE_TRANSFER | vk::STAGE_COLOR_ATTACHMENT_OUTPUT,
                    dst_stage_mask: vk::STAGE_COLOR_ATTACHMENT_OUTPUT,
                    src_access_mask: vk::ACCESS_TRANSFER_READ,
                    dst_access_mask: vk::ACCESS_COLOR_ATTACHMENT_WRITE | vk::ACCESS_COLOR_ATTACHMENT_READ,
                    dependency_flags: 0,
                },
                vk::SubpassDependency {
                    src_subpass: 0,
                    dst_subpass: vk::SUBPASS_EXTERNAL,
                    src_stage_mask: vk::STAGE_COLOR_ATTACHMENT_OUTPUT,
                    dst_stage_mask: vk::STAGE_TRANSFER,
                    src_access_mask: vk::ACCESS_COLOR_ATTACHMENT_WRITE,
                    dst_access_mask: vk::ACCESS_TRANSFER_READ,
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
            let mut render_pass = 0;
            h((d.create_render_pass)(dev, &rpci, null(), &mut render_pass), "vkCreateRenderPass", 0)?;

            let stages = [
                vk::PipelineShaderStageCreateInfo { s_type: vk::st::PIPELINE_SHADER_STAGE_CREATE_INFO, stage: vk::SHADER_STAGE_VERTEX, module: vs, p_name: c"main".as_ptr(), ..Default::default() },
                vk::PipelineShaderStageCreateInfo { s_type: vk::st::PIPELINE_SHADER_STAGE_CREATE_INFO, stage: vk::SHADER_STAGE_FRAGMENT, module: fs, p_name: c"main".as_ptr(), ..Default::default() },
            ];
            let binding = vk::VertexInputBindingDescription { binding: 0, stride: INSTANCE_SIZE as u32, input_rate: vk::VERTEX_INPUT_RATE_INSTANCE };
            let attrs: Vec<vk::VertexInputAttributeDescription> = (0..6)
                .map(|i| vk::VertexInputAttributeDescription {
                    location: i,
                    binding: 0,
                    format: if i == 5 { vk::FORMAT_R32G32B32A32_UINT } else { vk::FORMAT_R32G32B32A32_SFLOAT },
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
            let blend = vk::PipelineColorBlendAttachmentState {
                blend_enable: 1,
                src_color_blend_factor: vk::BLEND_FACTOR_ONE,
                dst_color_blend_factor: vk::BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
                color_blend_op: vk::BLEND_OP_ADD,
                src_alpha_blend_factor: vk::BLEND_FACTOR_ONE,
                dst_alpha_blend_factor: vk::BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
                alpha_blend_op: vk::BLEND_OP_ADD,
                color_write_mask: vk::COLOR_COMPONENT_RGBA,
            };
            let cb = vk::PipelineColorBlendStateCreateInfo { s_type: vk::st::PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, attachment_count: 1, p_attachments: &blend, ..Default::default() };
            let dyn_states = [vk::DYNAMIC_STATE_VIEWPORT, vk::DYNAMIC_STATE_SCISSOR];
            let ds = vk::PipelineDynamicStateCreateInfo { s_type: vk::st::PIPELINE_DYNAMIC_STATE_CREATE_INFO, dynamic_state_count: 2, p_dynamic_states: dyn_states.as_ptr(), ..Default::default() };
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
                render_pass,
                base_pipeline_index: -1,
                ..Default::default()
            };
            let mut pipeline = 0;
            let r = (d.create_graphics_pipelines)(dev, 0, 1, &gpci, null(), &mut pipeline);
            if let Err(e) = vk::check(r, "vkCreateGraphicsPipelines") {
                (d.destroy_render_pass)(dev, render_pass, null());
                return Err(e);
            }
            Ok((render_pass, pipeline))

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
    batches: Vec<Batch>,
    staging: Vec<u8>,
    uploads: Vec<Upload>,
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
    rounded: Vec<Option<([f32; 4], f32)>>,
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
    fn push_rounded(&mut self, rect: Rect, radius: f32) {
        self.push(rect);
        let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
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
        let start = (out.len() / 2) as u32;
        let mut count = 0;
        for (r, rad) in self.rounded.iter().flatten() {
            out.push(*r);
            out.push([*rad, 0.0, 0.0, 0.0]);
            count += 1;
        }
        let s = if count == 0 { (0, 0) } else { (start, count) };
        self.segment = Some(s);
        s
    }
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
        self.f.instances.push(Instance { quad, color, p0, p1, p2: [0.0; 4], info: [kind, start, count, flags] });
        match self.f.batches.last_mut() {
            Some(b) if set.is_none() || b.set.is_none() || b.set == set => {
                b.count += 1;
                if set.is_some() {
                    b.set = set;
                }
            }
            _ => self.f.batches.push(Batch { first: index, count: 1, set }),
        }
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

    fn fill_rounded_rect(&mut self, rect: Rect, radius: f32, color: Rgba) {
        if color.a == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
        if r <= 0.5 {
            self.fill_rect(rect, color);
            return;
        }
        let Some(q) = self.snap(rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()) else { return };
        let (il, ir) = (rect.x() + r, rect.x() + rect.width() - r);
        let (it, ib) = (rect.y() + r, rect.y() + rect.height() - r);
        let (x0, x1) = (q[0] as i64, q[2] as i64);
        let il_u = (il.ceil() as i64).clamp(x0, x1);
        let ir_u = (ir.floor() as i64).clamp(il_u, x1);
        self.push(q, col(color), ROUNDED_RECT, [il, it, ir, ib], [r, il_u as f32, ir_u as f32, 0.0], 0, None);
    }

    fn draw_rounded_borders(&mut self, rect: Rect, radius: f32, widths: EdgeSizes, color: Rgba) {
        if color.a == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let stroke = widths.top.max(widths.right).max(widths.bottom).max(widths.left);
        if radius <= 1.0 || stroke <= 0.0 {
            self.draw_borders(rect, widths, color);
            return;
        }
        let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
        let Some(q) = self.snap(rect.x() - 1.0, rect.y() - 1.0, rect.x() + rect.width() + 1.0, rect.y() + rect.height() + 1.0) else { return };
        let (hw, hh) = (rect.width() * 0.5, rect.height() * 0.5);
        let p0 = [rect.x() + hw, rect.y() + hh, (hw - r).max(0.0), (hh - r).max(0.0)];
        let sides = (widths.top > 0.0) as u32 | ((widths.right > 0.0) as u32) << 1 | ((widths.bottom > 0.0) as u32) << 2 | ((widths.left > 0.0) as u32) << 3;
        self.push(q, col(color), ROUNDED_BORDER, p0, [r, stroke, 0.0, 0.0], sides, None);
    }

    fn gradient_params(rect: Rect, g: &nirvana_css::ast::Gradient) -> ([f32; 4], [f32; 3]) {
        let cx = rect.x() + rect.width() / 2.0;
        let cy = rect.y() + rect.height() / 2.0;
        let rad = g.angle_deg.to_radians();
        let (dir_x, dir_y) = (rad.sin(), -rad.cos());
        let half_w = (rect.width() / 2.0).abs().max(0.001);
        let half_h = (rect.height() / 2.0).abs().max(0.001);
        let extent = (dir_x.abs() * half_w + dir_y.abs() * half_h).max(0.001);
        let inv_2extent = 1.0 / (extent * 2.0);
        let inv_max_radius = 1.0 / (half_w * half_w + half_h * half_h).sqrt().max(0.001);
        ([cx, cy, dir_x, dir_y], [extent, inv_2extent, inv_max_radius])
    }

    fn ramp_row(&mut self, g: &nirvana_css::ast::Gradient) -> Result<u32, BuildError> {
        let lut = nirvana_gfx::canvas::gradient_lut(&g.stops);
        let mut key = Vec::with_capacity(1024);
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

    fn fill_gradient(&mut self, rect: Rect, g: &nirvana_css::ast::Gradient) -> Result<(), BuildError> {
        if g.stops.is_empty() || !rect.width().is_finite() || !rect.height().is_finite() || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return Ok(());
        }
        let Some(q) = self.snap(rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()) else { return Ok(()) };
        let row = self.ramp_row(g)?;
        let (p0, [extent, inv2, inv_r]) = Self::gradient_params(rect, g);
        let kind = match g.kind {
            nirvana_css::ast::GradientKind::Linear => LINEAR,
            nirvana_css::ast::GradientKind::Radial => RADIAL,
        };
        self.push(q, [0.0; 4], kind, p0, [extent, inv2, inv_r, row as f32], 0, None);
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

    fn fill_tiled_gradient(&mut self, rect: Rect, tile_w: f32, tile_h: f32, g: &nirvana_css::ast::Gradient) -> Result<(), BuildError> {
        let tw = (tile_w.round() as usize).clamp(2, 256);
        let th = (tile_h.round() as usize).clamp(2, 256);
        let Some(q) = self.snap(rect.x(), rect.y(), rect.x() + rect.width(), rect.y() + rect.height()) else { return Ok(()) };
        let mut tile = Vec::with_capacity(tw * th * 4);
        for ty in 0..th {
            let v = (ty as f32 + 0.5) / th as f32;
            for tx in 0..tw {
                let u = (tx as f32 + 0.5) / tw as f32;
                let c = nirvana_gfx::effects::sample_gradient(g, u, v);
                tile.extend_from_slice(&[c.r, c.g, c.b, c.a]);
            }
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
        let key = Arc::as_ptr(image) as usize;
        let frame = self.r.frame;
        let set = match self.r.images.get_mut(&key) {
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
        };
        let inv_w = image.width as f32 / rect.width();
        let inv_h = image.height as f32 / rect.height();
        let p0 = [rect.x(), rect.y(), inv_w, inv_h];
        let p1 = [(image.width - 1) as f32, (image.height - 1) as f32, 0.0, 0.0];
        self.push(q, [0.0; 4], IMAGE, p0, p1, 0, Some(set));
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
            let (s_top, s_bot) = (shear_at(gy_base), shear_at(gy_end - 1));
            let (s_min, s_max) = (s_top.min(s_bot), s_top.max(s_bot));
            let (ax, ay) = self.glyph_slot(g)?;
            for smear in 0..smear_count {
                let x0 = gx_base + smear + s_min;
                let x1 = gx_base + smear + g.width as i64 + s_max;
                let Some(q) = self.snap(x0 as f32, gy_base as f32, x1 as f32, gy_end as f32) else { continue };
                let p0 = [(gx_base + smear) as f32, gy_base as f32, g.width as f32, g.height as f32];
                let p1 = [ax as f32, ay as f32, baseline_y, shear];
                self.push(q, col(color), GLYPH, p0, p1, 0, None);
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

    /// `Canvas::render_display_list_band_with_scale_origin` over the whole canvas.
    fn walk(&mut self, list: &DisplayList, base_x: f32, base_y: f32, scale: f32) -> Result<(), BuildError> {
        let s = scale.max(0.1);
        let cw = self.width as f32;
        let cy1_f = self.clips.h as f32;
        let visible = |r: &Rect, ox: f32, oy: f32| -> bool {
            let (x, y, w, h) = ((r.x() + ox) * s, (r.y() + oy) * s, r.width() * s, r.height() * s);
            w > 0.0 && h > 0.0 && x + w >= 0.0 && y + h >= 0.0 && x < cw && y < cy1_f
        };
        let sr = |r: &Rect, ox: f32, oy: f32| Rect::new((r.x() + ox) * s, (r.y() + oy) * s, r.width() * s, r.height() * s);
        let sw = |w: &EdgeSizes| EdgeSizes::new(w.top * s, w.right * s, w.bottom * s, w.left * s);
        let mut fixed_depth = 0usize;
        let mut sticky: Vec<(f32, f32, f32)> = Vec::new();
        let mut tx_stack: Vec<(f32, f32)> = Vec::new();
        let (mut tx_acc, mut ty_acc) = (0.0f32, 0.0f32);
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
                DisplayCommand::FixedBegin => fixed_depth += 1,
                DisplayCommand::FixedEnd => fixed_depth = fixed_depth.saturating_sub(1),
                DisplayCommand::StickyBegin { natural_y, sticky_top, max_y } => sticky.push((*natural_y, *sticky_top, *max_y)),
                DisplayCommand::StickyEnd => {
                    sticky.pop();
                }
                DisplayCommand::SolidColor { rect, color } | DisplayCommand::Caret { rect, color } | DisplayCommand::TextSelection { rect, color } => {
                    if visible(rect, ox, oy) {
                        self.fill_rect(sr(rect, ox, oy), *color);
                    }
                }
                DisplayCommand::Border { rect, widths, color } => {
                    if visible(rect, ox, oy) {
                        self.draw_borders(sr(rect, ox, oy), sw(widths), *color);
                    }
                }
                DisplayCommand::RoundedRect { rect, radius, color } => {
                    if visible(rect, ox, oy) {
                        self.fill_rounded_rect(sr(rect, ox, oy), *radius * s, *color);
                    }
                }
                DisplayCommand::RoundedBorder { rect, radius, widths, color } => {
                    if visible(rect, ox, oy) {
                        self.draw_rounded_borders(sr(rect, ox, oy), *radius * s, sw(widths), *color);
                    }
                }
                DisplayCommand::Text { text, origin, color, font_size, font, letter_spacing, underline, rtl } => {
                    let (tx, ty, fs) = ((origin.x + ox) * s, (origin.y + oy) * s, *font_size * s);
                    if ty + fs * 1.6 < 0.0 || ty - fs * 0.4 >= cy1_f || tx >= cw {
                        continue;
                    }
                    self.draw_text(font, text, tx, ty, fs, *color, *letter_spacing * s, *underline, *rtl)?;
                }
                DisplayCommand::Gradient { rect, gradient } => {
                    if visible(rect, ox, oy) {
                        self.fill_gradient(sr(rect, ox, oy), gradient)?;
                    }
                }
                DisplayCommand::TiledGradient { rect, tile_w, tile_h, gradient } => {
                    if visible(rect, ox, oy) {
                        self.fill_tiled_gradient(sr(rect, ox, oy), *tile_w * s, *tile_h * s, gradient)?;
                    }
                }
                DisplayCommand::DrawImage { rect, image } => {
                    if visible(rect, ox, oy) {
                        self.draw_image(sr(rect, ox, oy), image)?;
                    }
                }
                DisplayCommand::PushClip { rect } => self.clips.push(sr(rect, ox, oy)),
                DisplayCommand::PushRoundedClip { rect, radius } => self.clips.push_rounded(sr(rect, ox, oy), *radius * s),
                DisplayCommand::PopClip => self.clips.pop(),
                DisplayCommand::BackdropBlur { .. } => return Err(BuildError::Gpu("backdrop blur is not on the GPU yet".into())),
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
            }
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
            let rows = (self.ramp_data.len() / 1024) as u32;
            self.f.staging.extend_from_slice(&self.ramp_data);
            self.f.uploads.push(Upload {
                image: self.r.ramps.handle,
                from_layout: vk::IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                regions: vec![vk::BufferImageCopy {
                    buffer_offset: offset,
                    image_subresource: vk::ImageSubresourceLayers::color(),
                    image_extent: vk::Extent3D { width: 256, height: rows, depth: 1 },
                    ..Default::default()
                }],
            });
        }
        Ok(self.f)
    }
}
