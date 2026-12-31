#![no_main]
use libfuzzer_sys::fuzz_target;

// Bodies a server streams: an EventSource (server-sent events) stream and a chunked
// transfer-encoded body, both fed in pieces as they arrive. Byte 0 picks the parser and
// byte 1 the piece size.
fuzz_target!(|data: &[u8]| {
    let [pick, piece, rest @ ..] = data else { return };
    let piece = usize::from(*piece).max(1);
    if pick % 2 == 0 {
        let mut p = nirvana_net::web_security::SseParser::new();
        for chunk in rest.chunks(piece) {
            let _ = p.feed(chunk);
        }
    } else {
        let mut d = nirvana_net::sse::ChunkedDecoder::default();
        for chunk in rest.chunks(piece) {
            let (_, done) = d.feed(chunk);
            if done {
                break;
            }
        }
    }
});
