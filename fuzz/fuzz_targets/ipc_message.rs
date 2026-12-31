#![no_main]
use libfuzzer_sys::fuzz_target;

// Messages crossing the browser/renderer process boundary. A compromised renderer controls
// every byte the browser decodes, so the decoders must never panic or over-allocate.
// Bytes 0..4: message tag; the rest is the payload. The whole input is also tried as a frame.
fuzz_target!(|data: &[u8]| {
    use nirvana_ipc::protocol::{BrowserToRenderer, IpcEnvelope, IpcMessage, RendererToBrowser};
    if data.len() > 65_536 {
        return;
    }
    let _ = IpcEnvelope::<IpcMessage>::decode_frame(data);
    if data.len() >= 4 {
        let tag = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        let _ = RendererToBrowser::decode_payload(tag, &data[4..]);
        let _ = BrowserToRenderer::decode_payload(tag, &data[4..]);
    }
});
