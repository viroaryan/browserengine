# Next steps: resume plan

Written 2026-12-08 when the session paused. Start from this file. The work is still **uncommitted** in
the working tree. That includes the user's own earlier changes plus everything listed under "Done".

---

## Where things stand

### Scores (harness, 26 scored sites, `--reuse-reference`)
| Run | Overall |
|---|---|
| Old baseline (`before: old parser`) | 27.1 |
| `scoped-shadow` | 42.7 |
| `pseudo` (pseudo-element and button fixes) | 45.9 |
| `url-mask-fix` (latest) | 44.4 (see the rfc-editor regression in Phase 1) |

- MDN: 44.3 → **57.7**.
- test262 built-ins: **13,276 / 23,897 (55.6 %), 0 panics.** The earlier run had 5 crashes; they are gone now.
- test262 language: 78.7 % (old binary, not rerun).

### Done in this session (all uncommitted)
1. **TreeWalker / NodeIterator** (`crates/nirvana_js/src/dom/dom_prelude.js`, `makeWalker`)
   - Rewritten to follow the DOM spec as a live walker: honours `currentNode` assignment, sees mutations made during the walk, handles FILTER_REJECT/SKIP.
   - This fixed Lit/lit-html. Before, templates rendered raw (`title$lit$`, `<!--?lit$-->`).
2. **Shadow host child lists**
   - `host.childNodes`, `children`, `firstChild` and the rest now show light children only.
   - Shadow-marked nodes are hidden. `allKids()` uses the native getter.
3. **`scopeShadowCss`** keeps the whitespace before `{`. This fixed a failing test.
4. **Phantom inline line boxes** (`crates/nirvana_layout/src/tree_builder.rs`, `is_phantom_inline`)
   - Empty inline elements between blocks no longer create a 24px line.
   - This was MDN's white strip.
5. **Buttons**
   - Only a plain text button is a replaced control.
   - Flex/grid buttons and buttons with `::before`/`::after` content lay out normally.
   - The label's whitespace is collapsed, so there are no more tofu boxes for `\n`.
   - Block-level buttons shrink to fit (`LayoutBox::shrink_to_fit`, `block.rs::shrink_width_to_content`).
6. **Pseudo-elements**
   - `content:""` now generates a box when the pseudo is non-inline or a flex/grid item. This covers icons and clearfix.
   - Pseudo boxes join the children before anonymous-block coalescing (`build_pseudo_box`).
   - `display:block` pseudos are block-level (`box_type.rs`). Their text sits in an anonymous child, and the painter now paints it.
   - Pseudo styles inherit only inherited properties (`compute.rs::compute_pseudo_style`). Before, they copied the host's padding, border and radius.
   - `layout_block` uses the pseudo style.
7. **CSS `url()` bug (big one)**
   - Unquoted `url(/a/b.svg)` was being parsed as `"a"`. This broke background images, masks and **web fonts** on many sites.
   - The tokenizer now consumes the url token per CSS Syntax §4.3.6 (`tokenizer.rs::consume_unquoted_url`, plus a `pending` queue).
8. **Stylesheet-relative URLs**
   - Image URLs in external sheets are rebased onto the sheet URL (`ast.rs::StyleSheet::map_image_urls`, `engine.rs::rebase_sheet_urls`).
9. **`mask-image: var(--x)`** is kept for cascade-time resolution (`parser.rs`, mask section).
10. Timers fire in due order, plus `MAX_TIMER_FIRES_PER_STEP`.
11. WAAPI `animate()`, the style `in` trap, the native stack guard and Unicode ID_Start/Continue in the lexer. All from earlier in the session.
12. The temporary env toggles (`NO_SHRINK`, `OLD_TIMERS`, `NO_MMPX`, `NO_NAMED`) and `__nirvanaDebugComposed` are removed.
13. New tests:
    - `crates/nirvana_layout/tests/generated_content_and_grid_names_test.rs` (8 tests);
    - 4 new tests in `crates/nirvana_js/tests/dom_prelude_test.rs` (walker, animate/style-in, timer order, shadow/slots);
    - parser tests for unquoted url and unicode-range;
    - a style test for mask var.

### Half-finished when paused (finish this first)
- **`unicode-range` for `@font-face`.**
  - Parsing is done: `FontFaceRule::unicode_ranges` and `covers()`, `parser.rs::parse_unicode_ranges`, and tokenizer `in_unicode_range` / `consume_unicode_range`. The CSS tests passed.
  - **Not done:** using it when picking a face. In `crates/nirvana_android/src/engine.rs::fetch_web_fonts_from_sheets` (and wherever font faces are registered), skip faces where `!ff.covers('a' as u32)`, or better, prefer the face that covers Basic Latin.
  - Today the Cyrillic subset of Inter gets loaded and Latin text renders as notdef boxes. **This causes the rfc-editor drop (42.4 → 22.9)** and probably git-scm (54.3 → 41.2).
  - Next, check that everything compiles: `cargo build --release -p nirvana_harness`. `FontFaceRule` gained a field; the only constructor is in `parser.rs`.

---

## Phase 1: stabilise and commit (do first)
1. Finish unicode-range face selection, as described above. Rerun the harness:
   `./target/release/nirvana-harness.exe run --label unicode-range --reuse-reference --only rfc-editor` (then `git-scm`).
   Expected: rfc-editor back to ≥ 42 or higher.
2. As a safety net, when a web font lacks a glyph, fall back per character to the system font instead of drawing notdef. See `nirvana_font::resolve_font` / `measure_run` and the text paint path.
3. Run the full checks:
   - `cargo test --workspace --release` (all must pass).
   - `cargo clippy --workspace --release -- -D warnings`.
4. Full harness: `./target/release/nirvana-harness.exe run --label release --reuse-reference`.
   - Compare per site with `harness/out/results-before.json`; the comparison script is in this session's transcript, and a small Python snippet reading `sites[].url/content` works.
   - Known noise: the GitHub score depends on timing. The Wikipedia World_Wide_Web reference has a random "install the app" banner, so its 23.4 is not a layout bug. Amazon, StackOverflow, Guardian and Ars Technica are blocked or have no reference.
5. Remove the `headwt` worktree: `git worktree list`, then `git worktree remove <path>`.
6. Update the numbers in `bench/RESULTS.md`, the README and the website with honest notes about reference noise.
7. Commit everything (the user's work plus this session) with the trailer `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`, then push to `main`. The user had asked for commit and push.

## Phase 2: browser engine (rendering accuracy)
Ordered by impact on the harness.
1. **CSS image loading limits** (`engine.rs::ensure_background_images`): at most 8 images per render and a 350 ms budget, so icon-heavy pages miss icons. Load asynchronously across frames or raise the limit, while keeping UI responsiveness on the phone.
2. **mask-size / mask-position / mask-repeat**: today the mask always stretches to the box. Add computed fields and use them in `builder.rs` (search for `mask_image_url`).
3. **Declarative shadow DOM**: turn `<template shadowrootmode>` into a real shadow root at parse time, so Lit *hydrates* instead of re-rendering. The template is still visible in the DOM today.
4. **Shadow DOM edge cases**:
   - light-node `nextSibling`/`previousSibling` can still step onto shadow nodes;
   - `host.innerHTML` still includes shadow content;
   - `slotchange` events;
   - `assignedNodes()` correctness.
5. **Wikipedia/MDN header icons**: check the hamburger, search and user icons after the URL fix (`load.php?...image=` SVGs).
6. **Per-site investigations**:
   - gnu.org (19.5);
   - bbc (15.0);
   - archive.org (21.8);
   - old.reddit (22.2);
   - lobste.rs (28.6);
   - lite.cnn (26.9);
   - info.cern.ch (31.9; the block score is already 97, so check fonts and text metrics).
   Workflow: `nirvana-harness shot <url> out.png 412 915`, compare with `harness/out/sites/<dir>/reference.png`, isolate in a scratch HTML repro, fix, add a test.
7. **Replace taffy** with our own CSS Grid (verdict: worth it). Named lines, MinMaxPx and the fallback in `grid.rs` already exist. Plan:
   - move every track sizing step into `grid.rs`, following the CSS Grid §11 algorithm;
   - put it behind a flag;
   - compare harness scores;
   - drop the taffy dependency.

## Phase 3: priti12 JS engine
Current: built-ins 55.6 %, language 78.7 %.
1. Rerun language: `test262.exe <T>/test/language --harness <T>/harness --timeout-ms 3000`, where `T = C:/Users/aryan/AppData/Local/Temp/claude/s/245588305334/scratchpad/test262`. The scratchpad may have been cleared; if so, clone `tc39/test262` again.
2. Group the failures. The verbose log is `scratchpad/bi.txt`; group by directory, e.g.
   `grep FAIL bi.txt | sed 's#.*built-ins[\\/]##' | cut -d'\' -f1-2 | sort | uniq -c | sort -rn`.
   Fix the largest groups first. Known weak areas from earlier:
   - eval-code/direct;
   - dynamic-import;
   - async-generator;
   - block-scope redeclaration;
   - RegExp (Unicode property escapes, named groups, lookbehind);
   - TypedArray/ArrayBuffer (resizable);
   - Temporal (probably skip);
   - Intl (probably minimal);
   - Proxy/Reflect invariants.
3. Performance: re-run `crates/nirvana_js/examples/bench_engines.rs` (priti12 vs Boa). Profile the hot paths: property inline caches, closures and string concatenation.
4. A JIT needs `unsafe`, which the project bans, so a JIT is **the user's decision**. Without `unsafe`, the options are:
   - a better bytecode format;
   - superinstructions;
   - shapes and inline caches (already in place);
   - a faster GC (generational).

## Phase 4: platform and tools
External dependencies and the verdict on rewriting each from scratch:

| Tool | Use | Verdict |
|---|---|---|
| `taffy` | CSS Grid | **Replace** (Phase 2.7); our own grid already covers most of it |
| `image` (png/jpeg/webp/gif/ico) | image decode | **Done** (`nirvana_gfx::codec`, Dec 2026): own PNG, GIF, JPEG, WebP (VP8 lossy, VP8L lossless, ALPH, first animation frame), BMP (incl. RLE, bit fields) and ICO/CUR. Exact vs `image` on 58 fixtures (WebP lossy too) and 34 real-world WebP assets; JPEG within ±3; fuzzed. `image` is a dev-dependency only. Next: animated WebP/GIF playback, AVIF |
| `ureq` (+ native-tls/rustls) | HTTP | **Done** (Dec 2026): own HTTP/1.1 + HTTP/2 client in `nirvana_net` (`client`, `h1`, `h2`, `hpack`), shared pool, gzip via own inflate. TLS kept: rustls on Android, SChannel on Windows. Brotli is our own (`nirvana_core::brotli`, RFC 7932, exact vs `brotli-decompressor` on real pages and CDN scripts). Next: request priorities, HTTP/2 PING keep-alive, connection coalescing |
| `rustybuzz` | text shaping | Keep (HarfBuzz port; a rewrite would be worse) |
| `tiny-skia` | rasterisation | Kept as the CPU painter. **GPU painter added** (Dec 2026): own Vulkan bindings (`nirvana_gpu`, the only `unsafe` outside the JNI bridge, limited to FFI) and own GLSL-to-SPIR-V compiler (`nirvana_shader`, no `glslc`). Matches the CPU canvas within ±4 (8-bit) on real pages, ~1 ms GPU time per frame on Iris Xe. Opt-in with `NIRVANA_GPU=1` / `set_gpu_enabled`; falls back to CPU for backdrop blur, software adapters or errors. Next: present to the Android surface instead of reading back, GPU backdrop blur, test on the phone's GPU |
| `fontdue` | glyph rasterising | Keep |
| `wuff` | WOFF/WOFF2 decode | **Done** (`nirvana_font::woff`, Dec 2026): own WOFF 1.0 and WOFF2 (glyf/loca/hmtx transforms) on own inflate/Brotli; every table and glyph identical to `wuff` on 14 WOFF2 fonts. `wuff` is a dev-dependency only. About 1.5x slower than `wuff` so far |
| `unicode-bidi`, `unicode-linebreak` | text algorithms | Keep (data-table heavy, spec-exact) |
| `rayon` | parallelism | Keep |
| `jni` | Android bridge | Keep |
| `boa_engine` | **dev-dependency only** for benchmarks | Not shipped; fine |

LOC goal: about 80k now, target 100k+. Phases 2–4 (own grid, image decoders, HTTP client, JS fixes) get there through real features; don't pad.

## Phase 5: device test
1. Build the APK; the steps are in `android/` and `HANDOFF.md`.
2. Install on the phone only when the user is not using it.
3. Test MDN, Wikipedia, GitHub and YouTube.
4. Afterwards, restore the phone's search engine to **BRAVE**.

---

## Rules to keep
- Never suggest V8 or SpiderMonkey as a replacement (benchmarking against them is fine).
- No `unsafe`, except FFI: JNI in `nirvana_android` and Vulkan in `nirvana_gpu`.
- Use honest wording about scores.
- Never bypass CAPTCHAs or bot detection (Flipkart's Akamai, YouTube's botguard).
- The user prefers light colours.
- Keep the user's email private.

## Handy commands
```
cargo build --release -p nirvana_harness
./target/release/nirvana-harness.exe run --label X --reuse-reference [--only substr]
./target/release/nirvana-harness.exe shot <url-or-file:///path> out.png 412 915
NIRVANA_PROBE_EVAL="js expr" cargo run -q -p nirvana_android --release --example js_log_probe -- <url>
NIRVANA_PROFILE=1 ...            # module and CSS image timing logs
cargo run -q --release -p nirvana_android --example probe_boxes -- file.html   # layout tree dump
cargo build --release -p priti12 --example test262
```
