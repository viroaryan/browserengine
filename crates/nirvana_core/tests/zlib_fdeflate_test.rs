//! `zlib_decompress_into` (fdeflate) against the in-house raw inflater and the original
//! data, on streams made by miniz_oxide at every level.

use nirvana_core::inflate::{inflate_into, zlib_decompress, zlib_decompress_into};

/// Deterministic test data: text-like runs, noise and long repeats.
fn sample(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        match x % 4 {
            0 => out.extend_from_slice(b"<div class=\"card\">hello world</div>\n"),
            1 => out.push((x >> 8) as u8),
            2 => out.extend(std::iter::repeat_n((x >> 16) as u8, (x >> 24) as usize % 300)),
            _ => {
                let back = out.len().min((x >> 32) as usize % 4096 + 1);
                let start = out.len() - back;
                for i in 0..back.min(200) {
                    out.push(out[start + i % back]);
                }
            }
        }
    }
    out.truncate(n);
    out
}

#[test]
fn matches_the_original_and_the_raw_inflater() {
    for (n, seed) in [(0, 1), (1, 2), (100, 3), (70_000, 4), (300_000, 5), (1_500_000, 6)] {
        let data = sample(n, seed);
        for level in [0u8, 1, 6, 9, 10] {
            let z = miniz_oxide::deflate::compress_to_vec_zlib(&data, level);
            let got = zlib_decompress(&z, usize::MAX).unwrap();
            assert_eq!(got, data, "n {n} level {level}");
            let mut raw = Vec::new();
            inflate_into(&z[2..], &mut raw, usize::MAX).unwrap();
            assert_eq!(raw, got, "n {n} level {level}");
        }
    }
}

#[test]
fn truncated_streams_keep_a_prefix_of_the_output() {
    let data = sample(400_000, 7);
    let z = miniz_oxide::deflate::compress_to_vec_zlib(&data, 6);
    for cut in [2, 3, 50, z.len() / 3, z.len() / 2, z.len() - 5] {
        let mut out = Vec::new();
        assert!(zlib_decompress_into(&z[..cut], &mut out, usize::MAX).is_err(), "cut {cut}");
        assert!(data.starts_with(&out), "cut {cut}: output is not a prefix");
    }
    // Half the stream still yields a good part of the data (a partially loaded image).
    let mut out = Vec::new();
    let _ = zlib_decompress_into(&z[..z.len() / 2], &mut out, usize::MAX);
    assert!(out.len() > data.len() / 4, "only {} bytes", out.len());
}

#[test]
fn a_missing_or_wrong_checksum_is_ignored_like_browsers() {
    let data = sample(50_000, 8);
    let mut z = miniz_oxide::deflate::compress_to_vec_zlib(&data, 6);
    let n = z.len();
    z[n - 1] ^= 0xFF;
    assert_eq!(zlib_decompress(&z, usize::MAX).unwrap(), data);
}

#[test]
fn the_output_limit_holds_and_keeps_what_fits() {
    let data = sample(200_000, 9);
    let z = miniz_oxide::deflate::compress_to_vec_zlib(&data, 6);
    let mut out = Vec::new();
    assert!(zlib_decompress_into(&z, &mut out, 100_000).is_err());
    assert!(out.len() <= 100_000);
    assert!(data.starts_with(&out));
    // Exactly the right limit is fine.
    assert_eq!(zlib_decompress(&z, data.len()).unwrap(), data);
}

#[test]
fn garbage_and_bad_headers_are_errors() {
    assert!(zlib_decompress(&[], 10).is_err());
    assert!(zlib_decompress(&[0x78], 10).is_err());
    assert!(zlib_decompress(&[0x78, 0x9C, 0xFF, 0xFF, 0xFF], 10).is_err());
    assert!(zlib_decompress(&[0x78, 0xBB, 0, 0, 0, 0], 10).is_err(), "preset dictionary");
}

#[test]
fn a_stream_without_its_checksum_still_yields_all_data() {
    let data = sample(300_000, 10);
    let z = miniz_oxide::deflate::compress_to_vec_zlib(&data, 6);
    let mut out = Vec::new();
    let _ = zlib_decompress_into(&z[..z.len() - 4], &mut out, usize::MAX);
    assert_eq!(out.len(), data.len());
    assert_eq!(out, data);
}
