//! box-shadow: the blur maths against a brute-force Gaussian, the fast row painter
//! against the per-pixel formula, and what the canvas paints where.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::Rect;
use nirvana_gfx::Canvas;
use nirvana_gfx::shadow::{BlurredRoundedRect, erf, paint_rows, phi, shadow_geometry};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next()
    }
}

#[test]
fn erf_matches_known_values() {
    for (x, want) in [(0.0, 0.0), (0.5, 0.520_499_9), (1.0, 0.842_700_8), (2.0, 0.995_322_3), (-1.0, -0.842_700_8), (3.5, 0.999_999_3)] {
        assert!((erf(x) - want).abs() < 2e-6, "erf({x}) = {} want {want}", erf(x));
    }
    assert!((phi(0.0) - 0.5).abs() < 1e-6);
    assert!((phi(1.0) - 0.841_344_7).abs() < 2e-6);
}

/// Exact-ish Gaussian blur of a rounded rect by direct 2D summation on a fine grid.
fn brute_force(s: &BlurredRoundedRect, cx: f32, cy: f32) -> f32 {
    let sigma = s.sigma;
    let step = (sigma / 16.0).min(0.2);
    let reach = 4.5 * sigma;
    let inside = |x: f32, y: f32| -> bool {
        if x < s.x0 || x > s.x1 || y < s.y0 || y > s.y1 {
            return false;
        }
        let r = s.radius;
        let dx = if x < s.x0 + r { s.x0 + r - x } else if x > s.x1 - r { x - (s.x1 - r) } else { 0.0 };
        let dy = if y < s.y0 + r { s.y0 + r - y } else if y > s.y1 - r { y - (s.y1 - r) } else { 0.0 };
        dx * dx + dy * dy <= r * r
    };
    let mut sum = 0.0f64;
    let mut norm = 0.0f64;
    let n = (reach / step).ceil() as i32;
    for j in -n..=n {
        for i in -n..=n {
            let (dx, dy) = (i as f32 * step, j as f32 * step);
            let w = (-(dx * dx + dy * dy) / (2.0 * sigma * sigma)).exp() as f64;
            norm += w;
            if inside(cx + dx, cy + dy) {
                sum += w;
            }
        }
    }
    (sum / norm) as f32
}

#[test]
fn blurred_rounded_rect_matches_a_brute_force_gaussian() {
    let mut rng = Rng(0x5eed_1234_abcd);
    let mut worst = 0.0f32;
    for _ in 0..12 {
        let w = rng.range(10.0, 60.0);
        let h = rng.range(10.0, 60.0);
        let r = rng.range(0.0, w.min(h) * 0.5);
        let sigma = rng.range(1.0, 8.0);
        let s = BlurredRoundedRect::new(Rect::new(20.0, 20.0, w, h), r, sigma);
        for _ in 0..20 {
            // Points around the edges and corners, where the shape matters most.
            let cx = rng.range(20.0 - 2.0 * sigma, 20.0 + w + 2.0 * sigma);
            let cy = rng.range(20.0 - 2.0 * sigma, 20.0 + h + 2.0 * sigma);
            let d = (s.value(cx, cy) - brute_force(&s, cx, cy)).abs();
            worst = worst.max(d);
        }
    }
    eprintln!("largest difference from a true Gaussian: {worst}");
    assert!(worst < 0.012, "largest difference from a true Gaussian: {worst}");
}

#[test]
fn square_corners_are_exactly_separable() {
    let s = BlurredRoundedRect::new(Rect::new(10.0, 30.0, 50.0, 20.0), 0.0, 3.0);
    for &(cx, cy) in &[(8.0, 28.0), (35.0, 40.0), (61.5, 52.5), (10.0, 30.0)] {
        let want = (phi((60.0 - cx) / 3.0) - phi((10.0 - cx) / 3.0)) * (phi((50.0 - cy) / 3.0) - phi((30.0 - cy) / 3.0));
        assert!((s.value(cx, cy) - want).abs() < 1e-5);
    }
}

#[test]
fn row_painter_matches_the_per_pixel_formula() {
    let mut rng = Rng(0x0dd_ba11);
    for case in 0..200 {
        let rect = Rect::new(rng.range(-20.0, 120.0), rng.range(-20.0, 120.0), rng.range(1.0, 90.0), rng.range(1.0, 90.0));
        let radius = if case % 3 == 0 { 0.0 } else { rng.range(0.0, 40.0) };
        let blur = if case % 5 == 0 { 0.0 } else { rng.range(0.0, 30.0) };
        let spread = rng.range(-15.0, 15.0);
        let (ox, oy) = (rng.range(-20.0, 20.0), rng.range(-20.0, 20.0));
        let inset = case % 2 == 1;
        let Some(g) = shadow_geometry(rect, radius, ox, oy, blur, spread, inset) else { continue };
        let mut seen = vec![0.0f32; 200 * 200];
        paint_rows(&g, 0, 0, 200, 200, |x, y, a| {
            assert!((0..200).contains(&x) && (0..200).contains(&y), "case {case}: painted outside");
            seen[(y * 200 + x) as usize] = a;
        });
        for y in (0..200).step_by(3) {
            for x in (0..200).step_by(3) {
                let want = g.alpha_at(x as f32 + 0.5, y as f32 + 0.5);
                let got = seen[(y * 200 + x) as usize];
                assert!((want - got).abs() < 2e-4, "case {case} at ({x},{y}): rows {got} vs formula {want} ({g:?})");
            }
        }
    }
}

fn white(w: u32, h: u32) -> Canvas {
    let mut c = Canvas::new(w, h);
    c.clear_with_color(Rgba::new(255, 255, 255, 255));
    c
}

#[test]
fn outer_shadow_stays_outside_the_box_and_falls_off_evenly() {
    let mut c = white(200, 200);
    let rect = Rect::new(60.0, 60.0, 80.0, 80.0);
    c.draw_box_shadow(rect, nirvana_core::Radii::uniform(0.0), 0.0, 0.0, 20.0, 0.0, Rgba::new(0, 0, 0, 255), false);
    // Inside the border box nothing is painted (the box itself would cover it).
    for (x, y) in [(60, 60), (100, 100), (139, 139), (61, 138)] {
        assert_eq!(c.pixel_at(x, y), Rgba::new(255, 255, 255, 255), "inside at ({x},{y})");
    }
    // Same darkness at the same distance on all four sides.
    let d = |x, y| 255 - c.pixel_at(x, y).r as i32;
    for off in [1u32, 5, 10, 18] {
        let l = d(60 - off, 100);
        let r = d(139 + off, 100);
        let t = d(100, 60 - off);
        let b = d(100, 139 + off);
        assert!((l - r).abs() <= 1 && (l - t).abs() <= 1 && (l - b).abs() <= 1, "off {off}: {l} {r} {t} {b}");
    }
    // Darkest right at the edge, fading to nothing past twice the blur.
    assert!(d(59, 100) > d(55, 100) && d(55, 100) > d(48, 100) && d(48, 100) > d(42, 100));
    assert!(d(59, 100) > 100, "edge should be about half dark: {}", d(59, 100));
    assert_eq!(d(18, 100), 0);
}

#[test]
fn zero_blur_spread_shadow_is_a_crisp_ring() {
    // `box-shadow: 0 0 0 3px` is a common focus ring.
    let mut c = white(100, 100);
    c.draw_box_shadow(Rect::new(30.0, 30.0, 40.0, 40.0), nirvana_core::Radii::uniform(0.0), 0.0, 0.0, 0.0, 3.0, Rgba::new(0, 0, 255, 255), false);
    assert_eq!(c.pixel_at(29, 50), Rgba::new(0, 0, 255, 255));
    assert_eq!(c.pixel_at(27, 50), Rgba::new(0, 0, 255, 255));
    assert_eq!(c.pixel_at(25, 50), Rgba::new(255, 255, 255, 255));
    assert_eq!(c.pixel_at(50, 50), Rgba::new(255, 255, 255, 255));
    assert_eq!(c.pixel_at(71, 71), Rgba::new(0, 0, 255, 255));
}

#[test]
fn offset_moves_the_shadow() {
    let mut c = white(200, 200);
    c.draw_box_shadow(Rect::new(50.0, 50.0, 60.0, 60.0), nirvana_core::Radii::uniform(8.0), 10.0, 10.0, 6.0, 0.0, Rgba::new(0, 0, 0, 200), false);
    let d = |x, y| 255 - c.pixel_at(x, y).r as i32;
    assert!(d(105, 115) > d(55, 45), "shadow falls to the lower right");
    assert!(d(115, 80) > 60);
    assert!(d(45, 80) < 10);
}

#[test]
fn inset_shadow_stays_inside_and_darkens_the_edges() {
    let mut c = white(200, 200);
    let rect = Rect::new(50.0, 50.0, 100.0, 100.0);
    c.draw_box_shadow(rect, nirvana_core::Radii::uniform(12.0), 0.0, 0.0, 10.0, 0.0, Rgba::new(0, 0, 0, 255), true);
    let d = |x, y| 255 - c.pixel_at(x, y).r as i32;
    for (x, y) in [(49, 100), (151, 100), (100, 49), (100, 151), (20, 20)] {
        assert_eq!(d(x, y), 0, "outside at ({x},{y})");
    }
    assert!(d(51, 100) > d(60, 100) && d(60, 100) > d(75, 100));
    assert_eq!(d(100, 100), 0, "centre stays clear");
    // An inset shadow whose spread swallows the box fills it.
    let mut c = white(60, 60);
    c.draw_box_shadow(Rect::new(10.0, 10.0, 40.0, 40.0), nirvana_core::Radii::uniform(0.0), 0.0, 0.0, 0.0, 30.0, Rgba::new(255, 0, 0, 255), true);
    assert_eq!(c.pixel_at(30, 30), Rgba::new(255, 0, 0, 255));
    assert_eq!(c.pixel_at(5, 30), Rgba::new(255, 255, 255, 255));
}

#[test]
fn shadow_respects_the_clip() {
    use nirvana_gfx::display_list::{DisplayCommand, DisplayList};
    let mut list = DisplayList::new();
    list.push(DisplayCommand::SolidColor { rect: Rect::new(0.0, 0.0, 200.0, 200.0), color: Rgba::new(255, 255, 255, 255) });
    list.push(DisplayCommand::PushClip { rect: Rect::new(0.0, 0.0, 100.0, 200.0) });
    list.push(DisplayCommand::BoxShadow {
        rect: Rect::new(80.0, 80.0, 40.0, 40.0),
        radius: nirvana_core::Radii::uniform(0.0),
        offset_x: 0.0,
        offset_y: 0.0,
        blur: 10.0,
        spread: 0.0,
        color: Rgba::new(0, 0, 0, 255),
        inset: false,
    });
    list.push(DisplayCommand::PopClip);
    let mut c = Canvas::new(200, 200);
    c.render_display_list_with_scale(&list, 0.0, 0.0, 1.0);
    assert!(c.pixel_at(75, 100).r < 250, "left side shadow painted");
    assert_eq!(c.pixel_at(125, 100), Rgba::new(255, 255, 255, 255), "right side clipped");
}

#[test]
fn big_blurred_shadow_is_fast() {
    // A full-width card shadow at phone scale.
    let mut c = white(1080, 2400);
    let t = std::time::Instant::now();
    for i in 0..20 {
        let y = 40.0 + i as f32 * 115.0;
        c.draw_box_shadow(Rect::new(40.0, y, 1000.0, 90.0), nirvana_core::Radii::uniform(22.0), 0.0, 11.0, 66.0, 0.0, Rgba::new(0, 0, 0, 60), false);
    }
    let ms = t.elapsed().as_secs_f32() * 1000.0;
    assert!(ms < 1500.0, "20 large shadows took {ms} ms");
}
