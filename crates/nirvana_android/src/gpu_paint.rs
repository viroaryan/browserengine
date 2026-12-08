//! Optional GPU painting through `nirvana_gpu` (our own Vulkan renderer).
//!
//! Off unless enabled (`NIRVANA_GPU=1` or `NirvanaEngine::set_gpu_enabled`). The first
//! paint creates the device; if Vulkan is missing, only a software adapter exists, or a
//! frame fails, painting stays on the CPU canvas, which produces the same pixels.

use nirvana_core::color::Rgba;
use nirvana_gfx::Canvas;
use nirvana_gfx::display_list::DisplayList;

pub(crate) struct GpuPainter {
    enabled: bool,
    renderer: Option<nirvana_gpu::Renderer>,
    /// Why the GPU is unavailable, once known.
    failed: Option<String>,
    /// Frames painted on the GPU since start-up.
    pub frames: u64,
    pub last_ms: f32,
}

impl GpuPainter {
    pub fn from_env() -> Self {
        let enabled = std::env::var("NIRVANA_GPU").is_ok_and(|v| v == "1");
        Self { enabled, renderer: None, failed: None, frames: 0, last_ms: 0.0 }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.renderer = None;
        }
    }

    /// Whether the GPU is enabled and has not failed (it repaints whole frames).
    pub fn is_active(&self) -> bool {
        self.enabled && self.failed.is_none()
    }

    pub fn status(&self) -> String {
        match (&self.renderer, &self.failed, self.enabled) {
            (_, _, false) => "off".into(),
            (_, Some(e), _) => format!("unavailable: {e}"),
            (Some(r), _, _) => format!("on: {}", r.adapter_name()),
            (None, None, true) => "on (not started)".into(),
        }
    }

    /// Paints the whole canvas on the GPU. Returns `false` when the caller must paint
    /// on the CPU instead.
    pub fn paint(&mut self, canvas: &mut Canvas, list: &DisplayList, base_x: f32, base_y: f32, scale: f32, background: Rgba) -> bool {
        if !self.enabled || self.failed.is_some() || !nirvana_gpu::Renderer::supports(list) {
            return false;
        }
        if self.renderer.is_none() {
            match nirvana_gpu::Renderer::new() {
                Ok(r) if r.is_software() => {
                    self.failed = Some(format!("{} is a software rasteriser", r.adapter_name()));
                    return false;
                }
                Ok(r) => self.renderer = Some(r),
                Err(e) => {
                    self.failed = Some(e);
                    return false;
                }
            }
        }
        let r = self.renderer.as_mut().expect("renderer");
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

impl std::fmt::Debug for GpuPainter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuPainter").field("status", &self.status()).field("frames", &self.frames).finish()
    }
}
