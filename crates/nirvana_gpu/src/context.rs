//! Vulkan instance/device setup and small RAII wrappers for buffers and images.

use crate::vk::{self, DeviceFns, Handle, InstanceFns, WsiDeviceFns, WsiInstanceFns};
use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};

/// Optional WSI entry points when Vulkan surface/swapchain extensions are present.
pub(crate) struct Wsi {
    pub inst: WsiInstanceFns,
    pub dev: WsiDeviceFns,
    pub create_android_surface: Option<vk::CreateAndroidSurfaceKhr>,
}

/// An initialised Vulkan device with one graphics queue.
pub struct Gpu {
    _lib: vk::Library,
    pub(crate) instance: vk::Instance,
    pub(crate) ifn: InstanceFns,
    pub(crate) physical_device: vk::PhysicalDevice,
    pub(crate) device: vk::Device,
    pub(crate) d: DeviceFns,
    pub(crate) queue: vk::Queue,
    pub(crate) queue_family: u32,
    pub(crate) wsi: Option<Wsi>,
    mem: vk::PhysicalDeviceMemoryProperties,
    /// Adapter name as reported by the driver.
    pub name: String,
    /// `VkPhysicalDeviceType` (1 integrated, 2 discrete, 3 virtual, 4 CPU).
    pub device_type: u32,
    pub max_image_dimension: u32,
}

// SAFETY: Vulkan handles may be used from any thread as long as externally synchronised;
// `Gpu` is only driven through `&mut` access by its owner (the renderer).
unsafe impl Send for Gpu {}

impl Gpu {
    /// Opens the Vulkan loader and creates a device. `NIRVANA_GPU_ADAPTER=<n>` picks the
    /// n-th adapter; otherwise discrete beats integrated beats virtual, and software
    /// (CPU) adapters are used only when nothing else exists.
    pub fn new() -> Result<Self, String> {
        let lib = vk::Library::open()?;
        let gipa = lib.get_instance_proc_addr;
        // SAFETY: global commands are resolved with a null instance, per the spec.
        let entry = unsafe { vk::EntryFns::load(|n| gipa(0, n.as_ptr()))? };
        let inst_exts = available_instance_exts(&entry);
        let want_surf = ext_supported(&inst_exts, c"VK_KHR_surface");
        let want_android_surf = cfg!(target_os = "android") && ext_supported(&inst_exts, c"VK_KHR_android_surface");
        let mut enabled_inst_exts: Vec<*const c_char> = Vec::new();
        if want_surf {
            enabled_inst_exts.push(c"VK_KHR_surface".as_ptr());
            if want_android_surf {
                enabled_inst_exts.push(c"VK_KHR_android_surface".as_ptr());
            }
        }
        let app = vk::ApplicationInfo {
            s_type: vk::st::APPLICATION_INFO,
            p_application_name: c"Nirvana".as_ptr(),
            p_engine_name: c"Nirvana GPU".as_ptr(),
            api_version: vk::API_VERSION_1_0,
            ..Default::default()
        };
        let ici = vk::InstanceCreateInfo {
            s_type: vk::st::INSTANCE_CREATE_INFO,
            p_application_info: &app,
            enabled_extension_count: enabled_inst_exts.len() as u32,
            pp_enabled_extension_names: if enabled_inst_exts.is_empty() { null() } else { enabled_inst_exts.as_ptr() },
            ..Default::default()
        };
        let mut instance = 0;
        // SAFETY: valid create info; out pointer is a local.
        vk::check(unsafe { (entry.create_instance)(&ici, null(), &mut instance) }, "vkCreateInstance")?;
        // SAFETY: instance-level commands resolved with the instance just created.
        let ifn = unsafe { InstanceFns::load(|n| gipa(instance, n.as_ptr())) }?;
        let fail = |ifn: &InstanceFns, e: String| -> String {
            // SAFETY: nothing else references the instance yet.
            unsafe { (ifn.destroy_instance)(instance, null()) };
            e
        };
        let (phys, props, family) = match pick_adapter(&ifn, instance) {
            Ok(v) => v,
            Err(e) => return Err(fail(&ifn, e)),
        };
        let dev_exts = available_device_exts(&ifn, phys);
        let use_swapchain = want_surf && ext_supported(&dev_exts, c"VK_KHR_swapchain");
        let swapchain_ext = [c"VK_KHR_swapchain".as_ptr()];
        let priority = 1.0f32;
        let qci = vk::DeviceQueueCreateInfo {
            s_type: vk::st::DEVICE_QUEUE_CREATE_INFO,
            queue_family_index: family,
            queue_count: 1,
            p_queue_priorities: &priority,
            ..Default::default()
        };
        let dci = vk::DeviceCreateInfo {
            s_type: vk::st::DEVICE_CREATE_INFO,
            queue_create_info_count: 1,
            p_queue_create_infos: &qci,
            enabled_extension_count: if use_swapchain { 1 } else { 0 },
            pp_enabled_extension_names: if use_swapchain { swapchain_ext.as_ptr() } else { null() },
            ..Default::default()
        };
        let mut device = 0;
        // SAFETY: valid physical device and create info.
        let r = unsafe { (ifn.create_device)(phys, &dci, null(), &mut device) };
        if let Err(e) = vk::check(r, "vkCreateDevice") {
            return Err(fail(&ifn, e));
        }
        let gdpa = ifn.get_device_proc_addr;
        // SAFETY: device-level commands resolved through vkGetDeviceProcAddr.
        let d = match unsafe { DeviceFns::load(|n| gdpa(device, n.as_ptr())) } {
            Ok(d) => d,
            Err(e) => {
                // SAFETY: device created above, no external refs.
                unsafe { (ifn.destroy_instance)(instance, null()) };
                return Err(e);
            }
        };
        let wsi = if use_swapchain {
            // SAFETY: WSI extensions were explicitly enabled on instance and device.
            unsafe {
                match (
                    WsiInstanceFns::load(|n| gipa(instance, n.as_ptr())),
                    WsiDeviceFns::load(|n| gdpa(device, n.as_ptr())),
                ) {
                    (Ok(inst), Ok(dev)) => {
                        let create_android_surface = if want_android_surf {
                            gipa(instance, c"vkCreateAndroidSurfaceKHR".as_ptr()).map(|f| {
                                std::mem::transmute::<vk::VoidFn, vk::CreateAndroidSurfaceKhr>(f)
                            })
                        } else {
                            None
                        };
                        Some(Wsi { inst, dev, create_android_surface })
                    }
                    _ => None,
                }
            }
        } else {
            None
        };
        let mut queue = 0;
        let mut mem: vk::PhysicalDeviceMemoryProperties = unsafe { std::mem::zeroed() };
        // SAFETY: family/index exist (we requested one queue in `family`).
        unsafe {
            (d.get_device_queue)(device, family, 0, &mut queue);
            (ifn.get_physical_device_memory_properties)(phys, &mut mem);
        }
        Ok(Self {
            _lib: lib,
            instance,
            ifn,
            physical_device: phys,
            device,
            d,
            queue,
            queue_family: family,
            wsi,
            mem,
            name: props.device_name(),
            device_type: props.device_type(),
            max_image_dimension: props.max_image_dimension_2d().max(4096),
        })
    }

    fn memory_type(&self, bits: u32, want: vk::Flags) -> Option<u32> {
        (0..self.mem.memory_type_count).find(|&i| bits & (1 << i) != 0 && self.mem.memory_types[i as usize].property_flags & want == want)
    }

    fn allocate(&self, req: vk::MemoryRequirements, prefs: &[vk::Flags]) -> Result<(Handle, vk::Flags), String> {
        let (index, flags) = prefs
            .iter()
            .find_map(|&p| self.memory_type(req.memory_type_bits, p).map(|i| (i, self.mem.memory_types[i as usize].property_flags)))
            .ok_or("no suitable GPU memory type")?;
        let info = vk::MemoryAllocateInfo { s_type: vk::st::MEMORY_ALLOCATE_INFO, allocation_size: req.size, memory_type_index: index, ..Default::default() };
        let mut memory = 0;
        // SAFETY: valid allocate info for this device.
        vk::check(unsafe { (self.d.allocate_memory)(self.device, &info, null(), &mut memory) }, "vkAllocateMemory")?;
        Ok((memory, flags))
    }

    /// A buffer; host-visible ones are persistently mapped.
    pub fn buffer(&self, size: u64, usage: vk::Flags, host: bool) -> Result<Buffer, String> {
        let size = size.max(16);
        let info = vk::BufferCreateInfo { s_type: vk::st::BUFFER_CREATE_INFO, size, usage, sharing_mode: vk::SHARING_MODE_EXCLUSIVE, ..Default::default() };
        let mut handle = 0;
        // SAFETY: valid create info.
        vk::check(unsafe { (self.d.create_buffer)(self.device, &info, null(), &mut handle) }, "vkCreateBuffer")?;
        let mut req = vk::MemoryRequirements::default();
        // SAFETY: `handle` is a live buffer.
        unsafe { (self.d.get_buffer_memory_requirements)(self.device, handle, &mut req) };
        let prefs: &[vk::Flags] = if host {
            &[
                vk::MEMORY_PROPERTY_HOST_VISIBLE | vk::MEMORY_PROPERTY_HOST_COHERENT | vk::MEMORY_PROPERTY_HOST_CACHED,
                vk::MEMORY_PROPERTY_HOST_VISIBLE | vk::MEMORY_PROPERTY_HOST_COHERENT,
            ]
        } else {
            &[vk::MEMORY_PROPERTY_DEVICE_LOCAL, 0]
        };
        let (memory, _) = match self.allocate(req, prefs) {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: unused buffer.
                unsafe { (self.d.destroy_buffer)(self.device, handle, null()) };
                return Err(e);
            }
        };
        let mut mapped: *mut c_void = null_mut();
        // SAFETY: memory satisfies `req`; mapping a host-visible allocation whole.
        unsafe {
            vk::check((self.d.bind_buffer_memory)(self.device, handle, memory, 0), "vkBindBufferMemory")?;
            if host {
                vk::check((self.d.map_memory)(self.device, memory, 0, vk::WHOLE_SIZE, 0, &mut mapped), "vkMapMemory")?;
            }
        }
        Ok(Buffer { handle, memory, size, mapped: mapped.cast() })
    }

    /// A device-local 2D image with a colour view.
    pub fn image(&self, width: u32, height: u32, format: u32, usage: vk::Flags) -> Result<Image, String> {
        let info = vk::ImageCreateInfo {
            s_type: vk::st::IMAGE_CREATE_INFO,
            image_type: vk::IMAGE_TYPE_2D,
            format,
            extent: vk::Extent3D { width, height, depth: 1 },
            mip_levels: 1,
            array_layers: 1,
            samples: vk::SAMPLE_COUNT_1,
            tiling: vk::IMAGE_TILING_OPTIMAL,
            usage,
            sharing_mode: vk::SHARING_MODE_EXCLUSIVE,
            initial_layout: vk::IMAGE_LAYOUT_UNDEFINED,
            ..Default::default()
        };
        let mut handle = 0;
        // SAFETY: valid create info.
        vk::check(unsafe { (self.d.create_image)(self.device, &info, null(), &mut handle) }, "vkCreateImage")?;
        let mut req = vk::MemoryRequirements::default();
        // SAFETY: `handle` is a live image.
        unsafe { (self.d.get_image_memory_requirements)(self.device, handle, &mut req) };
        let (memory, _) = match self.allocate(req, &[vk::MEMORY_PROPERTY_DEVICE_LOCAL, 0]) {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: unused image.
                unsafe { (self.d.destroy_image)(self.device, handle, null()) };
                return Err(e);
            }
        };
        // SAFETY: memory satisfies `req`.
        vk::check(unsafe { (self.d.bind_image_memory)(self.device, handle, memory, 0) }, "vkBindImageMemory")?;
        let vinfo = vk::ImageViewCreateInfo {
            s_type: vk::st::IMAGE_VIEW_CREATE_INFO,
            image: handle,
            view_type: vk::IMAGE_VIEW_TYPE_2D,
            format,
            subresource_range: vk::ImageSubresourceRange::color(),
            ..Default::default()
        };
        let mut view = 0;
        // SAFETY: view of a bound image with a matching format.
        vk::check(unsafe { (self.d.create_image_view)(self.device, &vinfo, null(), &mut view) }, "vkCreateImageView")?;
        Ok(Image { handle, memory, view, width, height })
    }

    pub fn destroy_buffer(&self, b: &mut Buffer) {
        if b.handle != 0 {
            // SAFETY: the caller guarantees the GPU no longer uses the buffer.
            unsafe {
                (self.d.destroy_buffer)(self.device, b.handle, null());
                (self.d.free_memory)(self.device, b.memory, null());
            }
            *b = Buffer::default();
        }
    }

    pub fn destroy_image(&self, i: &mut Image) {
        if i.handle != 0 {
            // SAFETY: the caller guarantees the GPU no longer uses the image.
            unsafe {
                (self.d.destroy_image_view)(self.device, i.view, null());
                (self.d.destroy_image)(self.device, i.handle, null());
                (self.d.free_memory)(self.device, i.memory, null());
            }
            *i = Image::default();
        }
    }

    pub fn wait_idle(&self) {
        // SAFETY: device is live.
        unsafe { (self.d.device_wait_idle)(self.device) };
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: owners destroy their objects before the Gpu (the renderer holds it last).
        unsafe {
            (self.d.device_wait_idle)(self.device);
            (self.d.destroy_device)(self.device, null());
            (self.ifn.destroy_instance)(self.instance, null());
        }
    }
}

fn available_instance_exts(entry: &vk::EntryFns) -> Vec<vk::ExtensionProperties> {
    let mut n = 0u32;
    // SAFETY: two-call Vulkan extension query idiom.
    if unsafe { (entry.enumerate_instance_extension_properties)(null(), &mut n, null_mut()) } != vk::SUCCESS || n == 0 {
        return Vec::new();
    }
    let mut exts = vec![vk::ExtensionProperties::default(); n as usize];
    // SAFETY: `exts` has room for `n` items.
    let _ = unsafe { (entry.enumerate_instance_extension_properties)(null(), &mut n, exts.as_mut_ptr()) };
    exts.truncate(n as usize);
    exts
}

fn available_device_exts(ifn: &InstanceFns, pd: vk::PhysicalDevice) -> Vec<vk::ExtensionProperties> {
    let mut n = 0u32;
    // SAFETY: two-call Vulkan extension query idiom.
    if unsafe { (ifn.enumerate_device_extension_properties)(pd, null(), &mut n, null_mut()) } != vk::SUCCESS || n == 0 {
        return Vec::new();
    }
    let mut exts = vec![vk::ExtensionProperties::default(); n as usize];
    // SAFETY: `exts` has room for `n` items.
    let _ = unsafe { (ifn.enumerate_device_extension_properties)(pd, null(), &mut n, exts.as_mut_ptr()) };
    exts.truncate(n as usize);
    exts
}

fn ext_supported(exts: &[vk::ExtensionProperties], want: &CStr) -> bool {
    exts.iter().any(|e| {
        // SAFETY: `extension_name` is a NUL-terminated ASCII array filled by the Vulkan loader.
        unsafe { CStr::from_ptr(e.extension_name.as_ptr()) == want }
    })
}

fn pick_adapter(ifn: &InstanceFns, instance: vk::Instance) -> Result<(vk::PhysicalDevice, vk::PhysicalDevicePropertiesRaw, u32), String> {
    let mut count = 0u32;
    // SAFETY: two-call enumeration idiom.
    unsafe { vk::check((ifn.enumerate_physical_devices)(instance, &mut count, null_mut()), "vkEnumeratePhysicalDevices")? };
    let mut devices = vec![0usize; count as usize];
    // SAFETY: `devices` has room for `count` handles.
    let r = unsafe { (ifn.enumerate_physical_devices)(instance, &mut count, devices.as_mut_ptr()) };
    if r != vk::SUCCESS && r != vk::INCOMPLETE {
        return Err(format!("vkEnumeratePhysicalDevices failed ({r})"));
    }
    devices.truncate(count as usize);
    let forced: Option<usize> = std::env::var("NIRVANA_GPU_ADAPTER").ok().and_then(|v| v.parse().ok());
    let mut best: Option<(u32, vk::PhysicalDevice, vk::PhysicalDevicePropertiesRaw, u32)> = None;
    for (i, &pd) in devices.iter().enumerate() {
        let mut props = vk::PhysicalDevicePropertiesRaw([0; 1024]);
        let mut n = 0u32;
        // SAFETY: valid physical device; two-call idiom.
        unsafe {
            (ifn.get_physical_device_properties)(pd, &mut props);
            (ifn.get_physical_device_queue_family_properties)(pd, &mut n, null_mut());
        }
        let mut fams = vec![vk::QueueFamilyProperties::default(); n as usize];
        // SAFETY: `fams` has room for `n` entries.
        unsafe { (ifn.get_physical_device_queue_family_properties)(pd, &mut n, fams.as_mut_ptr()) };
        let Some(family) = fams.iter().position(|f| f.queue_flags & vk::QUEUE_GRAPHICS != 0 && f.queue_count > 0) else {
            continue;
        };
        let rank = match props.device_type() {
            vk::PHYSICAL_DEVICE_TYPE_DISCRETE_GPU => 4,
            vk::PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU => 3,
            vk::PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU => 2,
            vk::PHYSICAL_DEVICE_TYPE_CPU => 0,
            _ => 1,
        };
        let rank = if forced == Some(i) { 100 } else { rank };
        if best.as_ref().is_none_or(|b| rank > b.0) {
            best = Some((rank, pd, props, family as u32));
        }
    }
    let (_, pd, props, family) = best.ok_or("no Vulkan adapter with a graphics queue")?;
    Ok((pd, props, family))
}

#[derive(Default)]
pub struct Buffer {
    pub handle: Handle,
    memory: Handle,
    pub size: u64,
    mapped: *mut u8,
}

// SAFETY: the mapping is only touched through `&mut self` by the owning renderer.
unsafe impl Send for Buffer {}

impl Buffer {
    /// Copies `data` into the mapped memory at `offset`.
    pub fn write(&mut self, offset: usize, data: &[u8]) {
        assert!(!self.mapped.is_null(), "buffer is not host-visible");
        assert!(offset + data.len() <= self.size as usize, "buffer overflow");
        // SAFETY: bounds checked above; the mapping covers `size` bytes and is not
        // aliased by any Rust reference.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), self.mapped.add(offset), data.len()) };
    }

    /// Reads `out.len()` bytes from the mapped memory at `offset`.
    pub fn read(&self, offset: usize, out: &mut [u8]) {
        assert!(!self.mapped.is_null(), "buffer is not host-visible");
        assert!(offset + out.len() <= self.size as usize, "buffer overflow");
        // SAFETY: bounds checked; the GPU finished writing (caller waited on a fence).
        unsafe { std::ptr::copy_nonoverlapping(self.mapped.add(offset), out.as_mut_ptr(), out.len()) };
    }
}

#[derive(Default)]
pub struct Image {
    pub handle: Handle,
    memory: Handle,
    pub view: Handle,
    pub width: u32,
    pub height: u32,
}
