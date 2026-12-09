//! Optional GPU painting through `nirvana_gpu` (our own Vulkan renderer).
#![allow(unsafe_code)]
//!
//! Off unless enabled (`NIRVANA_GPU=1` or `NirvanaEngine::set_gpu_enabled`). The first
//! paint creates the device; if Vulkan is missing, only a software adapter exists, or a
//! frame fails, painting stays on the CPU canvas, which produces the same pixels.

use nirvana_core::color::Rgba;
use nirvana_gfx::Canvas;
use nirvana_gfx::display_list::DisplayList;
use std::ffi::c_void;

#[cfg(target_os = "android")]
#[link(name = "android")]
unsafe extern "C" {
    fn ANativeWindow_release(window: *mut c_void);
}

pub(crate) struct GpuPainter {
    enabled: bool,
    renderer: Option<nirvana_gpu::Renderer>,
    /// Why the GPU is unavailable, once known.
    failed: Option<String>,
    surface_attached: bool,
    surface_size: (u32, u32),
    native_window: *mut c_void,
    /// Frames painted on the GPU since start-up.
    pub frames: u64,
    pub last_ms: f32,
}

impl GpuPainter {
    pub fn from_env() -> Self {
        let enabled = std::env::var("NIRVANA_GPU").is_ok_and(|v| v == "1");
        Self {
            enabled,
            renderer: None,
            failed: None,
            surface_attached: false,
            surface_size: (0, 0),
            native_window: std::ptr::null_mut(),
            frames: 0,
            last_ms: 0.0,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.detach_surface();
            self.renderer = None;
        }
    }

    /// Whether the GPU is enabled and has not failed (it repaints whole frames).
    pub fn is_active(&self) -> bool {
        self.enabled && self.failed.is_none()
    }

    /// Whether a Vulkan window swapchain is attached for direct zero-readback presentation.
    pub fn has_surface(&self) -> bool {
        self.enabled && self.surface_attached
    }

    pub fn status(&self) -> String {
        match (&self.renderer, &self.failed, self.enabled) {
            (_, _, false) => "off".into(),
            (_, Some(e), _) => format!("unavailable: {e}"),
            (Some(r), _, _) if self.surface_attached => format!("on (direct surface): {}", r.adapter_name()),
            (Some(r), _, _) => format!("on: {}", r.adapter_name()),
            (None, None, true) => "on (not started)".into(),
        }
    }

    fn ensure_renderer(&mut self) -> Option<&mut nirvana_gpu::Renderer> {
        if !self.enabled || self.failed.is_some() {
            return None;
        }
        if self.renderer.is_none() {
            match nirvana_gpu::Renderer::new() {
                Ok(r) if r.is_software() => {
                    self.failed = Some(format!("{} is a software rasteriser", r.adapter_name()));
                    return None;
                }
                Ok(r) => self.renderer = Some(r),
                Err(e) => {
                    self.failed = Some(e);
                    return None;
                }
            }
        }
        self.renderer.as_mut()
    }

    fn release_window(win: *mut c_void) {
        if !win.is_null() {
            #[cfg(target_os = "android")]
            unsafe {
                ANativeWindow_release(win);
            }
            #[cfg(not(target_os = "android"))]
            let _ = win;
        }
    }

    /// Attaches an acquired `ANativeWindow*` (as `usize`, taking ownership to release it when detached).
    pub fn attach_android_window(&mut self, window: usize, width: u32, height: u32) -> bool {
        let win_ptr = window as *mut c_void;
        if win_ptr.is_null() {
            return false;
        }
        if std::env::var("NIRVANA_GPU").is_ok_and(|v| v == "0") {
            Self::release_window(win_ptr);
            return false;
        }
        self.enabled = true;
        self.detach_surface();
        let Some(r) = self.ensure_renderer() else {
            Self::release_window(win_ptr);
            return false;
        };
        if !r.supports_android_surface() {
            Self::release_window(win_ptr);
            return false;
        }
        // SAFETY: `win_ptr` is an acquired `ANativeWindow*` retained via `ANativeWindow_fromSurface`
        // and held open until `detach_surface` clears the Vulkan swapchain + surface.
        match unsafe { r.set_android_surface(win_ptr, width, height) } {
            Ok(()) => {
                self.native_window = win_ptr;
                self.surface_attached = true;
                self.surface_size = (width.max(1), height.max(1));
                true
            }
            Err(e) => {
                eprintln!("nirvana_gpu: direct Android surface unavailable: {e}");
                Self::release_window(win_ptr);
                false
            }
        }
    }

    /// Destroys any attached Vulkan swapchain/surface and releases its native window handle.
    pub fn detach_surface(&mut self) {
        if let Some(r) = &mut self.renderer {
            r.clear_surface();
        }
        self.surface_attached = false;
        self.surface_size = (0, 0);
        let old = std::mem::replace(&mut self.native_window, std::ptr::null_mut());
        Self::release_window(old);
    }

    /// Renders `list` directly onto the attached Vulkan swapchain without CPU readback.
    #[allow(clippy::too_many_arguments)]
    pub fn present(&mut self, list: &DisplayList, rw: u32, rh: u32, base_x: f32, base_y: f32, scale: f32, background: Rgba) -> bool {
        if !self.enabled || self.failed.is_some() || !self.surface_attached {
            return false;
        }
        let (sw, sh) = self.surface_size;
        let Some(r) = self.renderer.as_mut() else {
            return false;
        };
        let t = std::time::Instant::now();
        match r.render_to_surface(list, rw, rh, sw, sh, base_x, base_y, scale, background) {
            Ok(_) => {
                self.frames += 1;
                self.last_ms = t.elapsed().as_secs_f32() * 1000.0;
                true
            }
            Err(e) => {
                eprintln!("nirvana_gpu: surface present failed: {e}");
                false
            }
        }
    }

    /// Paints the whole canvas on the GPU. Returns `false` when the caller must paint
    /// on the CPU instead.
    pub fn paint(&mut self, canvas: &mut Canvas, list: &DisplayList, base_x: f32, base_y: f32, scale: f32, background: Rgba) -> bool {
        if !nirvana_gpu::Renderer::supports(list) {
            return false;
        }
        let Some(r) = self.ensure_renderer() else {
            return false;
        };
        let t = std::time::Instant::now();
        let (w, h) = (canvas.width, canvas.height);
        match r.render(list, w, h, base_x, base_y, scale, background, &mut canvas.pixels) {
            Ok(_) => {
                self.frames += 1;
                self.last_ms = t.elapsed().as_secs_f32() * 1000.0;
                true
            }
            Err(e) => {
                // One bad frame (e.g. an oversized image) falls back for that frame only.
                eprintln!("nirvana_gpu: frame painted on CPU: {e}");
                false
            }
        }
    }
}

impl Drop for GpuPainter {
    fn drop(&mut self) {
        self.detach_surface();
    }
}

impl std::fmt::Debug for GpuPainter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuPainter").field("status", &self.status()).field("frames", &self.frames).finish()
    }
}
