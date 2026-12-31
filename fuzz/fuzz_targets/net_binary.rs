#![no_main]
use libfuzzer_sys::fuzz_target;

// Binary formats from the network: HPACK header blocks, DNS-over-HTTPS answers and
// zstd-encoded bodies. The first byte picks the decoder.
fuzz_target!(|data: &[u8]| {
    let Some((&which, rest)) = data.split_first() else { return };
    use nirvana_net::{chrome_net_zstd as z, doh, hpack};
    match which % 4 {
        0 => {
            let mut d = hpack::Decoder::new(4096);
            for block in rest.split(|&b| b == 0xff) {
                if d.decode(block).is_err() {
                    break;
                }
            }
        }
        1 => {
            let _ = hpack::huffman_decode(rest);
        }
        2 => {
            let _ = doh::DnsMessage::decode(rest);
        }
        _ => {
            let _ = z::decode_zstd(rest, 1 << 20);
        }
    }
});
