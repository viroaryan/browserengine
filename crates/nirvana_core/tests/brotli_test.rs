//! The engine's own Brotli decoder: RFC/libbrotli test streams, error cases, and an
//! optional comparison with the `brotli-decompressor` crate on real downloads.

use nirvana_core::brotli::{decompress, LIMIT_EXCEEDED};
use std::io::Read;

const LIMIT: usize = 64 << 20;

#[test]
fn single_byte_and_empty_streams() {
    assert_eq!(decompress(&[0x0b, 0x00, 0x80, 0x58, 0x03], LIMIT).unwrap(), b"X");
    assert_eq!(decompress(&[0x06], LIMIT).unwrap(), b"");
}

#[test]
fn ten_x_ten_y() {
    let out = decompress(&[0x1b, 0x13, 0x00, 0x00, 0xa4, 0xb0, 0xb2, 0xea, 0x81, 0x47, 0x02, 0x8a], LIMIT).unwrap();
    assert_eq!(out, b"XXXXXXXXXXYYYYYYYYYY");
}

const QUICK_FOX: [u8; 58] = [
    0x5B, 0xFF, 0xAF, 0x02, 0xC0, 0x22, 0x79, 0x5C, 0xFB, 0x5A, 0x8C, 0x42, 0x3B, 0xF4, 0x25, 0x55, 0x19, 0x5A, 0x92, 0x99, 0xB1,
    0x35, 0xC8, 0x19, 0x9E, 0x9E, 0x0A, 0x7B, 0x4B, 0x90, 0xB9, 0x3C, 0x98, 0xC8, 0x09, 0x40, 0xF3, 0xE6, 0xD9, 0x4D, 0xE4, 0x6D,
    0x65, 0x1B, 0x27, 0x87, 0x13, 0x5F, 0xA6, 0xE9, 0x30, 0x96, 0x7B, 0x3C, 0x15, 0xD8, 0x53, 0x1C,
];

#[test]
fn quick_fox_repeated_uses_long_copies() {
    let out = decompress(&QUICK_FOX, LIMIT).unwrap();
    let fox = b"The quick brown fox jumps over the lazy dog";
    assert_eq!(out.len(), 176_128);
    assert!(out.chunks(fox.len()).all(|c| fox.starts_with(c)));
}

#[test]
fn limit_is_enforced() {
    assert_eq!(decompress(&QUICK_FOX, 1000), Err(LIMIT_EXCEEDED));
}

#[test]
fn corrupt_streams_fail_without_panicking() {
    let bad = [17u8, 139, 32, 255, 8, 0, 136, 255, 32, 46, 146, 32, 255, 255, 255, 255, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32];
    assert!(decompress(&bad, LIMIT).is_err());
    for cut in 0..QUICK_FOX.len() {
        let _ = decompress(&QUICK_FOX[..cut], LIMIT);
    }
    let mut seed = 0x2545_F491u32;
    for _ in 0..2000 {
        let mut b = QUICK_FOX.to_vec();
        for _ in 0..3 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let i = seed as usize % b.len();
            b[i] = (seed >> 8) as u8;
        }
        let _ = decompress(&b, LIMIT);
    }
}

/// `BROTLI_EXTRA_DIR=<dir>`: every `*.br` file there must decode exactly like the
/// reference decoder (real pages and CDN scripts use context modelling, many prefix
/// codes and the static dictionary).
#[test]
fn extra_streams_match_reference() {
    let Some(dir) = std::env::var_os("BROTLI_EXTRA_DIR") else { return };
    let mut n = 0;
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "br") {
            continue;
        }
        let data = std::fs::read(&p).unwrap();
        let mut expected = Vec::new();
        brotli_decompressor::Decompressor::new(&data[..], 4096).read_to_end(&mut expected).unwrap();
        let t = std::time::Instant::now();
        let ours = decompress(&data, LIMIT).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        assert!(ours == expected, "{}: output differs ({} vs {} bytes)", p.display(), ours.len(), expected.len());
        eprintln!("{}: {} -> {} bytes in {ms:.2} ms", p.file_name().unwrap().to_string_lossy(), data.len(), ours.len());
        n += 1;
    }
    eprintln!("checked {n} streams");
}
