# Nirvana Fuzzing Targets (`cargo-fuzz`)

Continuous fuzzing harnesses for Nirvana's untrusted-input parsers and decoders.

## Targets

| Target | Crate / Surface |
|---|---|
| `html_parse` | `nirvana_html::parse_html_with_limit` + `scan_preload_hints` |
| `css_parse` | `nirvana_css::parse_css` + `parse_inline_declarations` |
| `url_parse` | `nirvana_url::Url::parse` + `Url::join` |
| `js_eval` | `priti12::parser::parse_script` + step-bounded `priti12::Vm::eval` |
| `image_decode` | `nirvana_gfx::image::decode_image_with_animation` (PNG/JPEG/WebP/GIF/BMP/ICO/AVIF/JXL/TIFF) |
| `js_parse` | `priti12::parser::parse_script` + `parse_module` (fast; `js_eval` runs a VM per input) |
| `regexp` | `priti12::regexp::CompiledRegExp::compile` + `exec` (pattern, flags, subject) |
| `lzma` | `priti12::intl::lzma::unpack` + `decode_raw` (the JS engine's in-house LZMA decoder) |
| `font_parse` | `nirvana_font` web font unwrapping (WOFF/WOFF2), `Font::from_bytes`, shaping, rasterizing |
| `media_containers` | `nirvana_media::mse::parse_box_headers` (MP4) + `parse_webm` |
| `media_codecs` | AV1 OBUs, H.264 NAL/SPS/PPS/avcC, VP9 superframes and headers, Opus, and whole MSE appends (MP4 and WebM) |
| `media_text` | HLS, DASH, WebVTT, SRT, TTML, codec strings |
| `net_headers` | Set-Cookie, cookie/HTTP dates, Vary, CSP (1 and 3), HSTS, SRI, Accept-CH, Content-Disposition, Content-Range |
| `net_binary` | HPACK, Huffman, DNS-over-HTTPS messages, zstd |
| `http1_response` | the real HTTP/1 client (`nirvana_net::h1::read_response`) over a loopback socket |
| `websocket_frames` | the real WebSocket client (`nirvana_net::WsClient`) after a real upgrade handshake over a loopback socket |
| `net_streams` | server-sent events (`SseParser`) and chunked transfer decoding, fed in pieces |
| `adblock_rules` | filter-list parsing, the blocking engine and cosmetic CSS |
| `page_render` | HTML + CSS through style, layout, display list and paint on a small canvas |
| `glyph_raster` | `nirvana_glyph` font loading, metrics, kerning and glyph rasterizing |
| `js_compile` | `priti12` parser + bytecode compiler for scripts and modules |
| `wasm_module` | `nirvana_wasm` decode, validate, compile, disassemble, then instantiate and call exports under fuel |
| `wasm_text` | `nirvana_wasm::parse_wat` + `Module::from_wat` (WebAssembly text format) |
| `shader_compile` | WebGL GLSL ES translation, GLSL to SPIR-V (`nirvana_shader::compile`), WGSL to SPIR-V |
| `pdf_document` | the built-in PDF viewer: parse, info, outline, links, text, and a small render of the first pages |
| `ipc_message` | browser/renderer process messages: frames and every message payload decoder |
| `storage_decode` | IndexedDB database metadata, keys and key paths read back from disk |
| `dom_script` | a page script calling the DOM bindings (`nirvana_js::JsRuntime`) under a page's script budget, then a timer tick |
| `svg_image` | `nirvana_gfx::svg::decode_svg` (SVG as an image), path data, transforms and path flattening |
| `a11y_forms` | accessibility tree, accessible names, form validation and entries; form value parsers; `<input pattern>` matching |

## CI

`fuzz/smoke.sh 20` builds every target and runs each for 20 seconds; the `fuzz-smoke`
job in `.github/workflows/ci.yml` runs it on every push and keeps crashing inputs as an
artifact. A crash worth fixing becomes a test: copy the input to the crate's
`tests/fixtures/fuzz/` and add it to that crate's `tests/fuzz_regressions_test.rs`.

## Usage

Requires Rust nightly and `cargo-fuzz` (`cargo install cargo-fuzz`, Linux/WSL/macOS recommended for libFuzzer):

```bash
cargo +nightly fuzz run html_parse -- -max_len=8192 -max_total_time=60
cargo +nightly fuzz run css_parse  -- -max_len=8192 -max_total_time=60
cargo +nightly fuzz run url_parse  -- -max_len=2048 -max_total_time=60
cargo +nightly fuzz run js_eval    -- -max_len=4096 -max_total_time=60
cargo +nightly fuzz run image_decode -- -max_len=65536 -max_total_time=60
```
