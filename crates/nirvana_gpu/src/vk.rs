//! Our own minimal Vulkan 1.0 bindings: the handful of types, constants and entry points
//! the renderer uses, laid out exactly as in `vulkan_core.h`, plus a dynamic loader
//! (`LoadLibraryW`/`GetProcAddress` on Windows, `dlopen`/`dlsym` elsewhere) so the
//! engine still starts — and falls back to the CPU painter — on machines without Vulkan.

#![allow(non_camel_case_types, dead_code, clippy::upper_case_acronyms)]

use std::ffi::{CStr, c_char, c_void};

// ------------------------------------------------------------------ handles & scalars

/// Dispatchable handles are pointers.
pub type Instance = usize;
pub type PhysicalDevice = usize;
pub type Device = usize;
pub type Queue = usize;
pub type CommandBuffer = usize;
/// Non-dispatchable handles are 64-bit on every platform.
pub type Handle = u64;
pub type DeviceSize = u64;
pub type Bool32 = u32;
pub type Flags = u32;
pub type VkResult = i32;

pub const NULL: Handle = 0;
pub const SUCCESS: VkResult = 0;
pub const TIMEOUT: VkResult = 2;
pub const INCOMPLETE: VkResult = 5;
pub const SUBOPTIMAL_KHR: VkResult = 1_000_001_003;
pub const ERROR_OUT_OF_DATE_KHR: VkResult = -1_000_001_004;

pub const fn make_api_version(major: u32, minor: u32, patch: u32) -> u32 {
    (major << 22) | (minor << 12) | patch
}
pub const API_VERSION_1_0: u32 = make_api_version(1, 0, 0);
pub const QUEUE_FAMILY_IGNORED: u32 = !0;
pub const SUBPASS_EXTERNAL: u32 = !0;
pub const WHOLE_SIZE: u64 = !0;

// ------------------------------------------------------------------ enums & flags

pub mod st {
    //! `VkStructureType` values.
    pub const APPLICATION_INFO: u32 = 0;
    pub const INSTANCE_CREATE_INFO: u32 = 1;
    pub const DEVICE_QUEUE_CREATE_INFO: u32 = 2;
    pub const DEVICE_CREATE_INFO: u32 = 3;
    pub const SUBMIT_INFO: u32 = 4;
    pub const MEMORY_ALLOCATE_INFO: u32 = 5;
    pub const FENCE_CREATE_INFO: u32 = 8;
    pub const SEMAPHORE_CREATE_INFO: u32 = 9;
    pub const BUFFER_CREATE_INFO: u32 = 12;
    pub const IMAGE_CREATE_INFO: u32 = 14;
    pub const IMAGE_VIEW_CREATE_INFO: u32 = 15;
    pub const SHADER_MODULE_CREATE_INFO: u32 = 16;
    pub const PIPELINE_SHADER_STAGE_CREATE_INFO: u32 = 18;
    pub const PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO: u32 = 19;
    pub const PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO: u32 = 20;
    pub const PIPELINE_VIEWPORT_STATE_CREATE_INFO: u32 = 22;
    pub const PIPELINE_RASTERIZATION_STATE_CREATE_INFO: u32 = 23;
    pub const PIPELINE_MULTISAMPLE_STATE_CREATE_INFO: u32 = 24;
    pub const PIPELINE_COLOR_BLEND_STATE_CREATE_INFO: u32 = 26;
    pub const PIPELINE_DYNAMIC_STATE_CREATE_INFO: u32 = 27;
    pub const GRAPHICS_PIPELINE_CREATE_INFO: u32 = 28;
    pub const PIPELINE_LAYOUT_CREATE_INFO: u32 = 30;
    pub const SAMPLER_CREATE_INFO: u32 = 31;
    pub const DESCRIPTOR_SET_LAYOUT_CREATE_INFO: u32 = 32;
    pub const DESCRIPTOR_POOL_CREATE_INFO: u32 = 33;
    pub const DESCRIPTOR_SET_ALLOCATE_INFO: u32 = 34;
    pub const WRITE_DESCRIPTOR_SET: u32 = 35;
    pub const FRAMEBUFFER_CREATE_INFO: u32 = 37;
    pub const RENDER_PASS_CREATE_INFO: u32 = 38;
    pub const COMMAND_POOL_CREATE_INFO: u32 = 39;
    pub const COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
    pub const COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
    pub const RENDER_PASS_BEGIN_INFO: u32 = 43;
    pub const BUFFER_MEMORY_BARRIER: u32 = 44;
    pub const IMAGE_MEMORY_BARRIER: u32 = 45;
    pub const MEMORY_BARRIER: u32 = 46;
    pub const SWAPCHAIN_CREATE_INFO_KHR: u32 = 1_000_001_000;
    pub const PRESENT_INFO_KHR: u32 = 1_000_001_001;
    pub const ANDROID_SURFACE_CREATE_INFO_KHR: u32 = 1_000_008_000;
}

pub const FORMAT_R8_UNORM: u32 = 9;
pub const FORMAT_R8G8B8A8_UNORM: u32 = 37;
pub const FORMAT_B8G8R8A8_UNORM: u32 = 44;
pub const FORMAT_R16G16B16A16_SFLOAT: u32 = 97;
pub const FORMAT_R32G32B32A32_SFLOAT: u32 = 109;
pub const FORMAT_R32G32B32A32_UINT: u32 = 107;

pub const IMAGE_LAYOUT_UNDEFINED: u32 = 0;
pub const IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL: u32 = 2;
pub const IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL: u32 = 5;
pub const IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL: u32 = 6;
pub const IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL: u32 = 7;
pub const IMAGE_LAYOUT_PRESENT_SRC_KHR: u32 = 1_000_001_002;

pub const BUFFER_USAGE_TRANSFER_SRC: Flags = 0x1;
pub const BUFFER_USAGE_TRANSFER_DST: Flags = 0x2;
pub const BUFFER_USAGE_STORAGE_BUFFER: Flags = 0x20;
pub const BUFFER_USAGE_VERTEX_BUFFER: Flags = 0x80;

pub const IMAGE_USAGE_TRANSFER_SRC: Flags = 0x1;
pub const IMAGE_USAGE_TRANSFER_DST: Flags = 0x2;
pub const IMAGE_USAGE_SAMPLED: Flags = 0x4;
pub const IMAGE_USAGE_COLOR_ATTACHMENT: Flags = 0x10;

pub const MEMORY_PROPERTY_DEVICE_LOCAL: Flags = 0x1;
pub const MEMORY_PROPERTY_HOST_VISIBLE: Flags = 0x2;
pub const MEMORY_PROPERTY_HOST_COHERENT: Flags = 0x4;
pub const MEMORY_PROPERTY_HOST_CACHED: Flags = 0x8;

pub const ACCESS_VERTEX_ATTRIBUTE_READ: Flags = 0x4;
pub const ACCESS_SHADER_READ: Flags = 0x20;
pub const ACCESS_COLOR_ATTACHMENT_READ: Flags = 0x80;
pub const ACCESS_COLOR_ATTACHMENT_WRITE: Flags = 0x100;
pub const ACCESS_TRANSFER_READ: Flags = 0x800;
pub const ACCESS_TRANSFER_WRITE: Flags = 0x1000;
pub const ACCESS_HOST_READ: Flags = 0x2000;
pub const ACCESS_HOST_WRITE: Flags = 0x4000;

pub const STAGE_TOP_OF_PIPE: Flags = 0x1;
pub const STAGE_VERTEX_INPUT: Flags = 0x4;
pub const STAGE_VERTEX_SHADER: Flags = 0x8;
pub const STAGE_FRAGMENT_SHADER: Flags = 0x80;
pub const STAGE_COLOR_ATTACHMENT_OUTPUT: Flags = 0x400;
pub const STAGE_TRANSFER: Flags = 0x1000;
pub const STAGE_BOTTOM_OF_PIPE: Flags = 0x2000;
pub const STAGE_HOST: Flags = 0x4000;

pub const SHADER_STAGE_VERTEX: Flags = 0x1;
pub const SHADER_STAGE_FRAGMENT: Flags = 0x10;

pub const DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER: u32 = 1;
pub const DESCRIPTOR_TYPE_STORAGE_BUFFER: u32 = 7;

pub const QUEUE_GRAPHICS: Flags = 0x1;
pub const IMAGE_ASPECT_COLOR: Flags = 0x1;
pub const IMAGE_TYPE_2D: u32 = 1;
pub const IMAGE_VIEW_TYPE_2D: u32 = 1;
pub const IMAGE_TILING_OPTIMAL: u32 = 0;
pub const SAMPLE_COUNT_1: u32 = 1;
pub const SHARING_MODE_EXCLUSIVE: u32 = 0;
pub const FILTER_NEAREST: u32 = 0;
pub const FILTER_LINEAR: u32 = 1;
pub const COLOR_SPACE_SRGB_NONLINEAR_KHR: u32 = 0;
pub const PRESENT_MODE_FIFO_KHR: u32 = 2;
pub const SURFACE_TRANSFORM_IDENTITY_BIT_KHR: Flags = 0x1;
pub const COMPOSITE_ALPHA_OPAQUE_BIT_KHR: Flags = 0x1;
pub const COMPOSITE_ALPHA_INHERIT_BIT_KHR: Flags = 0x8;
pub const COLOR_COMPONENT_RGB: Flags = 0x7;
pub const SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE: u32 = 2;
pub const ATTACHMENT_LOAD_OP_LOAD: u32 = 0;
pub const ATTACHMENT_LOAD_OP_CLEAR: u32 = 1;
pub const ATTACHMENT_LOAD_OP_DONT_CARE: u32 = 2;
pub const ATTACHMENT_STORE_OP_STORE: u32 = 0;
pub const ATTACHMENT_STORE_OP_DONT_CARE: u32 = 1;
pub const PIPELINE_BIND_POINT_GRAPHICS: u32 = 0;
pub const SUBPASS_CONTENTS_INLINE: u32 = 0;
pub const COMMAND_BUFFER_LEVEL_PRIMARY: u32 = 0;
pub const COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT: Flags = 0x1;
pub const COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER: Flags = 0x2;
pub const FENCE_CREATE_SIGNALED: Flags = 0x1;
pub const PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP: u32 = 4;
pub const POLYGON_MODE_FILL: u32 = 0;
pub const CULL_MODE_NONE: Flags = 0;
pub const FRONT_FACE_COUNTER_CLOCKWISE: u32 = 0;
pub const BLEND_FACTOR_ZERO: u32 = 0;
pub const BLEND_FACTOR_ONE: u32 = 1;
pub const BLEND_FACTOR_SRC_ALPHA: u32 = 6;
pub const BLEND_FACTOR_ONE_MINUS_SRC_ALPHA: u32 = 7;
pub const BLEND_OP_ADD: u32 = 0;
pub const COLOR_COMPONENT_RGBA: Flags = 0xF;
pub const DYNAMIC_STATE_VIEWPORT: u32 = 0;
pub const DYNAMIC_STATE_SCISSOR: u32 = 1;
pub const VERTEX_INPUT_RATE_INSTANCE: u32 = 1;
pub const COMPONENT_SWIZZLE_IDENTITY: u32 = 0;
pub const DESCRIPTOR_POOL_CREATE_FREE_DESCRIPTOR_SET: Flags = 0x1;

pub const PHYSICAL_DEVICE_TYPE_OTHER: u32 = 0;
pub const PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU: u32 = 1;
pub const PHYSICAL_DEVICE_TYPE_DISCRETE_GPU: u32 = 2;
pub const PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU: u32 = 3;
pub const PHYSICAL_DEVICE_TYPE_CPU: u32 = 4;

// ------------------------------------------------------------------ structs

macro_rules! zeroed_default {
    ($($t:ty),* $(,)?) => {
        $(impl Default for $t {
            fn default() -> Self {
                // SAFETY: plain-old-data FFI struct; all-zero is a valid bit pattern
                // (null pointers, zero handles and counts).
                unsafe { std::mem::zeroed() }
            }
        })*
    };
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Extent2D {
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Extent3D {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Offset2D {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Offset3D {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Rect2D {
    pub offset: Offset2D,
    pub extent: Extent2D,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub min_depth: f32,
    pub max_depth: f32,
}

#[repr(C)]
pub struct ApplicationInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub p_application_name: *const c_char,
    pub application_version: u32,
    pub p_engine_name: *const c_char,
    pub engine_version: u32,
    pub api_version: u32,
}

#[repr(C)]
pub struct InstanceCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub p_application_info: *const ApplicationInfo,
    pub enabled_layer_count: u32,
    pub pp_enabled_layer_names: *const *const c_char,
    pub enabled_extension_count: u32,
    pub pp_enabled_extension_names: *const *const c_char,
}

#[repr(C)]
pub struct DeviceQueueCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub queue_family_index: u32,
    pub queue_count: u32,
    pub p_queue_priorities: *const f32,
}

#[repr(C)]
pub struct DeviceCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub queue_create_info_count: u32,
    pub p_queue_create_infos: *const DeviceQueueCreateInfo,
    pub enabled_layer_count: u32,
    pub pp_enabled_layer_names: *const *const c_char,
    pub enabled_extension_count: u32,
    pub pp_enabled_extension_names: *const *const c_char,
    pub p_enabled_features: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct QueueFamilyProperties {
    pub queue_flags: Flags,
    pub queue_count: u32,
    pub timestamp_valid_bits: u32,
    pub min_image_transfer_granularity: Extent3D,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryType {
    pub property_flags: Flags,
    pub heap_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryHeap {
    pub size: DeviceSize,
    pub flags: Flags,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PhysicalDeviceMemoryProperties {
    pub memory_type_count: u32,
    pub memory_types: [MemoryType; 32],
    pub memory_heap_count: u32,
    pub memory_heaps: [MemoryHeap; 16],
}

/// `VkPhysicalDeviceProperties` is 824 bytes on 64-bit targets; we read the leading
/// fields by offset from an oversized, 8-byte aligned buffer instead of spelling out
/// the 100-field limits struct.
#[repr(C, align(8))]
pub struct PhysicalDevicePropertiesRaw(pub [u8; 1024]);

impl PhysicalDevicePropertiesRaw {
    fn u32_at(&self, off: usize) -> u32 {
        u32::from_ne_bytes(self.0[off..off + 4].try_into().expect("4 bytes"))
    }
    pub fn api_version(&self) -> u32 {
        self.u32_at(0)
    }
    pub fn vendor_id(&self) -> u32 {
        self.u32_at(8)
    }
    pub fn device_type(&self) -> u32 {
        self.u32_at(16)
    }
    pub fn device_name(&self) -> String {
        let raw = &self.0[20..276];
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        String::from_utf8_lossy(&raw[..end]).into_owned()
    }
    /// `limits.maxImageDimension2D`: the name (20..276) and pipeline-cache UUID (276..292)
    /// are followed by the limits struct at 296 (8-byte aligned); `maxImageDimension1D` first.
    pub fn max_image_dimension_2d(&self) -> u32 {
        self.u32_at(300)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryRequirements {
    pub size: DeviceSize,
    pub alignment: DeviceSize,
    pub memory_type_bits: u32,
}

#[repr(C)]
pub struct MemoryAllocateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub allocation_size: DeviceSize,
    pub memory_type_index: u32,
}

#[repr(C)]
pub struct BufferCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub size: DeviceSize,
    pub usage: Flags,
    pub sharing_mode: u32,
    pub queue_family_index_count: u32,
    pub p_queue_family_indices: *const u32,
}

#[repr(C)]
pub struct ImageCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub image_type: u32,
    pub format: u32,
    pub extent: Extent3D,
    pub mip_levels: u32,
    pub array_layers: u32,
    pub samples: u32,
    pub tiling: u32,
    pub usage: Flags,
    pub sharing_mode: u32,
    pub queue_family_index_count: u32,
    pub p_queue_family_indices: *const u32,
    pub initial_layout: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ComponentMapping {
    pub r: u32,
    pub g: u32,
    pub b: u32,
    pub a: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ImageSubresourceRange {
    pub aspect_mask: Flags,
    pub base_mip_level: u32,
    pub level_count: u32,
    pub base_array_layer: u32,
    pub layer_count: u32,
}

impl ImageSubresourceRange {
    pub fn color() -> Self {
        Self { aspect_mask: IMAGE_ASPECT_COLOR, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: 1 }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ImageSubresourceLayers {
    pub aspect_mask: Flags,
    pub mip_level: u32,
    pub base_array_layer: u32,
    pub layer_count: u32,
}

impl ImageSubresourceLayers {
    pub fn color() -> Self {
        Self { aspect_mask: IMAGE_ASPECT_COLOR, mip_level: 0, base_array_layer: 0, layer_count: 1 }
    }
}

#[repr(C)]
pub struct ImageViewCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub image: Handle,
    pub view_type: u32,
    pub format: u32,
    pub components: ComponentMapping,
    pub subresource_range: ImageSubresourceRange,
}

#[repr(C)]
pub struct SamplerCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub mag_filter: u32,
    pub min_filter: u32,
    pub mipmap_mode: u32,
    pub address_mode_u: u32,
    pub address_mode_v: u32,
    pub address_mode_w: u32,
    pub mip_lod_bias: f32,
    pub anisotropy_enable: Bool32,
    pub max_anisotropy: f32,
    pub compare_enable: Bool32,
    pub compare_op: u32,
    pub min_lod: f32,
    pub max_lod: f32,
    pub border_color: u32,
    pub unnormalized_coordinates: Bool32,
}

#[repr(C)]
pub struct ShaderModuleCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub code_size: usize,
    pub p_code: *const u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DescriptorSetLayoutBinding {
    pub binding: u32,
    pub descriptor_type: u32,
    pub descriptor_count: u32,
    pub stage_flags: Flags,
    pub p_immutable_samplers: *const Handle,
}

#[repr(C)]
pub struct DescriptorSetLayoutCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub binding_count: u32,
    pub p_bindings: *const DescriptorSetLayoutBinding,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DescriptorPoolSize {
    pub ty: u32,
    pub descriptor_count: u32,
}

#[repr(C)]
pub struct DescriptorPoolCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub max_sets: u32,
    pub pool_size_count: u32,
    pub p_pool_sizes: *const DescriptorPoolSize,
}

#[repr(C)]
pub struct DescriptorSetAllocateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub descriptor_pool: Handle,
    pub descriptor_set_count: u32,
    pub p_set_layouts: *const Handle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DescriptorImageInfo {
    pub sampler: Handle,
    pub image_view: Handle,
    pub image_layout: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DescriptorBufferInfo {
    pub buffer: Handle,
    pub offset: DeviceSize,
    pub range: DeviceSize,
}

#[repr(C)]
pub struct WriteDescriptorSet {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub dst_set: Handle,
    pub dst_binding: u32,
    pub dst_array_element: u32,
    pub descriptor_count: u32,
    pub descriptor_type: u32,
    pub p_image_info: *const DescriptorImageInfo,
    pub p_buffer_info: *const DescriptorBufferInfo,
    pub p_texel_buffer_view: *const Handle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PushConstantRange {
    pub stage_flags: Flags,
    pub offset: u32,
    pub size: u32,
}

#[repr(C)]
pub struct PipelineLayoutCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub set_layout_count: u32,
    pub p_set_layouts: *const Handle,
    pub push_constant_range_count: u32,
    pub p_push_constant_ranges: *const PushConstantRange,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AttachmentDescription {
    pub flags: Flags,
    pub format: u32,
    pub samples: u32,
    pub load_op: u32,
    pub store_op: u32,
    pub stencil_load_op: u32,
    pub stencil_store_op: u32,
    pub initial_layout: u32,
    pub final_layout: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AttachmentReference {
    pub attachment: u32,
    pub layout: u32,
}

#[repr(C)]
pub struct SubpassDescription {
    pub flags: Flags,
    pub pipeline_bind_point: u32,
    pub input_attachment_count: u32,
    pub p_input_attachments: *const AttachmentReference,
    pub color_attachment_count: u32,
    pub p_color_attachments: *const AttachmentReference,
    pub p_resolve_attachments: *const AttachmentReference,
    pub p_depth_stencil_attachment: *const AttachmentReference,
    pub preserve_attachment_count: u32,
    pub p_preserve_attachments: *const u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SubpassDependency {
    pub src_subpass: u32,
    pub dst_subpass: u32,
    pub src_stage_mask: Flags,
    pub dst_stage_mask: Flags,
    pub src_access_mask: Flags,
    pub dst_access_mask: Flags,
    pub dependency_flags: Flags,
}

#[repr(C)]
pub struct RenderPassCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub attachment_count: u32,
    pub p_attachments: *const AttachmentDescription,
    pub subpass_count: u32,
    pub p_subpasses: *const SubpassDescription,
    pub dependency_count: u32,
    pub p_dependencies: *const SubpassDependency,
}

#[repr(C)]
pub struct FramebufferCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub render_pass: Handle,
    pub attachment_count: u32,
    pub p_attachments: *const Handle,
    pub width: u32,
    pub height: u32,
    pub layers: u32,
}

#[repr(C)]
pub struct PipelineShaderStageCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub stage: Flags,
    pub module: Handle,
    pub p_name: *const c_char,
    pub p_specialization_info: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VertexInputBindingDescription {
    pub binding: u32,
    pub stride: u32,
    pub input_rate: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VertexInputAttributeDescription {
    pub location: u32,
    pub binding: u32,
    pub format: u32,
    pub offset: u32,
}

#[repr(C)]
pub struct PipelineVertexInputStateCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub vertex_binding_description_count: u32,
    pub p_vertex_binding_descriptions: *const VertexInputBindingDescription,
    pub vertex_attribute_description_count: u32,
    pub p_vertex_attribute_descriptions: *const VertexInputAttributeDescription,
}

#[repr(C)]
pub struct PipelineInputAssemblyStateCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub topology: u32,
    pub primitive_restart_enable: Bool32,
}

#[repr(C)]
pub struct PipelineViewportStateCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub viewport_count: u32,
    pub p_viewports: *const Viewport,
    pub scissor_count: u32,
    pub p_scissors: *const Rect2D,
}

#[repr(C)]
pub struct PipelineRasterizationStateCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub depth_clamp_enable: Bool32,
    pub rasterizer_discard_enable: Bool32,
    pub polygon_mode: u32,
    pub cull_mode: Flags,
    pub front_face: u32,
    pub depth_bias_enable: Bool32,
    pub depth_bias_constant_factor: f32,
    pub depth_bias_clamp: f32,
    pub depth_bias_slope_factor: f32,
    pub line_width: f32,
}

#[repr(C)]
pub struct PipelineMultisampleStateCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub rasterization_samples: u32,
    pub sample_shading_enable: Bool32,
    pub min_sample_shading: f32,
    pub p_sample_mask: *const u32,
    pub alpha_to_coverage_enable: Bool32,
    pub alpha_to_one_enable: Bool32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PipelineColorBlendAttachmentState {
    pub blend_enable: Bool32,
    pub src_color_blend_factor: u32,
    pub dst_color_blend_factor: u32,
    pub color_blend_op: u32,
    pub src_alpha_blend_factor: u32,
    pub dst_alpha_blend_factor: u32,
    pub alpha_blend_op: u32,
    pub color_write_mask: Flags,
}

#[repr(C)]
pub struct PipelineColorBlendStateCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub logic_op_enable: Bool32,
    pub logic_op: u32,
    pub attachment_count: u32,
    pub p_attachments: *const PipelineColorBlendAttachmentState,
    pub blend_constants: [f32; 4],
}

#[repr(C)]
pub struct PipelineDynamicStateCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub dynamic_state_count: u32,
    pub p_dynamic_states: *const u32,
}

#[repr(C)]
pub struct GraphicsPipelineCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub stage_count: u32,
    pub p_stages: *const PipelineShaderStageCreateInfo,
    pub p_vertex_input_state: *const PipelineVertexInputStateCreateInfo,
    pub p_input_assembly_state: *const PipelineInputAssemblyStateCreateInfo,
    pub p_tessellation_state: *const c_void,
    pub p_viewport_state: *const PipelineViewportStateCreateInfo,
    pub p_rasterization_state: *const PipelineRasterizationStateCreateInfo,
    pub p_multisample_state: *const PipelineMultisampleStateCreateInfo,
    pub p_depth_stencil_state: *const c_void,
    pub p_color_blend_state: *const PipelineColorBlendStateCreateInfo,
    pub p_dynamic_state: *const PipelineDynamicStateCreateInfo,
    pub layout: Handle,
    pub render_pass: Handle,
    pub subpass: u32,
    pub base_pipeline_handle: Handle,
    pub base_pipeline_index: i32,
}

#[repr(C)]
pub struct CommandPoolCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub queue_family_index: u32,
}

#[repr(C)]
pub struct CommandBufferAllocateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub command_pool: Handle,
    pub level: u32,
    pub command_buffer_count: u32,
}

#[repr(C)]
pub struct CommandBufferBeginInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub p_inheritance_info: *const c_void,
}

/// `VkClearValue` is a 16-byte union; we only clear colour attachments with floats.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ClearValue {
    pub color: [f32; 4],
}

#[repr(C)]
pub struct RenderPassBeginInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub render_pass: Handle,
    pub framebuffer: Handle,
    pub render_area: Rect2D,
    pub clear_value_count: u32,
    pub p_clear_values: *const ClearValue,
}

#[repr(C)]
pub struct FenceCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
}

#[repr(C)]
pub struct SubmitInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub wait_semaphore_count: u32,
    pub p_wait_semaphores: *const Handle,
    pub p_wait_dst_stage_mask: *const Flags,
    pub command_buffer_count: u32,
    pub p_command_buffers: *const CommandBuffer,
    pub signal_semaphore_count: u32,
    pub p_signal_semaphores: *const Handle,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct BufferImageCopy {
    pub buffer_offset: DeviceSize,
    pub buffer_row_length: u32,
    pub buffer_image_height: u32,
    pub image_subresource: ImageSubresourceLayers,
    pub image_offset: Offset3D,
    pub image_extent: Extent3D,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct BufferCopy {
    pub src_offset: DeviceSize,
    pub dst_offset: DeviceSize,
    pub size: DeviceSize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ImageCopy {
    pub src_subresource: ImageSubresourceLayers,
    pub src_offset: Offset3D,
    pub dst_subresource: ImageSubresourceLayers,
    pub dst_offset: Offset3D,
    pub extent: Extent3D,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ImageBlit {
    pub src_subresource: ImageSubresourceLayers,
    pub src_offsets: [Offset3D; 2],
    pub dst_subresource: ImageSubresourceLayers,
    pub dst_offsets: [Offset3D; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExtensionProperties {
    pub extension_name: [c_char; 256],
    pub spec_version: u32,
}

#[repr(C)]
pub struct SemaphoreCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SurfaceCapabilitiesKHR {
    pub min_image_count: u32,
    pub max_image_count: u32,
    pub current_extent: Extent2D,
    pub min_image_extent: Extent2D,
    pub max_image_extent: Extent2D,
    pub max_image_array_layers: u32,
    pub supported_transforms: Flags,
    pub current_transform: Flags,
    pub supported_composite_alpha: Flags,
    pub supported_usage_flags: Flags,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SurfaceFormatKHR {
    pub format: u32,
    pub color_space: u32,
}

#[repr(C)]
pub struct SwapchainCreateInfoKHR {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub surface: Handle,
    pub min_image_count: u32,
    pub image_format: u32,
    pub image_color_space: u32,
    pub image_extent: Extent2D,
    pub image_array_layers: u32,
    pub image_usage: Flags,
    pub image_sharing_mode: u32,
    pub queue_family_index_count: u32,
    pub p_queue_family_indices: *const u32,
    pub pre_transform: Flags,
    pub composite_alpha: Flags,
    pub present_mode: u32,
    pub clipped: Bool32,
    pub old_swapchain: Handle,
}

#[repr(C)]
pub struct PresentInfoKHR {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub wait_semaphore_count: u32,
    pub p_wait_semaphores: *const Handle,
    pub swapchain_count: u32,
    pub p_swapchains: *const Handle,
    pub p_image_indices: *const u32,
    pub p_results: *mut VkResult,
}

#[repr(C)]
pub struct AndroidSurfaceCreateInfoKHR {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: Flags,
    pub window: *mut c_void,
}

#[repr(C)]
pub struct MemoryBarrier {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub src_access_mask: Flags,
    pub dst_access_mask: Flags,
}

#[repr(C)]
pub struct ImageMemoryBarrier {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub src_access_mask: Flags,
    pub dst_access_mask: Flags,
    pub old_layout: u32,
    pub new_layout: u32,
    pub src_queue_family_index: u32,
    pub dst_queue_family_index: u32,
    pub image: Handle,
    pub subresource_range: ImageSubresourceRange,
}

zeroed_default!(
    ApplicationInfo,
    InstanceCreateInfo,
    DeviceQueueCreateInfo,
    DeviceCreateInfo,
    MemoryAllocateInfo,
    BufferCreateInfo,
    ImageCreateInfo,
    ImageViewCreateInfo,
    SamplerCreateInfo,
    ShaderModuleCreateInfo,
    DescriptorSetLayoutCreateInfo,
    DescriptorPoolCreateInfo,
    DescriptorSetAllocateInfo,
    WriteDescriptorSet,
    PipelineLayoutCreateInfo,
    SubpassDescription,
    RenderPassCreateInfo,
    FramebufferCreateInfo,
    PipelineShaderStageCreateInfo,
    PipelineVertexInputStateCreateInfo,
    PipelineInputAssemblyStateCreateInfo,
    PipelineViewportStateCreateInfo,
    PipelineRasterizationStateCreateInfo,
    PipelineMultisampleStateCreateInfo,
    PipelineColorBlendStateCreateInfo,
    PipelineDynamicStateCreateInfo,
    GraphicsPipelineCreateInfo,
    CommandPoolCreateInfo,
    CommandBufferAllocateInfo,
    CommandBufferBeginInfo,
    RenderPassBeginInfo,
    FenceCreateInfo,
    SemaphoreCreateInfo,
    ExtensionProperties,
    SwapchainCreateInfoKHR,
    PresentInfoKHR,
    AndroidSurfaceCreateInfoKHR,
    SubmitInfo,
    MemoryBarrier,
    ImageMemoryBarrier,
);

// Layout checks against the C headers (64-bit targets).
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::size_of;
    assert!(size_of::<PhysicalDeviceMemoryProperties>() == 520);
    assert!(size_of::<QueueFamilyProperties>() == 24);
    assert!(size_of::<MemoryRequirements>() == 24);
    assert!(size_of::<ImageCreateInfo>() == 88);
    assert!(size_of::<GraphicsPipelineCreateInfo>() == 144);
    assert!(size_of::<WriteDescriptorSet>() == 64);
    assert!(size_of::<ImageMemoryBarrier>() == 72);
    assert!(size_of::<BufferImageCopy>() == 56);
    assert!(size_of::<SamplerCreateInfo>() == 80);
    assert!(size_of::<RenderPassBeginInfo>() == 64);
    assert!(size_of::<SubmitInfo>() == 72);
    assert!(size_of::<PipelineRasterizationStateCreateInfo>() == 64);
    assert!(size_of::<PipelineColorBlendStateCreateInfo>() == 56);
    assert!(size_of::<SubpassDescription>() == 72);
    assert!(size_of::<ImageViewCreateInfo>() == 80);
    assert!(size_of::<ExtensionProperties>() == 260);
    assert!(size_of::<SurfaceCapabilitiesKHR>() == 52);
    assert!(size_of::<SwapchainCreateInfoKHR>() == 104);
    assert!(size_of::<PresentInfoKHR>() == 64);
    assert!(size_of::<AndroidSurfaceCreateInfoKHR>() == 32);
    assert!(size_of::<ImageBlit>() == 80);
};

// ------------------------------------------------------------------ function tables

pub type VoidFn = unsafe extern "system" fn();
pub type GetInstanceProcAddr = unsafe extern "system" fn(Instance, *const c_char) -> Option<VoidFn>;
type Alloc = *const c_void;

macro_rules! fn_table {
    ($table:ident { $($field:ident = $sym:literal : fn($($arg:ty),*) $(-> $ret:ty)?;)* }) => {
        pub struct $table {
            $(pub $field: unsafe extern "system" fn($($arg),*) $(-> $ret)?,)*
        }
        impl $table {
            /// Resolves every entry point through `get`.
            ///
            /// # Safety
            /// `get` must return pointers to Vulkan functions with exactly these
            /// signatures (the Vulkan loader's contract for these names).
            pub unsafe fn load(mut get: impl FnMut(&CStr) -> Option<VoidFn>) -> Result<Self, String> {
                Ok(Self {
                    $($field: {
                        let name = CStr::from_bytes_with_nul(concat!($sym, "\0").as_bytes()).expect("nul");
                        let f = get(name).ok_or_else(|| format!("missing Vulkan function {}", $sym))?;
                        // SAFETY: the loader returned this symbol for this exact name.
                        unsafe { std::mem::transmute::<VoidFn, unsafe extern "system" fn($($arg),*) $(-> $ret)?>(f) }
                    },)*
                })
            }
        }
    };
}

fn_table!(EntryFns {
    create_instance = "vkCreateInstance": fn(*const InstanceCreateInfo, Alloc, *mut Instance) -> VkResult;
    enumerate_instance_extension_properties = "vkEnumerateInstanceExtensionProperties": fn(*const c_char, *mut u32, *mut ExtensionProperties) -> VkResult;
});

fn_table!(InstanceFns {
    destroy_instance = "vkDestroyInstance": fn(Instance, Alloc);
    enumerate_physical_devices = "vkEnumeratePhysicalDevices": fn(Instance, *mut u32, *mut PhysicalDevice) -> VkResult;
    enumerate_device_extension_properties = "vkEnumerateDeviceExtensionProperties": fn(PhysicalDevice, *const c_char, *mut u32, *mut ExtensionProperties) -> VkResult;
    get_physical_device_properties = "vkGetPhysicalDeviceProperties": fn(PhysicalDevice, *mut PhysicalDevicePropertiesRaw);
    get_physical_device_queue_family_properties = "vkGetPhysicalDeviceQueueFamilyProperties": fn(PhysicalDevice, *mut u32, *mut QueueFamilyProperties);
    get_physical_device_memory_properties = "vkGetPhysicalDeviceMemoryProperties": fn(PhysicalDevice, *mut PhysicalDeviceMemoryProperties);
    create_device = "vkCreateDevice": fn(PhysicalDevice, *const DeviceCreateInfo, Alloc, *mut Device) -> VkResult;
    get_device_proc_addr = "vkGetDeviceProcAddr": fn(Device, *const c_char) -> Option<VoidFn>;
});

fn_table!(WsiInstanceFns {
    destroy_surface_khr = "vkDestroySurfaceKHR": fn(Instance, Handle, Alloc);
    get_physical_device_surface_support_khr = "vkGetPhysicalDeviceSurfaceSupportKHR": fn(PhysicalDevice, u32, Handle, *mut Bool32) -> VkResult;
    get_physical_device_surface_capabilities_khr = "vkGetPhysicalDeviceSurfaceCapabilitiesKHR": fn(PhysicalDevice, Handle, *mut SurfaceCapabilitiesKHR) -> VkResult;
    get_physical_device_surface_formats_khr = "vkGetPhysicalDeviceSurfaceFormatsKHR": fn(PhysicalDevice, Handle, *mut u32, *mut SurfaceFormatKHR) -> VkResult;
});

pub type CreateAndroidSurfaceKhr =
    unsafe extern "system" fn(Instance, *const AndroidSurfaceCreateInfoKHR, Alloc, *mut Handle) -> VkResult;

fn_table!(DeviceFns {
    destroy_device = "vkDestroyDevice": fn(Device, Alloc);
    get_device_queue = "vkGetDeviceQueue": fn(Device, u32, u32, *mut Queue);
    device_wait_idle = "vkDeviceWaitIdle": fn(Device) -> VkResult;
    queue_submit = "vkQueueSubmit": fn(Queue, u32, *const SubmitInfo, Handle) -> VkResult;
    create_fence = "vkCreateFence": fn(Device, *const FenceCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_fence = "vkDestroyFence": fn(Device, Handle, Alloc);
    wait_for_fences = "vkWaitForFences": fn(Device, u32, *const Handle, Bool32, u64) -> VkResult;
    reset_fences = "vkResetFences": fn(Device, u32, *const Handle) -> VkResult;
    create_semaphore = "vkCreateSemaphore": fn(Device, *const SemaphoreCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_semaphore = "vkDestroySemaphore": fn(Device, Handle, Alloc);
    allocate_memory = "vkAllocateMemory": fn(Device, *const MemoryAllocateInfo, Alloc, *mut Handle) -> VkResult;
    free_memory = "vkFreeMemory": fn(Device, Handle, Alloc);
    map_memory = "vkMapMemory": fn(Device, Handle, DeviceSize, DeviceSize, Flags, *mut *mut c_void) -> VkResult;
    unmap_memory = "vkUnmapMemory": fn(Device, Handle);
    create_buffer = "vkCreateBuffer": fn(Device, *const BufferCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_buffer = "vkDestroyBuffer": fn(Device, Handle, Alloc);
    get_buffer_memory_requirements = "vkGetBufferMemoryRequirements": fn(Device, Handle, *mut MemoryRequirements);
    bind_buffer_memory = "vkBindBufferMemory": fn(Device, Handle, Handle, DeviceSize) -> VkResult;
    create_image = "vkCreateImage": fn(Device, *const ImageCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_image = "vkDestroyImage": fn(Device, Handle, Alloc);
    get_image_memory_requirements = "vkGetImageMemoryRequirements": fn(Device, Handle, *mut MemoryRequirements);
    bind_image_memory = "vkBindImageMemory": fn(Device, Handle, Handle, DeviceSize) -> VkResult;
    create_image_view = "vkCreateImageView": fn(Device, *const ImageViewCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_image_view = "vkDestroyImageView": fn(Device, Handle, Alloc);
    create_sampler = "vkCreateSampler": fn(Device, *const SamplerCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_sampler = "vkDestroySampler": fn(Device, Handle, Alloc);
    create_shader_module = "vkCreateShaderModule": fn(Device, *const ShaderModuleCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_shader_module = "vkDestroyShaderModule": fn(Device, Handle, Alloc);
    create_descriptor_set_layout = "vkCreateDescriptorSetLayout": fn(Device, *const DescriptorSetLayoutCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_descriptor_set_layout = "vkDestroyDescriptorSetLayout": fn(Device, Handle, Alloc);
    create_descriptor_pool = "vkCreateDescriptorPool": fn(Device, *const DescriptorPoolCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_descriptor_pool = "vkDestroyDescriptorPool": fn(Device, Handle, Alloc);
    reset_descriptor_pool = "vkResetDescriptorPool": fn(Device, Handle, Flags) -> VkResult;
    allocate_descriptor_sets = "vkAllocateDescriptorSets": fn(Device, *const DescriptorSetAllocateInfo, *mut Handle) -> VkResult;
    free_descriptor_sets = "vkFreeDescriptorSets": fn(Device, Handle, u32, *const Handle) -> VkResult;
    update_descriptor_sets = "vkUpdateDescriptorSets": fn(Device, u32, *const WriteDescriptorSet, u32, *const c_void);
    create_pipeline_layout = "vkCreatePipelineLayout": fn(Device, *const PipelineLayoutCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_pipeline_layout = "vkDestroyPipelineLayout": fn(Device, Handle, Alloc);
    create_graphics_pipelines = "vkCreateGraphicsPipelines": fn(Device, Handle, u32, *const GraphicsPipelineCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_pipeline = "vkDestroyPipeline": fn(Device, Handle, Alloc);
    create_render_pass = "vkCreateRenderPass": fn(Device, *const RenderPassCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_render_pass = "vkDestroyRenderPass": fn(Device, Handle, Alloc);
    create_framebuffer = "vkCreateFramebuffer": fn(Device, *const FramebufferCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_framebuffer = "vkDestroyFramebuffer": fn(Device, Handle, Alloc);
    create_command_pool = "vkCreateCommandPool": fn(Device, *const CommandPoolCreateInfo, Alloc, *mut Handle) -> VkResult;
    destroy_command_pool = "vkDestroyCommandPool": fn(Device, Handle, Alloc);
    allocate_command_buffers = "vkAllocateCommandBuffers": fn(Device, *const CommandBufferAllocateInfo, *mut CommandBuffer) -> VkResult;
    begin_command_buffer = "vkBeginCommandBuffer": fn(CommandBuffer, *const CommandBufferBeginInfo) -> VkResult;
    end_command_buffer = "vkEndCommandBuffer": fn(CommandBuffer) -> VkResult;
    reset_command_buffer = "vkResetCommandBuffer": fn(CommandBuffer, Flags) -> VkResult;
    cmd_begin_render_pass = "vkCmdBeginRenderPass": fn(CommandBuffer, *const RenderPassBeginInfo, u32);
    cmd_end_render_pass = "vkCmdEndRenderPass": fn(CommandBuffer);
    cmd_bind_pipeline = "vkCmdBindPipeline": fn(CommandBuffer, u32, Handle);
    cmd_bind_vertex_buffers = "vkCmdBindVertexBuffers": fn(CommandBuffer, u32, u32, *const Handle, *const DeviceSize);
    cmd_bind_descriptor_sets = "vkCmdBindDescriptorSets": fn(CommandBuffer, u32, Handle, u32, u32, *const Handle, u32, *const u32);
    cmd_push_constants = "vkCmdPushConstants": fn(CommandBuffer, Handle, Flags, u32, u32, *const c_void);
    cmd_set_viewport = "vkCmdSetViewport": fn(CommandBuffer, u32, u32, *const Viewport);
    cmd_set_scissor = "vkCmdSetScissor": fn(CommandBuffer, u32, u32, *const Rect2D);
    cmd_draw = "vkCmdDraw": fn(CommandBuffer, u32, u32, u32, u32);
    cmd_pipeline_barrier = "vkCmdPipelineBarrier": fn(CommandBuffer, Flags, Flags, Flags, u32, *const MemoryBarrier, u32, *const c_void, u32, *const ImageMemoryBarrier);
    cmd_copy_buffer_to_image = "vkCmdCopyBufferToImage": fn(CommandBuffer, Handle, Handle, u32, u32, *const BufferImageCopy);
    cmd_copy_image_to_buffer = "vkCmdCopyImageToBuffer": fn(CommandBuffer, Handle, u32, Handle, u32, *const BufferImageCopy);
    cmd_copy_image = "vkCmdCopyImage": fn(CommandBuffer, Handle, u32, Handle, u32, u32, *const ImageCopy);
    cmd_blit_image = "vkCmdBlitImage": fn(CommandBuffer, Handle, u32, Handle, u32, u32, *const ImageBlit, u32);
});

fn_table!(WsiDeviceFns {
    create_swapchain_khr = "vkCreateSwapchainKHR": fn(Device, *const SwapchainCreateInfoKHR, Alloc, *mut Handle) -> VkResult;
    destroy_swapchain_khr = "vkDestroySwapchainKHR": fn(Device, Handle, Alloc);
    get_swapchain_images_khr = "vkGetSwapchainImagesKHR": fn(Device, Handle, *mut u32, *mut Handle) -> VkResult;
    acquire_next_image_khr = "vkAcquireNextImageKHR": fn(Device, Handle, u64, Handle, Handle, *mut u32) -> VkResult;
    queue_present_khr = "vkQueuePresentKHR": fn(Queue, *const PresentInfoKHR) -> VkResult;
});

// ------------------------------------------------------------------ library loading

/// The process-lifetime Vulkan loader library (never unloaded).
pub struct Library {
    pub get_instance_proc_addr: GetInstanceProcAddr,
}

#[cfg(windows)]
mod sys {
    use std::ffi::{c_char, c_void};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    pub fn open() -> *mut c_void {
        let name: Vec<u16> = "vulkan-1.dll".encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: NUL-terminated wide string; LoadLibraryW has no other preconditions.
        unsafe { LoadLibraryW(name.as_ptr()) }
    }
    pub fn sym(lib: *mut c_void, name: &std::ffi::CStr) -> *mut c_void {
        // SAFETY: `lib` is a module handle returned by LoadLibraryW; `name` is NUL-terminated.
        unsafe { GetProcAddress(lib, name.as_ptr()) }
    }
}

#[cfg(unix)]
mod sys {
    use std::ffi::{c_char, c_int, c_void};
    #[cfg_attr(not(target_os = "macos"), link(name = "dl"))]
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    const RTLD_NOW: c_int = 2;
    pub fn open() -> *mut c_void {
        let names: &[&[u8]] = if cfg!(target_os = "android") {
            &[b"libvulkan.so\0"]
        } else if cfg!(target_os = "macos") {
            &[b"libvulkan.1.dylib\0", b"libMoltenVK.dylib\0"]
        } else {
            &[b"libvulkan.so.1\0", b"libvulkan.so\0"]
        };
        for n in names {
            // SAFETY: NUL-terminated library name.
            let h = unsafe { dlopen(n.as_ptr().cast(), RTLD_NOW) };
            if !h.is_null() {
                return h;
            }
        }
        std::ptr::null_mut()
    }
    pub fn sym(lib: *mut c_void, name: &std::ffi::CStr) -> *mut c_void {
        // SAFETY: `lib` came from dlopen; `name` is NUL-terminated.
        unsafe { dlsym(lib, name.as_ptr()) }
    }
}

impl Library {
    pub fn open() -> Result<Self, String> {
        let lib = sys::open();
        if lib.is_null() {
            return Err("Vulkan loader library not found".into());
        }
        let p = sys::sym(lib, c"vkGetInstanceProcAddr");
        if p.is_null() {
            return Err("vkGetInstanceProcAddr not exported".into());
        }
        // SAFETY: the Vulkan loader exports vkGetInstanceProcAddr with this signature.
        let get_instance_proc_addr = unsafe { std::mem::transmute::<*mut c_void, GetInstanceProcAddr>(p) };
        Ok(Self { get_instance_proc_addr })
    }
}

pub fn check(r: VkResult, what: &str) -> Result<(), String> {
    if r == SUCCESS { Ok(()) } else { Err(format!("{what} failed (VkResult {r})")) }
}
