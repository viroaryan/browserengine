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

## Usage

Requires Rust nightly and `cargo-fuzz` (`cargo install cargo-fuzz`, Linux/WSL/macOS recommended for libFuzzer):

```bash
cargo +nightly fuzz run html_parse -- -max_len=8192 -max_total_time=60
cargo +nightly fuzz run css_parse  -- -max_len=8192 -max_total_time=60
cargo +nightly fuzz run url_parse  -- -max_len=2048 -max_total_time=60
cargo +nightly fuzz run js_eval    -- -max_len=4096 -max_total_time=60
cargo +nightly fuzz run image_decode -- -max_len=65536 -max_total_time=60
```
