//! Image comparison metrics between the reference screenshot and Nirvana's render.

/// An RGBA8 image.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    fn px(&self, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * self.width + x) * 4) as usize;
        // Composite over white so transparent pixels compare like an opaque page.
        let a = self.rgba[i + 3] as u32;
        let blend = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
        [blend(self.rgba[i]), blend(self.rgba[i + 1]), blend(self.rgba[i + 2])]
    }
}

pub struct Comparison {
    /// Percentage of 8x8 blocks whose average colour matches (max channel delta ≤ 24).
    pub block_score: f64,
    /// Same, but only over blocks where either image has visible content (not flat
    /// page background). Most sensitive to layout and missing content.
    pub content_score: f64,
    /// 100 - mean absolute per-pixel difference (as a percentage of full scale).
    pub pixel_score: f64,
    /// Diff visualisation: reference dimmed to grey, mismatching blocks tinted red.
    pub heatmap: Image,
}

const BLOCK: u32 = 8;
const TOLERANCE: i32 = 24;

struct BlockStats {
    mean: [f64; 3],
    /// Max deviation from the block mean: high when the block holds text/edges.
    busy: bool,
}

fn block_stats(img: &Image, bx: u32, by: u32, w: u32, h: u32) -> BlockStats {
    let (x0, y0) = (bx * BLOCK, by * BLOCK);
    let (x1, y1) = ((x0 + BLOCK).min(w), (y0 + BLOCK).min(h));
    let mut sum = [0f64; 3];
    let mut n = 0f64;
    for y in y0..y1 {
        for x in x0..x1 {
            let p = img.px(x, y);
            for c in 0..3 {
                sum[c] += p[c] as f64;
            }
            n += 1.0;
        }
    }
    let mean = [sum[0] / n, sum[1] / n, sum[2] / n];
    let mut busy = false;
    'outer: for y in y0..y1 {
        for x in x0..x1 {
            let p = img.px(x, y);
            if (0..3).any(|c| (p[c] as f64 - mean[c]).abs() > 40.0) {
                busy = true;
                break 'outer;
            }
        }
    }
    BlockStats { mean, busy }
}

/// Most common block colour: treated as the page background.
fn dominant_color(blocks: &[BlockStats]) -> [f64; 3] {
    let mut counts: std::collections::HashMap<[u8; 3], usize> = Default::default();
    for b in blocks {
        let key = [
            (b.mean[0] as u8) & 0xF0,
            (b.mean[1] as u8) & 0xF0,
            (b.mean[2] as u8) & 0xF0,
        ];
        *counts.entry(key).or_default() += 1;
    }
    let best = counts.into_iter().max_by_key(|(_, c)| *c).map(|(k, _)| k);
    best.map(|k| [k[0] as f64 + 8.0, k[1] as f64 + 8.0, k[2] as f64 + 8.0])
        .unwrap_or([255.0; 3])
}

fn differs(a: &[f64; 3], b: &[f64; 3], tol: f64) -> bool {
    (0..3).any(|c| (a[c] - b[c]).abs() > tol)
}

pub fn compare(reference: &Image, actual: &Image) -> Comparison {
    let w = reference.width.min(actual.width);
    let h = reference.height.min(actual.height);
    let (bw, bh) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));

    let mut ref_blocks = Vec::with_capacity((bw * bh) as usize);
    let mut act_blocks = Vec::with_capacity((bw * bh) as usize);
    for by in 0..bh {
        for bx in 0..bw {
            ref_blocks.push(block_stats(reference, bx, by, w, h));
            act_blocks.push(block_stats(actual, bx, by, w, h));
        }
    }
    let ref_bg = dominant_color(&ref_blocks);
    let act_bg = dominant_color(&act_blocks);

    let mut matched = 0usize;
    let mut content_total = 0usize;
    let mut content_matched = 0usize;
    let mut mismatched = vec![false; ref_blocks.len()];
    for (i, (r, a)) in ref_blocks.iter().zip(&act_blocks).enumerate() {
        let ok = !differs(&r.mean, &a.mean, TOLERANCE as f64);
        if ok {
            matched += 1;
        } else {
            mismatched[i] = true;
        }
        let is_content = r.busy
            || a.busy
            || differs(&r.mean, &ref_bg, 12.0)
            || differs(&a.mean, &act_bg, 12.0);
        if is_content {
            content_total += 1;
            if ok {
                content_matched += 1;
            }
        }
    }

    let mut abs_sum = 0f64;
    let mut heat = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let r = reference.px(x, y);
            let a = actual.px(x, y);
            abs_sum += (0..3).map(|c| (r[c] as f64 - a[c] as f64).abs()).sum::<f64>();
            let grey = ((r[0] as u32 + r[1] as u32 + r[2] as u32) / 3) as u8;
            let faded = 160 + grey / 3;
            let i = ((y * w + x) * 4) as usize;
            let block = ((y / BLOCK) * bw + x / BLOCK) as usize;
            if mismatched[block] {
                heat[i..i + 4].copy_from_slice(&[230, faded / 3, faded / 3, 255]);
            } else {
                heat[i..i + 4].copy_from_slice(&[faded, faded, faded, 255]);
            }
        }
    }
    let total_blocks = ref_blocks.len().max(1);
    let pixels = (w as f64 * h as f64 * 3.0).max(1.0);
    Comparison {
        block_score: matched as f64 * 100.0 / total_blocks as f64,
        content_score: if content_total == 0 {
            100.0
        } else {
            content_matched as f64 * 100.0 / content_total as f64
        },
        pixel_score: 100.0 - abs_sum / pixels / 255.0 * 100.0,
        heatmap: Image {
            width: w,
            height: h,
            rgba: heat,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, c: [u8; 3]) -> Image {
        let mut rgba = Vec::new();
        for _ in 0..w * h {
            rgba.extend_from_slice(&[c[0], c[1], c[2], 255]);
        }
        Image { width: w, height: h, rgba }
    }

    #[test]
    fn identical_images_score_100() {
        let a = solid(32, 32, [10, 200, 30]);
        let b = solid(32, 32, [10, 200, 30]);
        let c = compare(&a, &b);
        assert_eq!(c.block_score, 100.0);
        assert_eq!(c.content_score, 100.0);
        assert!(c.pixel_score > 99.9);
    }

    #[test]
    fn missing_content_lowers_content_score() {
        let reference = {
            let mut img = solid(64, 64, [255, 255, 255]);
            for y in 0..16 {
                for x in 0..64 {
                    let i = ((y * 64 + x) * 4) as usize;
                    img.rgba[i..i + 3].copy_from_slice(&[0, 0, 200]);
                }
            }
            img
        };
        let actual = solid(64, 64, [255, 255, 255]);
        let c = compare(&reference, &actual);
        assert!(c.block_score < 80.0);
        assert!(c.content_score < 10.0);
    }
}
