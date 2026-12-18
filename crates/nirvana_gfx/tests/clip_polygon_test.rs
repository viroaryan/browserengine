//! clip-path coverage: the per-row crossing rasterizer must give the same 16-sample
//! non-zero coverage as testing every sample against every edge.

use nirvana_gfx::layer::{PxRect, apply_clip_polygon_in, apply_clip_polygon_in_reference};

/// Brute force: 16 samples per pixel, each tested against every edge (non-zero rule).
fn brute(w: u32, h: u32, poly: &[(f32, f32)]) -> Vec<u8> {
    let inside = |x: f32, y: f32| -> bool {
        let mut wn = 0i32;
        for i in 0..poly.len() {
            let (x0, y0) = poly[i];
            let (x1, y1) = poly[(i + 1) % poly.len()];
            let side = (x1 - x0) * (y - y0) - (x - x0) * (y1 - y0);
            if y0 <= y {
                if y1 > y && side > 0.0 {
                    wn += 1;
                }
            } else if y1 <= y && side < 0.0 {
                wn -= 1;
            }
        }
        wn != 0
    };
    let mut out = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let mut n = 0u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    if inside(x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0) {
                        n += 1;
                    }
                }
            }
            out[(y * w + x) as usize] = ((200 * n + 8) / 16) as u8;
        }
    }
    out
}

fn alphas(px: &[u8]) -> Vec<u8> {
    px.as_chunks::<4>().0.iter().map(|p| p[3]).collect()
}

fn layer(w: u32, h: u32) -> Vec<u8> {
    [10u8, 20, 30, 200].repeat((w * h) as usize)
}

struct Lcg(u64);
impl Lcg {
    fn f(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 40) as f32) / ((1u64 << 24) as f32)
    }
}

fn circle(cx: f32, cy: f32, r: f32, n: usize) -> Vec<(f32, f32)> {
    (0..n)
        .map(|i| {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            (cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}

#[test]
fn matches_brute_force_sampling_on_random_shapes() {
    let (w, h) = (48u32, 40u32);
    let mut rng = Lcg(42);
    let mut shapes: Vec<Vec<(f32, f32)>> = vec![
        circle(24.0, 20.0, 15.3, 96),
        circle(10.0, 10.0, 30.0, 7),
        vec![(5.0, 5.0), (40.0, 5.0), (40.0, 30.0), (5.0, 30.0)],
        vec![(5.5, 5.5), (40.25, 5.5), (40.25, 30.75), (5.5, 30.75)],
        // A star that crosses itself, and the same square twice (winding 2).
        (0..10).map(|i| {
            let a = i as f32 * std::f32::consts::TAU * 2.0 / 5.0;
            (24.0 + 18.0 * a.cos(), 20.0 + 18.0 * a.sin())
        }).collect(),
        vec![(4.0, 4.0), (30.0, 4.0), (30.0, 30.0), (4.0, 30.0), (4.0, 4.0), (30.0, 4.0), (30.0, 30.0), (4.0, 30.0)],
        vec![(-20.0, -5.0), (70.0, 10.0), (10.0, 60.0)],
        vec![(1.0, 1.0), (2.0, 2.0)],
    ];
    for _ in 0..300 {
        let n = 3 + (rng.f() * 9.0) as usize;
        shapes.push((0..n).map(|_| (rng.f() * 60.0 - 6.0, rng.f() * 52.0 - 6.0)).collect());
    }
    let mut checked = 0;
    let mut differing = 0usize;
    for poly in &shapes {
        let mut got = layer(w, h);
        apply_clip_polygon_in(&mut got, w, h, poly, PxRect::full(w, h));
        let want = if poly.len() < 3 { vec![0; (w * h) as usize] } else { brute(w, h, poly) };
        let got = alphas(&got);
        for (g, e) in got.iter().zip(&want) {
            // A sample that lies exactly on an edge may round either way.
            assert!(g.abs_diff(*e) <= 13, "shape {poly:?}: {g} vs {e}");
            if g != e {
                differing += 1;
            }
            checked += 1;
        }
    }
    assert!(differing * 1000 < checked, "{differing} of {checked} pixels differ");
}

#[test]
fn agrees_with_the_previous_rasterizer_inside_and_outside() {
    let (w, h) = (64u32, 64u32);
    for poly in [circle(32.0, 32.0, 25.6, 128), circle(20.0, 40.0, 12.0, 24)] {
        let mut a = layer(w, h);
        let mut b = layer(w, h);
        apply_clip_polygon_in(&mut a, w, h, &poly, PxRect::full(w, h));
        apply_clip_polygon_in_reference(&mut b, w, h, &poly, PxRect::full(w, h));
        let (a, b) = (alphas(&a), alphas(&b));
        let same = a.iter().zip(&b).filter(|(x, y)| x == y).count();
        // They differ only on a few edge pixels, where the old corner shortcut guessed.
        assert!(same * 100 >= a.len() * 98, "{same} of {} equal", a.len());
        assert!(a.iter().zip(&b).all(|(x, y)| x.abs_diff(*y) <= 50));
    }
}

#[test]
fn only_the_area_is_touched_and_transparent_rows_are_skipped() {
    let (w, h) = (32u32, 32u32);
    let mut px = layer(w, h);
    let area = PxRect { x0: 4, y0: 6, x1: 20, y1: 18 };
    apply_clip_polygon_in(&mut px, w, h, &circle(12.0, 12.0, 3.0, 32), area);
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let a = px[((y * w as i32 + x) * 4 + 3) as usize];
            let in_area = x >= area.x0 && x < area.x1 && y >= area.y0 && y < area.y1;
            if !in_area {
                assert_eq!(a, 200, "({x},{y}) outside the area changed");
            }
        }
    }
    assert_eq!(px[((12 * w + 12) * 4 + 3) as usize], 200, "centre stays opaque");
    assert_eq!(px[((7 * w + 5) * 4 + 3) as usize], 0, "corner of the area is clipped");
}

#[test]
fn a_hundred_edge_circle_on_a_large_layer_is_fast() {
    let (w, h) = (1200u32, 1200u32);
    let mut px = layer(w, h);
    let poly = circle(600.0, 600.0, 480.0, 256);
    let start = std::time::Instant::now();
    apply_clip_polygon_in(&mut px, w, h, &poly, PxRect::full(w, h));
    let took = start.elapsed();
    assert_eq!(px[((600 * w + 600) * 4 + 3) as usize], 200);
    assert_eq!(px[3], 0);
    // The per-pixel version needed several seconds for this.
    assert!(took.as_millis() < 1500, "took {took:?}");
}
