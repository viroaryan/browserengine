//! Compression Streams (<https://compression.spec.whatwg.org/>): `CompressionStream`
//! and `DecompressionStream` for `gzip`, `deflate`, `deflate-raw` and `brotli`.
//!
//! The codecs are native: DEFLATE, zlib and gzip come from
//! [`crate::streams_bitmap`], Brotli from [`nirvana_core::brotli`] (decoding) and
//! [`nirvana_core::brotli_enc`] (encoding). Script builds the WebIDL classes on a
//! `TransformStream` and drives a codec through four natives:
//!
//! * `__nirvanaZNew(mode, format)` → codec id (`mode` is `"c"` or `"d"`), or
//!   `undefined` for an unknown format;
//! * `__nirvanaZPush(id, bufferSource)` → `[ArrayBuffer output, error message?]`;
//! * `__nirvanaZEnd(id)` → the same pair for the end of input (frees the codec);
//! * `__nirvanaZDrop(id)` frees a codec whose stream was cancelled or errored.
//!
//! Output that was decoded before corrupt input is reported together with the
//! error, so a reader still receives every byte that came before it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use nirvana_core::brotli::{decompress_prefix, is_truncation};
use nirvana_core::brotli_enc::BrotliEncoder;
use priti12::{Value, Vm};

use crate::host::{arg, global_set, host_fn};
use crate::streams_bitmap::{CompressionFormat, CompressionStream, DecompressionStream};

const COMPRESSION_PRELUDE: &str = include_str!("compression_prelude.js");

/// Largest output one Brotli stream may expand to.
const BROTLI_OUTPUT_LIMIT: usize = 512 << 20;
/// Inputs up to this size are re-decoded on every chunk; larger ones only once enough
/// new input has arrived, which keeps streaming decode close to linear.
const BROTLI_EAGER_INPUT: usize = 1 << 16;

/// Streaming Brotli decoding on top of the one-shot decoder: input is kept until the
/// stream decodes completely, and each attempt reports the newly decoded bytes.
#[derive(Default)]
pub struct BrotliStreamDecoder {
    input: Vec<u8>,
    /// Input length at the last decode attempt.
    attempted: usize,
    /// Output bytes already handed out.
    emitted: usize,
    done: bool,
}

impl BrotliStreamDecoder {
    /// Adds input; newly decoded bytes go to `out`.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.done {
            return Err("unexpected trailing data after compressed stream".into());
        }
        self.input.extend_from_slice(bytes);
        let fresh = self.input.len() - self.attempted;
        if self.input.len() > BROTLI_EAGER_INPUT && fresh * 4 < self.input.len() {
            return Ok(());
        }
        self.attempt(out)
    }

    /// Ends the input: decodes what is left and errors if the stream is incomplete.
    pub fn end(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        if self.done {
            return Ok(());
        }
        self.attempt(out)?;
        if self.done { Ok(()) } else { Err("truncated brotli stream".into()) }
    }

    fn attempt(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        self.attempted = self.input.len();
        let mut decoded = Vec::new();
        let result = decompress_prefix(&self.input, &mut decoded, BROTLI_OUTPUT_LIMIT);
        if decoded.len() > self.emitted {
            out.extend_from_slice(&decoded[self.emitted..]);
            self.emitted = decoded.len();
        }
        match result {
            Ok(used) => {
                self.done = true;
                let trailing = used < self.input.len();
                self.input = Vec::new();
                if trailing {
                    return Err("unexpected trailing data after compressed stream".into());
                }
                Ok(())
            }
            Err(e) if is_truncation(&e) => Ok(()),
            Err(e) => Err(format!("invalid brotli data: {e}")),
        }
    }
}

/// One live codec.
enum Codec {
    Compress(Box<CompressionStream>),
    Decompress(Box<DecompressionStream>),
    BrotliCompress(Box<BrotliEncoder>),
    BrotliDecompress(BrotliStreamDecoder),
}

impl Codec {
    fn new(compress: bool, format: &str) -> Option<Self> {
        if format == "brotli" {
            return Some(if compress {
                Codec::BrotliCompress(Box::new(BrotliEncoder::new()))
            } else {
                Codec::BrotliDecompress(BrotliStreamDecoder::default())
            });
        }
        let f = CompressionFormat::parse(format).ok()?;
        Some(if compress {
            Codec::Compress(Box::new(CompressionStream::new(f)))
        } else {
            Codec::Decompress(Box::new(DecompressionStream::new(f)))
        })
    }

    fn push(&mut self, bytes: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        match self {
            Codec::Compress(c) => c.feed(bytes, out).map_err(|e| e.to_string()),
            Codec::Decompress(d) => d.feed(bytes, out).map_err(|e| e.to_string()),
            Codec::BrotliCompress(b) => {
                b.push(bytes, out);
                Ok(())
            }
            Codec::BrotliDecompress(d) => d.feed(bytes, out),
        }
    }

    fn end(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        match self {
            Codec::Compress(c) => c.end(out).map_err(|e| e.to_string()),
            Codec::Decompress(d) => d.end().map_err(|e| e.to_string()),
            Codec::BrotliCompress(b) => {
                b.finish(out);
                Ok(())
            }
            Codec::BrotliDecompress(d) => d.end(out),
        }
    }
}

thread_local! {
    static CODECS: RefCell<HashMap<u32, Codec>> = RefCell::new(HashMap::new());
    static NEXT_ID: Cell<u32> = const { Cell::new(1) };
}

/// `[ArrayBuffer, error?]` for script.
fn result_pair(vm: &mut Vm, out: Vec<u8>, err: Option<String>) -> Value {
    let buf = priti12::typed_array::new_array_buffer(vm, out);
    let err = err.map_or(Value::Undefined, |e| Value::str(&e));
    vm.new_array(vec![buf, err])
}

fn codec_id(vm: &mut Vm, v: &Value) -> Result<u32, Value> {
    let n = vm.to_number(v)?;
    if n.is_finite() && n >= 0.0 && n <= f64::from(u32::MAX) {
        Ok(n as u32)
    } else {
        Err(vm.type_error("invalid codec id"))
    }
}

/// Installs the natives and the `CompressionStream` / `DecompressionStream` classes.
pub fn install(vm: &mut Vm) {
    let new_fn = host_fn(vm, "__nirvanaZNew", 2, |vm, _this, args, _| {
        let mode = vm.to_string(&arg(args, 0))?.to_string();
        let format = vm.to_string(&arg(args, 1))?.to_string();
        let Some(codec) = Codec::new(mode == "c", &format) else {
            return Ok(Value::Undefined);
        };
        let id = NEXT_ID.with(|n| {
            let id = n.get();
            n.set(id.wrapping_add(1).max(1));
            id
        });
        CODECS.with(|c| c.borrow_mut().insert(id, codec));
        Ok(Value::Number(f64::from(id)))
    });
    global_set(vm, "__nirvanaZNew", Value::Object(new_fn));

    let push_fn = host_fn(vm, "__nirvanaZPush", 2, |vm, _this, args, _| {
        let id = codec_id(vm, &arg(args, 0))?;
        let Some(bytes) = priti12::typed_array::bytes_of(vm, &arg(args, 1)) else {
            return Err(vm.type_error("chunk is not a BufferSource"));
        };
        let mut out = Vec::new();
        let err = CODECS.with(|c| match c.borrow_mut().get_mut(&id) {
            Some(codec) => codec.push(&bytes, &mut out).err(),
            None => Some("the stream has already ended".to_string()),
        });
        if err.is_some() {
            CODECS.with(|c| c.borrow_mut().remove(&id));
        }
        Ok(result_pair(vm, out, err))
    });
    global_set(vm, "__nirvanaZPush", Value::Object(push_fn));

    let end_fn = host_fn(vm, "__nirvanaZEnd", 1, |vm, _this, args, _| {
        let id = codec_id(vm, &arg(args, 0))?;
        let mut out = Vec::new();
        let codec = CODECS.with(|c| c.borrow_mut().remove(&id));
        let err = match codec {
            Some(mut codec) => codec.end(&mut out).err(),
            None => Some("the stream has already ended".to_string()),
        };
        Ok(result_pair(vm, out, err))
    });
    global_set(vm, "__nirvanaZEnd", Value::Object(end_fn));

    let drop_fn = host_fn(vm, "__nirvanaZDrop", 1, |vm, _this, args, _| {
        let id = codec_id(vm, &arg(args, 0))?;
        CODECS.with(|c| c.borrow_mut().remove(&id));
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaZDrop", Value::Object(drop_fn));

    if let Err(e) = crate::host::eval_cached_prelude!(vm, COMPRESSION_PRELUDE, "nirvana:compression") {
        eprintln!("nirvana_js: compression prelude failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(codec: &mut Codec, chunks: &[&[u8]]) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        for c in chunks {
            codec.push(c, &mut out)?;
        }
        codec.end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn every_format_round_trips_in_pieces() {
        let text = "Nirvana compression streams ".repeat(300);
        for format in ["gzip", "deflate", "deflate-raw", "brotli"] {
            let mut c = Codec::new(true, format).unwrap();
            let packed = run(&mut c, &[text.as_bytes()]).unwrap();
            assert!(packed.len() < text.len() / 5, "{format}");
            let pieces: Vec<&[u8]> = packed.chunks(7).collect();
            let mut d = Codec::new(false, format).unwrap();
            assert_eq!(run(&mut d, &pieces).unwrap(), text.as_bytes(), "{format}");
        }
    }

    #[test]
    fn unknown_formats_are_refused() {
        assert!(Codec::new(true, "zip").is_none());
        assert!(Codec::new(false, "").is_none());
    }

    #[test]
    fn trailing_bytes_error_after_the_output() {
        for format in ["gzip", "deflate", "deflate-raw", "brotli"] {
            let mut c = Codec::new(true, format).unwrap();
            let mut packed = run(&mut c, &[b"expected output"]).unwrap();
            packed.push(0);
            let mut d = Codec::new(false, format).unwrap();
            let mut out = Vec::new();
            assert!(d.push(&packed, &mut out).is_err(), "{format}");
            assert_eq!(out, b"expected output", "{format}");
        }
    }

    #[test]
    fn truncated_input_errors_at_the_end() {
        for format in ["gzip", "deflate", "deflate-raw", "brotli"] {
            let mut c = Codec::new(true, format).unwrap();
            let packed = run(&mut c, &[b"some text that is long enough to matter"]).unwrap();
            let mut d = Codec::new(false, format).unwrap();
            let mut out = Vec::new();
            d.push(&packed[..packed.len() - 2], &mut out).unwrap();
            assert!(d.end(&mut out).is_err(), "{format}");
        }
    }

    #[test]
    fn empty_input_compresses_and_decompresses() {
        for format in ["gzip", "deflate", "deflate-raw", "brotli"] {
            let mut c = Codec::new(true, format).unwrap();
            let packed = run(&mut c, &[]).unwrap();
            let mut d = Codec::new(false, format).unwrap();
            assert_eq!(run(&mut d, &[&packed]).unwrap(), b"", "{format}");
        }
    }
}
