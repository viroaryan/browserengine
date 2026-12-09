//! Animation decoding: hand-built GIF and APNG files exercise the frame compositing,
//! delays, disposal and loop-count parsing. (Animated WebP is covered by
//! `codec_test.rs::animated_webp_decodes_all_frames_and_matches_reference`.)

use nirvana_gfx::codec::{gif, png};
use nirvana_gfx::image::decode_animated_image;

const MAX_PIXELS: usize = 1 << 22;

/// GIF pieces: logical screen, two 2x1 frames over a 3-colour table, 200 ms apart,
/// NETSCAPE loop-forever, frame 1 disposed to background before frame 2.
fn two_frame_gif() -> Vec<u8> {
    let mut g = Vec::new();
    g.extend_from_slice(b"GIF89a");
    g.extend_from_slice(&[2, 0, 1, 0]); // 2x1 logical screen
    g.extend_from_slice(&[0x80, 0x00, 0x00]); // global table (2 entries), black background
    g.extend_from_slice(&[255, 0, 0, 0, 0, 255]); // red, blue
    // NETSCAPE2.0: loop forever.
    g.extend_from_slice(&[0x21, 0xFF, 0x0B]);
    g.extend_from_slice(b"NETSCAPE2.0");
    g.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
    let frame = |index: u8| {
        let mut f = Vec::new();
        f.extend_from_slice(&[0x21, 0xF9, 0x04, 0x04, 0x14, 0x00, 0x00, 0x00]); // GCE, 200 ms, background disposal
        f.push(0x2C);
        f.extend_from_slice(&[0, 0, 0, 0, 2, 0, 1, 0]); // 2x1 at (0,0)
        f.push(0x00); // flags: no local table, no interlace
        f.push(2); // min LZW code size
        // clear(4), index, index, eoi(5) as 3-bit codes, LSB packed.
        let bits = [(4u32, 3), (index as u32, 3), (index as u32, 3), (5u32, 3)];
        let mut acc = 0u32;
        let mut at = 0u32;
        for (code, w) in bits {
            acc |= code << at;
            at += w;
        }
        let data = [(acc & 0xFF) as u8, (acc >> 8) as u8];
        f.push(2);
        f.extend_from_slice(&data);
        f.push(0);
        f
    };
    g.extend_from_slice(&frame(0)); // red (palette index 0)
    g.extend_from_slice(&frame(1)); // blue (palette index 1)
    g.push(0x3B);
    g
}

#[test]
fn gif_animation_decodes_every_frame() {
    let bytes = two_frame_gif();
    // The still path shows the first frame only.
    let still = gif::decode(&bytes, MAX_PIXELS).expect("still decode");
    assert_eq!((still.width, still.height), (2, 1));
    assert_eq!(still.pixels[..4], [255, 0, 0, 255]);

    let anim = gif::decode_animated(&bytes, MAX_PIXELS).expect("animated decode");
    assert_eq!(anim.loop_count, 0, "NETSCAPE 0 = loop forever");
    assert_eq!(anim.frames.len(), 2);
    assert_eq!(anim.frames[0].image.pixels[..4], [255, 0, 0, 255], "frame 0 is red");
    assert_eq!(anim.frames[1].image.pixels[..4], [0, 0, 255, 255], "frame 1 is blue over the cleared canvas");
    assert_eq!(anim.frames[0].duration_ms, 200);
    assert_eq!(anim.frames[1].duration_ms, 200);

    let api = decode_animated_image(&bytes).expect("decode_animated_image on a GIF");
    assert_eq!(api.frames.len(), 2);
    assert_eq!(api.loop_count, 0);
}

// ----------------------------------------------------------------------------- APNG

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&[0; 4]); // CRC; the decoder skips it.
}

/// A zlib stream of one stored (uncompressed) DEFLATE block: filter byte + one RGBA pixel.
fn zlib_stored(scanline: &[u8]) -> Vec<u8> {
    let mut z = vec![0x78, 0x01];
    z.push(0x01); // BFINAL=1, stored
    z.extend_from_slice(&(scanline.len() as u16).to_le_bytes());
    z.extend_from_slice(&(!(scanline.len() as u16)).to_le_bytes());
    z.extend_from_slice(scanline);
    z.extend_from_slice(&[0, 0, 0, 0]); // Adler-32; not verified by the decoder.
    z
}

/// 1x1 RGBA APNG: default image red, then a `fcTL` + `fdAT` frame at 50 ms in blue.
fn one_pixel_apng() -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    chunk(&mut p, b"IHDR", &{
        let mut d = Vec::new();
        d.extend_from_slice(&1u32.to_be_bytes());
        d.extend_from_slice(&1u32.to_be_bytes());
        d.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        d
    });
    chunk(&mut p, b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]); // 2 frames, loop forever
    chunk(&mut p, b"IDAT", &zlib_stored(&[0, 255, 0, 0, 255])); // red, frame 0
    chunk(&mut p, b"fcTL", &{
        let mut d = Vec::new();
        d.extend_from_slice(&0u32.to_be_bytes()); // sequence 0
        d.extend_from_slice(&0u32.to_be_bytes()); // x
        d.extend_from_slice(&0u32.to_be_bytes()); // y
        d.extend_from_slice(&1u32.to_be_bytes()); // w
        d.extend_from_slice(&1u32.to_be_bytes()); // h
        d.extend_from_slice(&50u16.to_be_bytes()); // delay_num
        d.extend_from_slice(&1000u16.to_be_bytes()); // delay_den
        d.extend_from_slice(&[0, 0]); // dispose none, blend source
        d
    });
    chunk(&mut p, b"fdAT", &{
        let mut d = Vec::new();
        d.extend_from_slice(&1u32.to_be_bytes()); // sequence 1
        d.extend_from_slice(&zlib_stored(&[0, 0, 0, 255, 255])); // blue
        d
    });
    chunk(&mut p, b"IEND", &[]);
    p
}

#[test]
fn apng_decodes_default_image_and_frames() {
    let bytes = one_pixel_apng();

    // The still path ignores APNG chunks: it renders the default image.
    let still = png::decode(&bytes, MAX_PIXELS).expect("still decode");
    assert_eq!(still.pixels, vec![255, 0, 0, 255]);

    let anim = png::decode_animated(&bytes, MAX_PIXELS).expect("apng decode");
    assert_eq!(anim.loop_count, 0);
    assert_eq!(anim.frames.len(), 2, "default image + one fdAT frame");
    assert_eq!(anim.frames[0].image.pixels, vec![255, 0, 0, 255]);
    assert_eq!(anim.frames[1].image.pixels, vec![0, 0, 255, 255]);
    assert_eq!(anim.frames[0].duration_ms, 0, "default image has no fcTL");
    assert_eq!(anim.frames[1].duration_ms, 50);
}

#[test]
fn plain_png_is_a_single_frame_animation() {
    // A PNG without `acTL` decodes as a single 0-duration frame.
    let mut p = Vec::new();
    p.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    chunk(&mut p, b"IHDR", &{
        let mut d = Vec::new();
        d.extend_from_slice(&1u32.to_be_bytes());
        d.extend_from_slice(&1u32.to_be_bytes());
        d.extend_from_slice(&[8, 6, 0, 0, 0]);
        d
    });
    chunk(&mut p, b"IDAT", &zlib_stored(&[0, 255, 0, 0, 255]));
    chunk(&mut p, b"IEND", &[]);

    let anim = png::decode_animated(&p, MAX_PIXELS).expect("plain png");
    assert_eq!(anim.frames.len(), 1);
    assert_eq!(anim.frames[0].duration_ms, 0);
    assert_eq!(anim.frames[0].image.pixels, vec![255, 0, 0, 255]);
    assert_eq!(anim.loop_count, 0);
}
