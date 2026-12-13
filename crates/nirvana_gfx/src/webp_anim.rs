//! Animated WebP (`VP8X` + `ANIM` + `ANMF`) Multi-Frame Demuxer & Canvas Compositor
//! (`#![forbid(unsafe_code)]`).
//!
//! Fixes the single-frame animated WebP limitation by parsing the extended `RIFF`/`WEBP`
//! container (`VP8X` canvas dimensions, `ANIM` background color & loop count, and every
//! `ANMF` frame's sub-rectangle, duration, alpha-blending flag, and disposal method),
//! re-wrapping each frame's `VP8 `/`VP8L`/`ALPH` sub-chunks into a standalone WebP image,
//! decoding through `crate::image::decode_image`, and compositing every frame onto the
//! persistent RGBA8 canvas.
#![forbid(unsafe_code)]

use crate::image::{DecodedImage, ImageError, decode_image};

/// One decoded & composited frame of an Animated WebP.
#[derive(Debug, Clone)]
pub struct AnimatedWebpFrame {
    pub width: u32,
    pub height: u32,
    pub duration_ms: u32,
    /// Full-canvas composited RGBA8 pixels (`width * height * 4`).
    pub rgba: Vec<u8>,
}

/// Decoded Animated WebP sequence.
#[derive(Debug, Clone)]
pub struct AnimatedWebp {
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub bg_rgba: [u8; 4],
    /// `0` means loop forever per WebP container spec.
    pub loop_count: u16,
    pub frames: Vec<AnimatedWebpFrame>,
}

/// Raw `ANMF` frame descriptor extracted from the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnmfHeader {
    pub frame_x: u32,
    pub frame_y: u32,
    pub frame_width: u32,
    pub frame_height: u32,
    pub duration_ms: u32,
    /// `true` = do NOT alpha-blend (overwrite destination); `false` = alpha-blend over canvas.
    pub no_blend: bool,
    /// `true` = dispose frame rect to `ANIM` background color after displaying.
    pub dispose_to_bg: bool,
}

/// Returns `true` if `data` is an extended animated WebP (`RIFF`/`WEBP`/`VP8X` with animation flag `0x02`).
pub fn is_animated_webp(data: &[u8]) -> bool {
    if data.len() < 30 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return false;
    }
    if &data[12..16] != b"VP8X" {
        return false;
    }
    let flags = data[20];
    (flags & 0x02) != 0
}

/// Parses and decodes every frame of an Animated WebP container into full-canvas RGBA8 frames.
pub fn decode_animated_webp(data: &[u8]) -> Result<AnimatedWebp, ImageError> {
    if data.len() < 30 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err(ImageError::DecodeFailed("not a RIFF WEBP container".into()));
    }

    let mut canvas_width = 0u32;
    let mut canvas_height = 0u32;
    let mut bg_rgba = [0u8; 4];
    let mut loop_count = 0u16;
    let mut raw_frames: Vec<(AnmfHeader, Vec<u8>)> = Vec::new();

    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let fourcc = &data[pos..pos + 4];
        let chunk_len = u32::from_le_bytes([
            data[pos + 4],
            data[pos + 5],
            data[pos + 6],
            data[pos + 7],
        ]) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.saturating_add(chunk_len).min(data.len());
        let payload = &data[payload_start..payload_end];

        match fourcc {
            b"VP8X" if payload.len() >= 10 => {
                canvas_width = read_u24_le(payload, 4) + 1;
                canvas_height = read_u24_le(payload, 7) + 1;
            }
            b"ANIM" if payload.len() >= 6 => {
                // WebP ANIM background color is BGRA in little-endian u32.
                bg_rgba = [payload[2], payload[1], payload[0], payload[3]];
                loop_count = u16::from_le_bytes([payload[4], payload[5]]);
            }
            b"ANMF" if payload.len() >= 16 => {
                let hdr = parse_anmf_header(payload);
                let sub_webp = wrap_anmf_frame_as_webp(hdr.frame_width, hdr.frame_height, &payload[16..]);
                raw_frames.push((hdr, sub_webp));
            }
            _ => {}
        }

        // RIFF chunks are padded to even byte offsets.
        pos = payload_start.saturating_add(chunk_len + (chunk_len & 1));
    }

    // Fallback: if no ANMF chunks exist, decode as a single-frame WebP.
    if raw_frames.is_empty() {
        let single = decode_image(data)?;
        return Ok(AnimatedWebp {
            canvas_width: single.width,
            canvas_height: single.height,
            bg_rgba: [0, 0, 0, 0],
            loop_count: 1,
            frames: vec![AnimatedWebpFrame {
                width: single.width,
                height: single.height,
                duration_ms: 0,
                rgba: single.rgba_pixels,
            }],
        });
    }

    if canvas_width == 0 || canvas_height == 0 {
        return Err(ImageError::InvalidDimensions);
    }
    if (canvas_width as u64) * (canvas_height as u64) > 33_554_432 {
        return Err(ImageError::InvalidDimensions);
    }

    let mut canvas = vec![0u8; (canvas_width as usize) * (canvas_height as usize) * 4];
    fill_rect(&mut canvas, canvas_width, canvas_height, 0, 0, canvas_width, canvas_height, bg_rgba);

    let mut frames = Vec::with_capacity(raw_frames.len());
    for (hdr, sub_webp) in raw_frames {
        let decoded: DecodedImage = decode_image(&sub_webp)?;
        composite_frame(
            &mut canvas,
            canvas_width,
            canvas_height,
            &decoded,
            hdr.frame_x,
            hdr.frame_y,
            hdr.no_blend,
        );
        frames.push(AnimatedWebpFrame {
            width: canvas_width,
            height: canvas_height,
            duration_ms: hdr.duration_ms,
            rgba: canvas.clone(),
        });
        if hdr.dispose_to_bg {
            fill_rect(
                &mut canvas,
                canvas_width,
                canvas_height,
                hdr.frame_x,
                hdr.frame_y,
                hdr.frame_width,
                hdr.frame_height,
                bg_rgba,
            );
        }
    }

    Ok(AnimatedWebp { canvas_width, canvas_height, bg_rgba, loop_count, frames })
}

/// Parses the 16-byte `ANMF` frame header per WebP Container Specification §4.2.
pub fn parse_anmf_header(payload: &[u8]) -> AnmfHeader {
    let frame_x = read_u24_le(payload, 0) * 2;
    let frame_y = read_u24_le(payload, 3) * 2;
    let frame_width = read_u24_le(payload, 6) + 1;
    let frame_height = read_u24_le(payload, 9) + 1;
    let duration_ms = read_u24_le(payload, 12);
    let flags = payload[15];
    let dispose_to_bg = (flags & 0x01) != 0;
    let no_blend = (flags & 0x02) != 0;
    AnmfHeader { frame_x, frame_y, frame_width, frame_height, duration_ms, no_blend, dispose_to_bg }
}

/// Re-wraps an `ANMF` frame's inner sub-chunks (`ALPH` + `VP8 ` or `VP8L`) into a valid standalone
/// `RIFF`/`WEBP` file so the single-frame WebP decoder can decode it cleanly.
pub fn wrap_anmf_frame_as_webp(frame_w: u32, frame_h: u32, sub_chunks: &[u8]) -> Vec<u8> {
    let has_alph = sub_chunks.len() >= 4 && &sub_chunks[0..4] == b"ALPH";
    let mut body = Vec::with_capacity(sub_chunks.len() + 24);
    body.extend_from_slice(b"WEBP");
    if has_alph {
        // Extended WebP with alpha flag (0x10) so decoder processes ALPH + VP8!
        body.extend_from_slice(b"VP8X");
        body.extend_from_slice(&10u32.to_le_bytes());
        let mut vp8x = [0u8; 10];
        vp8x[0] = 0x10;
        write_u24_le(&mut vp8x, 4, frame_w.saturating_sub(1));
        write_u24_le(&mut vp8x, 7, frame_h.saturating_sub(1));
        body.extend_from_slice(&vp8x);
    }
    body.extend_from_slice(sub_chunks);
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Helper to build a valid animated WebP container from standalone single-frame WebP blobs (for tests & tools).
pub fn build_animated_webp(
    canvas_w: u32,
    canvas_h: u32,
    bg_rgba: [u8; 4],
    loop_count: u16,
    frames: &[(AnmfHeader, &[u8])],
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"WEBP");

    // VP8X chunk (animation flag 0x02 | alpha flag 0x10)
    body.extend_from_slice(b"VP8X");
    body.extend_from_slice(&10u32.to_le_bytes());
    let mut vp8x = [0u8; 10];
    vp8x[0] = 0x12;
    write_u24_le(&mut vp8x, 4, canvas_w.saturating_sub(1));
    write_u24_le(&mut vp8x, 7, canvas_h.saturating_sub(1));
    body.extend_from_slice(&vp8x);

    // ANIM chunk
    body.extend_from_slice(b"ANIM");
    body.extend_from_slice(&6u32.to_le_bytes());
    body.extend_from_slice(&[bg_rgba[2], bg_rgba[1], bg_rgba[0], bg_rgba[3]]);
    body.extend_from_slice(&loop_count.to_le_bytes());

    // ANMF chunks
    for (hdr, sub_chunks) in frames {
        let mut anmf = Vec::with_capacity(16 + sub_chunks.len());
        let mut h = [0u8; 16];
        write_u24_le(&mut h, 0, hdr.frame_x / 2);
        write_u24_le(&mut h, 3, hdr.frame_y / 2);
        write_u24_le(&mut h, 6, hdr.frame_width.saturating_sub(1));
        write_u24_le(&mut h, 9, hdr.frame_height.saturating_sub(1));
        write_u24_le(&mut h, 12, hdr.duration_ms);
        h[15] = u8::from(hdr.dispose_to_bg) | (u8::from(hdr.no_blend) << 1);
        anmf.extend_from_slice(&h);
        anmf.extend_from_slice(sub_chunks);

        body.extend_from_slice(b"ANMF");
        body.extend_from_slice(&(anmf.len() as u32).to_le_bytes());
        body.extend_from_slice(&anmf);
        if anmf.len() % 2 == 1 {
            body.push(0);
        }
    }

    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn composite_frame(
    canvas: &mut [u8],
    cw: u32,
    ch: u32,
    frame: &DecodedImage,
    fx: u32,
    fy: u32,
    no_blend: bool,
) {
    for y in 0..frame.height {
        let dy = fy + y;
        if dy >= ch {
            break;
        }
        for x in 0..frame.width {
            let dx = fx + x;
            if dx >= cw {
                break;
            }
            let si = (y as usize * frame.width as usize + x as usize) * 4;
            let di = (dy as usize * cw as usize + dx as usize) * 4;
            if si + 3 >= frame.rgba_pixels.len() || di + 3 >= canvas.len() {
                continue;
            }
            let sr = frame.rgba_pixels[si];
            let sg = frame.rgba_pixels[si + 1];
            let sb = frame.rgba_pixels[si + 2];
            let sa = frame.rgba_pixels[si + 3];
            if no_blend || sa == 255 {
                canvas[di] = sr;
                canvas[di + 1] = sg;
                canvas[di + 2] = sb;
                canvas[di + 3] = sa;
            } else if sa > 0 {
                let dr = canvas[di] as f32 / 255.0;
                let dg = canvas[di + 1] as f32 / 255.0;
                let db = canvas[di + 2] as f32 / 255.0;
                let da = canvas[di + 3] as f32 / 255.0;
                let saf = sa as f32 / 255.0;
                let out_a = saf + da * (1.0 - saf);
                if out_a > 1e-6 {
                    canvas[di] = (((sr as f32 / 255.0) * saf + dr * da * (1.0 - saf)) / out_a * 255.0 + 0.5) as u8;
                    canvas[di + 1] = (((sg as f32 / 255.0) * saf + dg * da * (1.0 - saf)) / out_a * 255.0 + 0.5) as u8;
                    canvas[di + 2] = (((sb as f32 / 255.0) * saf + db * da * (1.0 - saf)) / out_a * 255.0 + 0.5) as u8;
                    canvas[di + 3] = (out_a * 255.0 + 0.5) as u8;
                }
            }
        }
    }
}

fn fill_rect(buf: &mut [u8], cw: u32, ch: u32, rx: u32, ry: u32, rw: u32, rh: u32, rgba: [u8; 4]) {
    let x1 = rx.saturating_add(rw).min(cw);
    let y1 = ry.saturating_add(rh).min(ch);
    for y in ry..y1 {
        for x in rx..x1 {
            let i = (y as usize * cw as usize + x as usize) * 4;
            buf[i..i + 4].copy_from_slice(&rgba);
        }
    }
}

fn read_u24_le(b: &[u8], off: usize) -> u32 {
    (b[off] as u32) | ((b[off + 1] as u32) << 8) | ((b[off + 2] as u32) << 16)
}

fn write_u24_le(b: &mut [u8], off: usize, v: u32) {
    b[off] = (v & 0xFF) as u8;
    b[off + 1] = ((v >> 8) & 0xFF) as u8;
    b[off + 2] = ((v >> 16) & 0xFF) as u8;
}
