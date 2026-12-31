# Fuzzing (cargo-fuzz)

Goal: no input from a page, a server or a file can crash, hang or blow up the engine.
Harnesses live in `fuzz/` (see `fuzz/README.md` for how to run them); every crash worth
fixing is kept as a regression test in the owning crate's `tests/fuzz_regressions_test.rs`
with its input under `tests/fixtures/fuzz/`. CI runs `fuzz/smoke.sh 20` (job `fuzz-smoke`).

## Targets

Before (30 Dec): 5 harnesses (HTML, CSS, URL, JS eval, images), never run, not in CI.
After round 1 (31 Dec): 15 harnesses, all built and run, smoke run in CI.

Round 1 runs (5-10 min each, 4 cores; `cov` = code edges reached):

| Target | Inputs run | cov | Result |
|---|---|---|---|
| html_parse | 1.6M | 3,873 | clean |
| css_parse | 1.2M | 5,709 | clean |
| url_parse | 20.5M | 661 | clean |
| js_parse | 3.2M | 7,473 | clean |
| js_eval | 17.5k | 7,385 | clean (slow: one VM per input) |
| regexp | 1.1M | 3,616 | clean |
| lzma | 1.1M | 511 | clean |
| image_decode | 36k | 5,354 | 2 bugs (fixed) |
| font_parse | 21k | 4,474 | 1 bug (fixed) |
| media_containers | 25M | 929 | clean |
| media_text | 1.6M | 2,292 | 1 bug (fixed) |
| net_headers | 3.3M | 2,140 | 2 bugs (fixed) |
| net_binary | 6.7M | 1,866 | clean |
| http1_response | 3.0M | 631 | clean |
| adblock_rules | 1.7M | 1,489 | clean |

## Bugs found and fixed (round 1)

| Where | Input | Effect | Fix |
|---|---|---|---|
| `nirvana_gfx` APNG decoder | IHDR bit depth 0 | panic (index into an empty row) | animated path checks bit depth like the still path |
| `nirvana_gfx` GIF decoder | frame header claiming 65,535 x 65,535 | 2.3 GB allocation from a 100-byte file | frames over the pixel cap rejected, LZW reservation bounded |
| `nirvana_font` (fontdue 0.9.5) | web font whose full-name record has odd length / an unpaired surrogate | panic / invalid `char` (undefined behaviour) inside fontdue | such fonts refused before fontdue sees them |
| `nirvana_media` codec strings | non-ASCII in `codecs=avc1.` | panic (byte slice inside a character) | ASCII check |
| `nirvana_net` cookies | non-ASCII `Expires` date from a server | panic | `str::get` |
| `nirvana_net` CSP | non-ASCII source expression | panic | byte comparison |
| same pattern, found by reading | `nirvana_android` data:/javascript: URLs, Typed OM `pi`, `@supports selector(` | possible panic | byte comparison |

## Round 2 (31 Dec): deeper targets, longer runs, no new crashes

New targets: `page_render` (HTML + CSS through style, layout, display list and paint on a
180x320 canvas) and `glyph_raster` (`nirvana_glyph`, the fontdue fork: metrics, kerning,
rasterizing). 17 targets in all; CI's `fuzz-smoke` job passed on main.

| Target | Run | Inputs | cov |
|---|---|---|---|
| page_render | 15 min | 0.33M | 22,862 |
| html_parse | 15 min | 2.1M | 4,014 |
| css_parse | 15 min | 1.4M | 6,318 |
| js_eval | 15 min | 46k | 22,318 |
| glyph_raster | 15 min | 39k | 1,107 |
| font_parse | 15 min | 48k | 4,491 |
| image_decode | 15 min | 15k (slow: AVIF/JXL inputs) | 5,532 |
| media_containers | 15 min | 25M | 930 |
| media_text, images, fonts (rerun after fixes) | 10 min | | clean |

## Round 3 (31 Dec): ~45 minute runs, no new crashes

page_render cov 25,754, js_eval 25,143, js_compile (new) 13,414, image_decode 5,675.

## Round 4 (31 Dec): WebAssembly and shaders, 3 bugs fixed

New targets: `wasm_module`, `wasm_text`, `shader_compile` (20 in all). Seeds: the WAT
strings in the crates' tests (and their binaries), and the GLSL/WGSL in shader tests.

| Where | Input | Effect | Fix |
|---|---|---|---|
| `nirvana_shader` WGSL compiler | `mat4x4<f32>(vec4<f32>())` (too few columns) | panic in SPIR-V code generation | type checker checks matrix constructor arguments (also through `alias`) |
| `nirvana_wasm` WAT tokenizer | a lone `;` | endless loop, 2 GB of empty tokens | parse error |
| `nirvana_wasm` WAT parser | `(module (type ()))` | panic (slice past an empty list) | `(type ...)` must hold `(func ...)` |

| Target | Run | cov |
|---|---|---|
| wasm_module | 15 min, ~18M inputs | 4,941 |
| shader_compile | 15 min | 13,103 |
| wasm_text | rerun after fixes | |

## Round 5 (31 Dec): PDF viewer and process messages, 1 bug fixed

New targets `pdf_document` and `ipc_message` (22 in all). PDF seeds: the PDFs that
`nirvana_pdf`'s reader tests build.

| Where | Input | Effect | Fix |
|---|---|---|---|
| `nirvana_pdf` stroke dasher | a 358-byte PDF: `[10 10] 0 d` on a path with a 10^120 coordinate | over 2 GB of dash points | strokes needing over 100,000 dashes are drawn solid |

| Target | Run | cov |
|---|---|---|
| ipc_message | 10 min, 38M inputs | 1,352, clean |
| wasm_text (after round 4 fixes) | 15 min, 4.1M inputs | 5,559, clean |
| page_render | 50 min | 27,149 |
| pdf_document (after the fix) | 15 min | 4,773, clean |
| storage_decode (new, IndexedDB from disk) | 10 min | 569, clean |
| net_headers (now with download headers) | 5 min, 1M inputs | 2,490, clean |

## Round 7 (31 Dec): page scripts on the DOM, long runs, no new crashes

New target `dom_script` (24 in all): HTML, a NUL byte, then a script run through
`nirvana_js::JsRuntime` with a page's `ScriptBudget`. It covers the most code of any
target (cov 44k) but runs only ~3 inputs a second per core under the sanitizer, since
every input builds a fresh runtime; run it with `-fork=N`. Seeds: the scripts in
`nirvana_js`'s tests with one shared page.

| Target | Run | Inputs | cov |
|---|---|---|---|
| page_render | 50 min | 1.17M | 27,863 |
| js_eval | 30 min | 92k | 25,916 |
| image_decode | 30 min | 14k | 5,687 |
| dom_script | 30 min on 3 cores | 16.6k | 45,574 |

## Round 8 (31 Dec): a word list for the JS targets

`fuzz/dicts/js_dom.dict` holds 381 JS and DOM names taken from the tests
(`appendChild`, `attachShadow`, `new Uint8Array`, ...). With it js_eval reached cov 26,257
in 8 minutes, more than 25,916 in 30 minutes without it. `smoke.sh` passes it to every
`js_*` target and `dom_script`.

## Rounds 9-11 (31 Dec): name list runs, SVG, WebSocket and streams, no new crashes

| Target | Run | cov |
|---|---|---|
| js_eval with the word list | 15 min | 26,656 |
| dom_script with the word list | 30 min on 2 cores | 46,626 |
| svg_image (new; seeds: repo SVGs and test strings) | 15 min | 9,113 |
| page_render | 30 min on 2 cores, 0.56M | 29,001 |
| websocket_frames (new) | 10 min | 599 |
| net_streams (new, 27 in all) | 5 min, 2.6M | 263 |

## Round 12 (31 Dec): 30 minute runs on the newer targets, 1 bug fixed

| Where | Input | Effect | Fix |
|---|---|---|---|
| `nirvana_wasm` WAT parser | `(module (func (type 2)))` with fewer types declared | panic (index past the type list) | unknown type index is a parse error |

## Round 13 (31 Dec): codec bitstreams, more long runs, no new crashes

New target `media_codecs` (28 in all), since `media_containers` stays at cov 930 (it only
reads box headers and WebM segments).

| Target | Run | cov |
|---|---|---|
| media_codecs (new) | ~25 min | 2,487 |
| dom_script with the word list | ~30 min | 46,074 |
| font_parse | ~30 min | 3,192 |
| glyph_raster | ~30 min | 1,045 |
| css_parse | ~18 min | 6,652 |
| html_parse | ~18 min | 4,069 |
| regexp | ~18 min | 3,679 |

## Rounds 14-15 (31 Dec): stopped here on Aryan's word

30 minute runs of wasm_module (cov 5,173), ipc_message (1,352: its decoders are small and
fully reached), dom_script (46,619) and media_codecs (2,523) were clean, and CI passed with
28 targets. New target `a11y_forms` (29 in all) ran ~10 minutes clean (cov 6,877). Runs of
page_render and image_decode were stopped partway, clean so far. Nothing is left unpushed.

## Found along the way (for the page-load speed work)

`JsRuntime::with_dom` costs ~26 ms in a release build on this machine, before any page
script runs (callgrind: ~230M instructions per runtime). About 85% of that is the JS
parser: `dom::extras::install_dom_extras`, `webapi::install_web_apis` and
`webapi::cssom::install` parse their built-in scripts on every new runtime. Some
built-ins already go through the thread-local precompile macro in `host.rs` (compile
once, `fresh_copy` per runtime); moving the rest onto it should take most of that off
every page, iframe and worker start. Not changed here.

## Next

- Hours-long runs on page_render, js_eval and image_decode (the slowest and widest).
- A faster JS target: the VM start-up per input caps js_eval at ~50 inputs a second and
  dom_script at ~3.
