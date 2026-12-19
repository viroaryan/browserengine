//! Renders the same display lists with the GPU renderer and the CPU canvas and compares
//! every pixel. Skips (with a message) on machines without a Vulkan driver.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::{Point, Rect};
use nirvana_css::ast::{Gradient, GradientKind, GradientStop};
use nirvana_gfx::display_list::{DisplayCommand as C, DisplayList, Layer};
use nirvana_gfx::{Canvas, DecodedImage};
use nirvana_gpu::Renderer;
use nirvana_layout::dimensions::EdgeSizes;
use nirvana_style::effects::FilterOp;
use nirvana_style::values::MixBlendMode;
use std::sync::{Arc, Mutex, OnceLock};

fn renderer() -> Option<std::sync::MutexGuard<'static, Renderer>> {
    static R: OnceLock<Option<Mutex<Renderer>>> = OnceLock::new();
    R.get_or_init(|| match Renderer::new() {
        Ok(r) => {
            eprintln!("GPU: {}", r.adapter_name());
            Some(Mutex::new(r))
        }
        Err(e) => {
            // A broken shader is a bug, not a missing driver: fail rather than skip.
            assert!(!e.contains("shader"), "GPU renderer failed to build its shaders: {e}");
            eprintln!("no GPU renderer ({e}); skipping");
            None
        }
    })
    .as_ref()
    .map(|m| m.lock().unwrap_or_else(|p| p.into_inner()))
}

struct Diff {
    max: u8,
    over1: usize,
    mean: f64,
    first: Option<(u32, u32, [u8; 4], [u8; 4])>,
}

fn diff(a: &[u8], b: &[u8], w: u32) -> Diff {
    let mut max = 0u8;
    let mut over1 = 0;
    let mut sum = 0u64;
    let mut first = None;
    for (i, (pa, pb)) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).enumerate() {
        let d = pa.iter().zip(pb).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
        sum += d as u64;
        if d > 1 {
            over1 += 1;
            if first.is_none() {
                first = Some(((i as u32) % w, (i as u32) / w, *pa, *pb));
            }
        }
        max = max.max(d);
    }
    Diff { max, over1, mean: sum as f64 / (a.len() / 4) as f64, first }
}

#[allow(clippy::too_many_arguments)]
fn compare(name: &str, list: &DisplayList, w: u32, h: u32, base: (f32, f32), scale: f32, bg: Rgba, allowed_over1: usize) {
    let Some(mut r) = renderer() else { return };
    let mut cpu = Canvas::new(w, h);
    cpu.clear_with_color(bg);
    cpu.render_display_list_with_scale(list, base.0, base.1, scale);
    let mut gpu = vec![0u8; (w * h * 4) as usize];
    let stats = r.render(list, w, h, base.0, base.1, scale, bg, &mut gpu).unwrap_or_else(|e| panic!("{name}: {e}"));
    let d = diff(&cpu.pixels, &gpu, w);
    eprintln!(
        "{name}: {} instances, {} draws, max diff {}, {} px > 1, mean {:.4} (build {:.2} ms, gpu {:.2} ms, readback {:.2} ms)",
        stats.instances, stats.draw_calls, d.max, d.over1, d.mean, stats.build_ms, stats.gpu_ms, stats.readback_ms
    );
    if d.over1 > allowed_over1 || d.max > 3 {
        let dir = std::env::temp_dir().join("nirvana_gpu_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let save = |n: &str, px: &[u8]| {
            let mut c = Canvas::new(w, h);
            c.pixels.copy_from_slice(px);
            c.save_png(dir.join(format!("{name}_{n}.png"))).unwrap();
        };
        save("cpu", &cpu.pixels);
        save("gpu", &gpu);
        panic!("{name}: {} pixels differ by more than 1 (first at {:?}); images in {}", d.over1, d.first, dir.display());
    }
}

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Rgba {
    Rgba::new(r, g, b, a)
}

fn grad(kind: GradientKind, angle: f32) -> Gradient {
    let mut g = Gradient::linear(
        angle,
        vec![
            GradientStop::at(rgba(255, 80, 0, 255), 0.0),
            GradientStop::at(rgba(20, 120, 255, 200), 0.6),
            GradientStop::at(rgba(0, 200, 90, 255), 1.0),
        ],
    );
    g.kind = kind;
    g
}

#[test]
fn rects_borders_and_rounded_shapes() {
    let mut l = DisplayList::new();
    l.push(C::SolidColor { rect: Rect::new(10.3, 12.7, 200.2, 80.5), color: rgba(30, 60, 200, 255) });
    l.push(C::SolidColor { rect: Rect::new(50.0, 40.0, 120.0, 90.0), color: rgba(250, 30, 30, 128) });
    l.push(C::Border { rect: Rect::new(240.5, 10.5, 150.0, 100.0), widths: EdgeSizes::new(1.0, 3.0, 5.5, 2.0), color: rgba(0, 0, 0, 255) });
    l.push(C::RoundedRect { rect: Rect::new(20.25, 140.5, 180.0, 90.0), radius: nirvana_core::Radii::uniform(18.0), color: rgba(0, 150, 80, 255) });
    l.push(C::RoundedRect { rect: Rect::new(60.0, 160.0, 80.0, 60.0), radius: nirvana_core::Radii::uniform(30.0), color: rgba(255, 255, 255, 170) });
    l.push(C::RoundedBorder { rect: Rect::new(230.4, 140.2, 170.0, 100.0), radius: nirvana_core::Radii::uniform(22.0), widths: EdgeSizes::new(4.0, 4.0, 4.0, 4.0), color: rgba(120, 0, 160, 255) });
    l.push(C::RoundedBorder { rect: Rect::new(250.0, 160.0, 120.0, 60.0), radius: nirvana_core::Radii::uniform(12.0), widths: EdgeSizes::new(0.0, 3.0, 3.0, 0.0), color: rgba(200, 100, 0, 220) });
    l.push(C::Caret { rect: Rect::new(420.0, 20.0, 1.5, 30.0), color: rgba(0, 0, 0, 255) });
    l.push(C::TextSelection { rect: Rect::new(410.0, 60.0, 60.0, 20.0), color: rgba(60, 120, 255, 90) });
    compare("shapes", &l, 480, 260, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 0);
    compare("shapes_scaled", &l, 1040, 560, (3.5, -7.25), 2.125, rgba(250, 248, 240, 255), 0);
    compare("shapes_transparent", &l, 480, 260, (0.0, 0.0), 1.0, rgba(0, 0, 0, 0), 0);
    compare("shapes_translucent_bg", &l, 480, 260, (0.0, 0.0), 1.0, rgba(40, 40, 90, 100), 0);
}

#[test]
fn styled_borders_match_cpu() {
    use nirvana_gfx::border::{BorderLine, BorderSide};
    let side = |c: Rgba, line: BorderLine| BorderSide { color: c, line };
    let mut l = DisplayList::new();
    // A CSS triangle and an arrow.
    l.push(C::StyledBorder {
        rect: Rect::new(10.0, 10.0, 80.0, 80.0),
        radius: nirvana_core::Radii::uniform(0.0),
        widths: EdgeSizes::new(40.0, 40.0, 40.0, 40.0),
        sides: [
            side(rgba(255, 0, 0, 255), BorderLine::Solid),
            side(rgba(0, 0, 0, 0), BorderLine::Solid),
            side(rgba(0, 0, 0, 0), BorderLine::Solid),
            side(rgba(0, 0, 255, 255), BorderLine::Solid),
        ],
    });
    l.push(C::StyledBorder {
        rect: Rect::new(110.5, 10.25, 150.0, 70.0),
        radius: nirvana_core::Radii::uniform(14.0),
        widths: EdgeSizes::new(3.0, 6.0, 9.0, 4.0),
        sides: [
            side(rgba(0, 0, 0, 255), BorderLine::Dashed),
            side(rgba(20, 160, 40, 255), BorderLine::Dotted),
            side(rgba(200, 30, 30, 200), BorderLine::Double),
            side(rgba(90, 90, 200, 255), BorderLine::Groove),
        ],
    });
    compare("styled_borders", &l, 280, 100, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 40);
    compare("styled_borders_scaled", &l, 780, 280, (0.0, 0.0), 2.75, rgba(255, 255, 255, 255), 120);
}

#[test]
fn clips_rect_and_rounded() {
    let mut l = DisplayList::new();
    l.push(C::PushClip { rect: Rect::new(20.5, 20.5, 300.0, 200.0) });
    l.push(C::PushRoundedClip { rect: Rect::new(40.0, 30.0, 260.0, 160.0), radius: nirvana_core::Radii::uniform(40.0) });
    l.push(C::SolidColor { rect: Rect::new(0.0, 0.0, 400.0, 300.0), color: rgba(40, 160, 220, 255) });
    l.push(C::RoundedRect { rect: Rect::new(30.0, 30.0, 120.0, 120.0), radius: nirvana_core::Radii::uniform(50.0), color: rgba(240, 60, 60, 180) });
    l.push(C::PushRoundedClip { rect: Rect::new(150.0, 60.0, 140.0, 100.0), radius: nirvana_core::Radii::uniform(25.0) });
    l.push(C::SolidColor { rect: Rect::new(0.0, 0.0, 400.0, 300.0), color: rgba(255, 220, 0, 200) });
    l.push(C::PopClip);
    l.push(C::PopClip);
    l.push(C::SolidColor { rect: Rect::new(10.0, 180.0, 400.0, 30.0), color: rgba(0, 0, 0, 120) });
    l.push(C::PopClip);
    l.push(C::SolidColor { rect: Rect::new(330.0, 10.0, 40.0, 40.0), color: rgba(0, 120, 0, 255) });
    compare("clips", &l, 400, 260, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 0);
}

#[test]
fn gradients_and_images() {
    let mut l = DisplayList::new();
    l.push(C::Gradient { rect: Rect::new(10.0, 10.0, 220.0, 120.0), gradient: grad(GradientKind::Linear, 90.0) });
    l.push(C::Gradient { rect: Rect::new(240.0, 10.0, 160.0, 160.0), gradient: grad(GradientKind::Linear, 135.0) });
    l.push(C::Gradient { rect: Rect::new(10.0, 140.0, 200.0, 140.0), gradient: grad(GradientKind::Radial, 0.0) });
    l.push(C::TiledGradient { rect: Rect::new(220.0, 180.0, 180.0, 100.0), tile_w: 24.0, tile_h: 16.0, gradient: grad(GradientKind::Linear, 45.0) });
    // A 7x5 image with partial alpha, stretched and shrunk.
    let mut px = Vec::new();
    for y in 0..5u32 {
        for x in 0..7u32 {
            px.extend_from_slice(&[(x * 36) as u8, (y * 60) as u8, ((x + y) * 20) as u8, if (x + y) % 3 == 0 { 120 } else { 255 }]);
        }
    }
    let img = Arc::new(DecodedImage::new(7, 5, px));
    l.push(C::DrawImage { rect: Rect::new(420.3, 10.6, 150.0, 110.0), image: img.clone() });
    l.push(C::DrawImage { rect: Rect::new(430.0, 150.0, 5.5, 4.0), image: img.clone() });
    l.push(C::DrawImage { rect: Rect::new(450.0, 140.0, 120.0, 140.0), image: img });
    compare("gradients_images", &l, 600, 300, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 400);
}

#[test]
fn image_inside_rounded_clip() {
    let mut px = Vec::new();
    for y in 0..8u32 {
        for x in 0..8u32 {
            px.extend_from_slice(&[(x * 30) as u8, (y * 30) as u8, 200, 255]);
        }
    }
    let img = Arc::new(DecodedImage::new(8, 8, px));
    let mut l = DisplayList::new();
    // A round avatar: `img { border-radius: 50% }`.
    l.push(C::PushRoundedClip { rect: Rect::new(20.0, 20.0, 98.0, 98.0), radius: nirvana_core::Radii::uniform(49.0) });
    l.push(C::DrawImage { rect: Rect::new(20.0, 20.0, 98.0, 98.0), image: img.clone() });
    l.push(C::PopClip);
    l.push(C::PushRoundedClip { rect: Rect::new(140.0, 20.0, 160.0, 100.0), radius: nirvana_core::Radii::uniform(16.0) });
    l.push(C::DrawImage { rect: Rect::new(130.0, 10.0, 180.0, 120.0), image: img });
    l.push(C::PopClip);
    compare("image_rounded_clip", &l, 320, 140, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 0);
}

#[test]
fn text_runs() {
    let font = nirvana_font::default_resolved();
    let mut bold = font.clone();
    bold.synthetic_bold = true;
    let mut italic = font.clone();
    italic.synthetic_italic = true;
    let mut l = DisplayList::new();
    for (i, (f, size, color, ul)) in [
        (&font, 16.0, rgba(20, 20, 20, 255), false),
        (&font, 11.0, rgba(0, 90, 200, 255), true),
        (&bold, 22.0, rgba(180, 0, 60, 255), false),
        (&italic, 18.0, rgba(0, 120, 60, 200), true),
        (&font, 34.0, rgba(0, 0, 0, 140), false),
    ]
    .into_iter()
    .enumerate()
    {
        l.push(C::Text {
            text: "Nirvana renders text — 123 ÄÖÜ".into(),
            origin: Point::new(8.3, 8.0 + i as f32 * 44.0),
            color,
            font_size: size,
            font: f.clone(),
            letter_spacing: if i == 2 { 1.5 } else { 0.0 },
            underline: ul,
            rtl: false,
        });
    }
    compare("text", &l, 640, 240, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 0);
    // Synthetic bold blends each glyph several times; rounding may differ by 2 on a few pixels.
    compare("text_scaled", &l, 1300, 500, (0.0, 0.0), 2.0, rgba(255, 255, 255, 255), 8);
}

#[test]
fn fixed_sticky_and_transforms() {
    let mut l = DisplayList::new();
    l.push(C::SolidColor { rect: Rect::new(0.0, 0.0, 400.0, 1200.0), color: rgba(245, 245, 245, 255) });
    l.push(C::FixedBegin);
    l.push(C::SolidColor { rect: Rect::new(0.0, 0.0, 400.0, 40.0), color: rgba(30, 30, 30, 255) });
    l.push(C::FixedEnd);
    l.push(C::StickyBegin { natural_y: 300.0, sticky_top: 50.0, max_y: 800.0 });
    l.push(C::SolidColor { rect: Rect::new(0.0, 300.0, 400.0, 30.0), color: rgba(200, 50, 50, 255) });
    l.push(C::StickyEnd);
    l.push(C::PushTransform { tx: 15.0, ty: 25.0, scale_x: 1.0, scale_y: 1.0, origin: Point::new(0.0, 0.0) });
    l.push(C::RoundedRect { rect: Rect::new(50.0, 500.0, 100.0, 100.0), radius: nirvana_core::Radii::uniform(20.0), color: rgba(0, 100, 255, 255) });
    l.push(C::PopTransform);
    compare("fixed_sticky", &l, 400, 300, (0.0, -420.0), 1.0, rgba(255, 255, 255, 255), 0);
}

#[test]
fn backdrop_blur_matches_cpu() {
    let font = nirvana_font::default_resolved();
    // Exact check over crisp rects + text (isolates blur math cleanly).
    let mut exact = DisplayList::new();
    exact.push(C::SolidColor { rect: Rect::new(0.0, 0.0, 320.0, 240.0), color: rgba(30, 80, 140, 255) });
    exact.push(C::SolidColor { rect: Rect::new(40.0, 30.0, 120.0, 80.0), color: rgba(240, 20, 60, 255) });
    exact.push(C::SolidColor { rect: Rect::new(150.0, 60.0, 90.0, 70.0), color: rgba(20, 200, 120, 255) });
    exact.push(C::Text {
        text: "Frosted Header".into(),
        origin: Point::new(45.0, 65.0),
        color: rgba(255, 255, 255, 255),
        font_size: 26.0,
        font: font.clone(),
        letter_spacing: 0.0,
        underline: false,
        rtl: false,
    });
    assert!(Renderer::supports(&exact));
    exact.push(C::BackdropBlur { rect: Rect::new(30.0, 40.0, 220.0, 110.0), radius: nirvana_core::Radii::uniform(16.0), blur_px: 8.0 });
    exact.push(C::RoundedRect { rect: Rect::new(30.0, 40.0, 220.0, 110.0), radius: nirvana_core::Radii::uniform(16.0), color: rgba(255, 255, 255, 80) });
    exact.push(C::SolidColor { rect: Rect::new(260.0, 180.0, 40.0, 40.0), color: rgba(10, 20, 30, 255) });
    compare("backdrop_blur_exact", &exact, 320, 240, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 0);

    // Gradient backdrop + frosted overlay.
    let mut l = DisplayList::new();
    l.push(C::Gradient { rect: Rect::new(0.0, 0.0, 320.0, 240.0), gradient: grad(GradientKind::Linear, 45.0) });
    l.push(C::SolidColor { rect: Rect::new(40.0, 30.0, 120.0, 80.0), color: rgba(240, 20, 60, 255) });
    l.push(C::Text {
        text: "Frosted Header".into(),
        origin: Point::new(45.0, 65.0),
        color: rgba(255, 255, 255, 255),
        font_size: 26.0,
        font,
        letter_spacing: 0.0,
        underline: false,
        rtl: false,
    });
    l.push(C::BackdropBlur { rect: Rect::new(30.0, 40.0, 220.0, 110.0), radius: nirvana_core::Radii::uniform(16.0), blur_px: 8.0 });
    l.push(C::RoundedRect { rect: Rect::new(30.0, 40.0, 220.0, 110.0), radius: nirvana_core::Radii::uniform(16.0), color: rgba(255, 255, 255, 80) });
    compare("backdrop_blur_grad", &l, 320, 240, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 250);
}

#[test]
fn compositing_layers_match_cpu() {
    let layer = |opacity: f32, filters: Vec<FilterOp>, matrix: Option<[f32; 9]>| {
        Box::new(Layer {
            bounds: Rect::new(0.0, 0.0, 320.0, 240.0),
            opacity,
            blend: MixBlendMode::Normal,
            filters,
            clip: None,
            matrix,
            mask: None,
        })
    };

    // 1. Nested group opacity + zero-opacity layer recovery + rounded clip.
    let mut nested = DisplayList::new();
    nested.push(C::SolidColor { rect: Rect::new(0.0, 0.0, 320.0, 240.0), color: rgba(240, 240, 245, 255) });
    nested.push(C::PushRoundedClip { rect: Rect::new(10.0, 10.0, 300.0, 220.0), radius: nirvana_core::Radii::uniform(20.0) });
    nested.push(C::PushLayer(layer(0.5, vec![], None)));
    nested.push(C::SolidColor { rect: Rect::new(20.0, 20.0, 120.0, 100.0), color: rgba(220, 40, 40, 255) });
    nested.push(C::PushLayer(layer(0.6, vec![], None)));
    nested.push(C::SolidColor { rect: Rect::new(60.0, 50.0, 120.0, 100.0), color: rgba(30, 100, 230, 255) });
    nested.push(C::RoundedRect { rect: Rect::new(90.0, 70.0, 70.0, 60.0), radius: nirvana_core::Radii::uniform(12.0), color: rgba(20, 200, 90, 255) });
    nested.push(C::PopLayer);
    nested.push(C::PopLayer);
    nested.push(C::PopClip);
    // Invisible layer must cleanly restore rendering to the main framebuffer.
    nested.push(C::PushLayer(layer(0.0, vec![], None)));
    nested.push(C::SolidColor { rect: Rect::new(0.0, 0.0, 320.0, 240.0), color: rgba(255, 0, 255, 255) });
    nested.push(C::PopLayer);
    nested.push(C::SolidColor { rect: Rect::new(220.0, 150.0, 80.0, 60.0), color: rgba(30, 140, 70, 255) });
    compare("layers_nested_opacity", &nested, 320, 240, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 0);

    // 2. CSS color filters (brightness, grayscale, contrast, sepia, invert, saturate, hue-rotate).
    let mut filtered = DisplayList::new();
    filtered.push(C::SolidColor { rect: Rect::new(0.0, 0.0, 360.0, 120.0), color: rgba(250, 250, 250, 255) });
    let cases = [
        vec![FilterOp::Brightness(1.3)],
        vec![FilterOp::Grayscale(1.0)],
        vec![FilterOp::Contrast(1.5)],
        vec![FilterOp::Sepia(0.85)],
        vec![FilterOp::Invert(1.0)],
        vec![FilterOp::HueRotate(std::f32::consts::FRAC_PI_2)],
    ];
    for (i, flt) in cases.into_iter().enumerate() {
        let x = 10.0 + i as f32 * 56.0;
        filtered.push(C::PushLayer(layer(0.9, flt, None)));
        filtered.push(C::SolidColor { rect: Rect::new(x, 20.0, 44.0, 70.0), color: rgba(200, 80, 40, 255) });
        filtered.push(C::SolidColor { rect: Rect::new(x + 8.0, 35.0, 28.0, 40.0), color: rgba(40, 140, 210, 255) });
        filtered.push(C::PopLayer);
    }
    compare("layers_color_filters", &filtered, 360, 120, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 50);

    // 3. Transform matrix (rotation + translation from offscreen + combined matrix & color filter).
    let theta = 25.0f32.to_radians();
    let (s, c) = theta.sin_cos();
    let (cx, cy) = (110.0f32, 95.0f32);
    let rot_matrix = [
        c, -s, cx - c * cx + s * cy,
        s, c, cy - s * cx - c * cy,
        0.0, 0.0, 1.0,
    ];
    let translate_onscreen = [
        1.0, 0.0, 420.0,
        0.0, 1.0, 40.0,
        0.0, 0.0, 1.0,
    ];
    let mut transformed = DisplayList::new();
    transformed.push(C::SolidColor { rect: Rect::new(0.0, 0.0, 320.0, 200.0), color: rgba(245, 245, 245, 255) });
    transformed.push(C::PushLayer(layer(0.85, vec![FilterOp::Saturate(0.4)], Some(rot_matrix))));
    transformed.push(C::RoundedRect { rect: Rect::new(60.0, 55.0, 100.0, 80.0), radius: nirvana_core::Radii::uniform(14.0), color: rgba(220, 60, 50, 255) });
    transformed.push(C::PopLayer);
    transformed.push(C::PushLayer(layer(1.0, vec![], Some(translate_onscreen))));
    transformed.push(C::SolidColor { rect: Rect::new(-210.0, 20.0, 60.0, 60.0), color: rgba(20, 130, 220, 255) });
    transformed.push(C::PopLayer);
    compare("layers_matrix_and_filter", &transformed, 320, 200, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 350);
}

#[test]
fn per_corner_and_elliptic_radii() {
    use nirvana_core::Radii;
    let tab = Radii([(16.0, 16.0), (16.0, 16.0), (0.0, 0.0), (0.0, 0.0)]);
    let oval = Radii([(60.0, 25.0), (60.0, 25.0), (60.0, 25.0), (60.0, 25.0)]);
    let leaf = Radii([(40.0, 40.0), (0.0, 0.0), (40.0, 40.0), (0.0, 0.0)]);
    let mixed = Radii([(8.0, 30.0), (24.0, 6.0), (2.0, 2.0), (35.0, 18.0)]);
    let mut l = DisplayList::new();
    l.push(C::RoundedRect { rect: Rect::new(10.25, 10.5, 140.0, 70.0), radius: tab, color: rgba(20, 110, 220, 255) });
    l.push(C::RoundedRect { rect: Rect::new(170.0, 12.3, 120.0, 50.0), radius: oval, color: rgba(240, 120, 20, 200) });
    l.push(C::RoundedRect { rect: Rect::new(310.6, 8.0, 90.0, 90.0), radius: leaf, color: rgba(40, 170, 90, 255) });
    l.push(C::RoundedBorder { rect: Rect::new(12.0, 100.4, 150.0, 80.0), radius: mixed, widths: EdgeSizes::new(3.0, 7.0, 2.0, 5.0), color: rgba(130, 0, 160, 255) });
    l.push(C::RoundedBorder { rect: Rect::new(180.5, 100.0, 110.0, 70.0), radius: oval, widths: EdgeSizes::new(0.0, 4.0, 4.0, 0.0), color: rgba(200, 30, 30, 230) });
    l.push(C::BoxShadow { rect: Rect::new(320.0, 120.0, 70.0, 50.0), radius: mixed, offset_x: 0.0, offset_y: 0.0, blur: 0.0, spread: 3.0, color: rgba(0, 0, 0, 200), inset: false });
    l.push(C::BoxShadow { rect: Rect::new(320.0, 200.0, 70.0, 50.0), radius: tab, offset_x: 4.0, offset_y: 4.0, blur: 10.0, spread: 0.0, color: rgba(0, 0, 0, 120), inset: false });
    l.push(C::BoxShadow { rect: Rect::new(200.0, 200.0, 90.0, 50.0), radius: leaf, offset_x: 2.0, offset_y: 2.0, blur: 0.0, spread: 1.0, color: rgba(0, 60, 0, 180), inset: true });
    l.push(C::PushRoundedClip { rect: Rect::new(20.0, 200.0, 160.0, 60.0), radius: mixed });
    l.push(C::SolidColor { rect: Rect::new(0.0, 190.0, 200.0, 80.0), color: rgba(250, 200, 0, 255) });
    l.push(C::PopClip);
    l.push(C::StyledBorder {
        rect: Rect::new(420.0, 20.0, 50.0, 200.0),
        radius: mixed,
        widths: EdgeSizes::new(4.0, 6.0, 4.0, 8.0),
        sides: [nirvana_gfx::border::BorderSide { color: rgba(0, 0, 0, 255), line: nirvana_gfx::border::BorderLine::Dashed }; 4],
    });
    compare("radii", &l, 480, 280, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 0);
    compare("radii_scaled", &l, 1000, 600, (1.5, 2.25), 2.0, rgba(250, 248, 240, 255), 0);
}

#[test]
fn css_masks_match_cpu() {
    use nirvana_gfx::display_list::{LayerMask, MaskPaint};
    use nirvana_style::background::MaskComposite;
    let paint = |cmds: Vec<C>, luminance: bool, composite: MaskComposite| {
        let mut list = DisplayList::new();
        for c in cmds {
            list.push(c);
        }
        MaskPaint { list, luminance, composite }
    };
    // Bottom layer: a fade from opaque to clear; top layer: a luminance checker image
    // intersected with it.
    let fade = Gradient::linear(
        90.0,
        vec![GradientStop::at(rgba(0, 0, 0, 255), 0.0), GradientStop::at(rgba(0, 0, 0, 0), 1.0)],
    );
    let mut px = Vec::new();
    for y in 0..8u32 {
        for x in 0..8u32 {
            let v = if (x / 2 + y / 2) % 2 == 0 { 255 } else { 60 };
            px.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let checker = Arc::new(DecodedImage::new(8, 8, px));
    let mask = LayerMask {
        layers: vec![
            paint(vec![C::DrawImage { rect: Rect::new(30.0, 20.0, 120.0, 120.0), image: checker }], true, MaskComposite::Intersect),
            paint(vec![C::Gradient { rect: Rect::new(20.0, 20.0, 200.0, 120.0), gradient: fade }], false, MaskComposite::Add),
        ],
    };
    let layer = |mask: Option<LayerMask>, opacity: f32| {
        C::PushLayer(Box::new(Layer {
            bounds: Rect::new(20.0, 20.0, 200.0, 120.0),
            opacity,
            blend: MixBlendMode::Normal,
            filters: vec![],
            clip: None,
            matrix: None,
            mask: mask.map(Arc::new),
        }))
    };
    let mut l = DisplayList::new();
    l.push(C::SolidColor { rect: Rect::new(0.0, 0.0, 260.0, 180.0), color: rgba(250, 250, 240, 255) });
    l.push(layer(Some(mask.clone()), 1.0));
    l.push(C::SolidColor { rect: Rect::new(20.0, 20.0, 200.0, 120.0), color: rgba(200, 20, 60, 255) });
    l.push(C::RoundedRect { rect: Rect::new(60.0, 40.0, 100.0, 80.0), radius: nirvana_core::Radii::uniform(20.0), color: rgba(20, 90, 220, 255) });
    l.push(C::PopLayer);
    // A layer whose mask paints nothing is cleared entirely.
    l.push(layer(Some(LayerMask { layers: vec![paint(vec![], false, MaskComposite::Add)] }), 0.8));
    l.push(C::SolidColor { rect: Rect::new(0.0, 150.0, 260.0, 30.0), color: rgba(0, 0, 0, 255) });
    l.push(C::PopLayer);
    assert!(Renderer::supports(&l));
    // The GPU masks premultiplied colour in 8 bits, so an edge pixel that is already
    // 1 off can end up 2 off.
    compare("mask", &l, 260, 180, (0.0, 0.0), 1.0, rgba(255, 255, 255, 255), 4);
    compare("mask_scaled", &l, 560, 400, (2.0, 1.0), 2.0, rgba(255, 255, 255, 255), 12);
}

#[test]
fn frames_the_gpu_cannot_draw_go_to_the_cpu() {
    let mut l = DisplayList::new();
    l.push(C::BackdropFilter { rect: Rect::new(0.0, 0.0, 50.0, 50.0), radius: nirvana_core::Radii::ZERO, filters: vec![FilterOp::Blur(4.0)], opacity: 1.0 });
    assert!(Renderer::supports(&l), "a plain backdrop blur is drawn on the GPU");
    l.push(C::BackdropFilter { rect: Rect::new(0.0, 0.0, 50.0, 50.0), radius: nirvana_core::Radii::ZERO, filters: vec![FilterOp::Grayscale(1.0)], opacity: 1.0 });
    assert!(!Renderer::supports(&l), "grayscale() on the backdrop is CPU-only");
    let mut l = DisplayList::new();
    l.push(C::BackdropFilter { rect: Rect::new(0.0, 0.0, 50.0, 50.0), radius: nirvana_core::Radii::ZERO, filters: vec![FilterOp::Blur(4.0)], opacity: 0.5 });
    assert!(!Renderer::supports(&l), "a half-faded backdrop is CPU-only");
}
