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

## Next

- Hours-long runs on page_render, js_eval and image_decode (the slowest and widest).
- A faster JS target: the VM start-up per input caps js_eval at ~50-80 inputs a second.
