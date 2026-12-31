#![no_main]
use libfuzzer_sys::fuzz_target;

// The JS engine's own LZMA decoder (bundled Intl data). Bytes 0..3: properties and a
// small output length for the raw decoder; the whole input is also tried as a blob.
fuzz_target!(|data: &[u8]| {
    use priti12::intl::lzma;
    if data.len() > 65_536 {
        return;
    }
    if lzma::unpacked_len(data).is_some_and(|n| n <= 1 << 22) {
        let _ = lzma::unpack(data, true);
    }
    if data.len() >= 3 {
        let len = usize::from(u16::from_le_bytes([data[1], data[2]]));
        let _ = lzma::decode_raw(data[0], &data[3..], len);
    }
});
