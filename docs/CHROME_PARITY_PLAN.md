# Nirvana → Chrome-level: full problem list and fix plan

Written 2026-12-14 at the end of the "faster loads + smoother scroll" session (commit after 9092b86).
**Nothing in this file has been started yet.** Work begins when the owner says so. Start at
"How to work through this list" at the bottom.

Every item has:
- an ID (`L-03`, used in commit messages: `fix(L-03): ...`);
- a priority: **P0** = users see it on every page, **P1** = common sites break or feel slow, **P2** = polish or rarer sites, **P3** = long-term parity;
- evidence. **Measured** = we have a number, screenshot or failing test. **Suspected** = seen in code or behaviour, but not yet proven with a test. Never mark a suspected item fixed without first writing a test that fails.

---

## Where we stand today (measured)

| Measure | Value | Source |
|---|---|---|
| Harness overall (26 scored sites, Chrome as reference) | **50.7 / 100** (best run 53.6) | `harness/out/history.csv`, run `v8-jit-osr-layout-spa` |
| Sites with content score < 30 | gnu.org 16, doc.rust-lang.org 27, bbc.com/news 14, theguardian 6.7, old.reddit 24, github.com 27, amazon.in 25 | `harness/out/results.json` |
| Sites blocked outright | arstechnica (HTTP 405), stackoverflow (HTTP 403) | same |
| test262 built-ins | 55.6 % (13,276 / 23,897), 0 panics | `docs/NEXT_STEPS.md` |
| test262 language | 78.7 % (old binary) | same |
| Workspace tests | 1705 passed, 0 failed | this session |
| NDTV first frame (desktop) | ~4.5 s (was 11.9 s) | `nav_profile` this session |
| NDTV / BBC first frame on the vivo phone | 4–10 s, the old page stays on screen meanwhile | phone survey 2026-12-14 |
| Scroll frame, desktop, 40 px fling | NDTV 7.6 ms, BBC 3 ms, GitHub ~20 ms (full raster) | `scroll_blit_overlay_test` + probe |
| Flipkart obfuscated script | 3.0 s in priti12 (~34M ops/s) | op-stats |
| Lines of code | Rust 305K source + 41K tests, Kotlin 9.2K | this session |

### Phone numbers (vivo, release APK, 2026-12-14, from the on-device diag log)

Read them with `adb shell cat /sdcard/Android/data/com.nirvana.browser/files/diag/nirvana-diag.txt`
(in Git Bash prefix `MSYS_NO_PATHCONV=1`).

| Site | Load finished | Scroll frame avg (1 s windows) |
|---|---|---|
| flipkart.com | 3.7 s | 31–38 ms (about 30 fps) |
| ndtv.com | 4.4 s | **103–126 ms (8–10 fps), the worst** |
| bbc.com/news | 6.4 s | 116 ms, then 20 ms |
| github.com/rust-lang/rust | 3.2 s | 37–51 ms |
| hi.m.wikipedia.org (भारत) | 10.7 s (layout alone 806 ms) | 22–24 ms |

Every scroll frame on every site was over the 16.7 ms budget, so the phone scrolled at
10–45 fps: this was the "laggy feel". Fixed for page scrolling (see Done): now 14–17 ms.
Still open: scrolling while a long script runs (S-01 lock split), inner scrollers (S-09),
pinch zoom (S-08).

## Done

| ID | Commit | Result |
|---|---|---|
| D-01 | (this commit) | The force-dark stylesheet (one grey for every `div` and `button`) is replaced by a paint-time filter like Chrome's: light backgrounds darkened and dark text lightened in CIELAB with hue kept; black logos and icons on transparency lightened; photos untouched; already-dark pages skipped. Wikipedia's wordmark is visible again. 7 unit tests |
| I-02 | (this commit) | `DiagLog`: load, first-paint and scroll-frame lines also go to a file on the phone (host names only, capped at 512 KB) |
| S-01/S-02 (scroll part) | 6b0edcc | Phone scroll went from 20–126 ms per frame to 14–17 ms (60 fps, vsync-bound) on Wikipedia, NDTV, BBC, Flipkart and GitHub. Three causes, each measured on the phone: (1) with the Vulkan surface every scroll frame painted the whole page twice (once in `ensure_framebuffer`, once in `present_surface`), and the shift-and-repaint path was off whenever the GPU was active; (2) presenting through Vulkan uploaded a new 10 MB texture per frame (~20 ms, and the textures piled up in the cache); now the frame is copied straight into the window buffer with `ANativeWindow_lock` (one memcpy), and the GPU cache frees images only it still holds; (3) a real rendering bug the CPU path exposed: `overflow` on html/body clipped the page to one screen (CSS Overflow §3.3 says it belongs to the viewport), which blanked Wikipedia and NDTV below the first screen. Tests: `viewport_overflow_test` |
| L-02 (part), L-10, L-06 | (this commit) | Time to first paint on the phone (vivo, release APK; network varies run to run): NDTV 5.9 s → 2.2 s, BBC 7.8 s → 1.0–1.3 s, GitHub 3.1 s → 2.3 s, Flipkart 3.8–7.1 s → 1.8–3.6 s, Wikipedia 6.5 s → 2.7 s when its HTML arrives in ~1.2 s (it sometimes takes 4 s on its own). The first paint used to wait for every script, image and font of the page, even though it is drawn without scripts. Now it waits only for the HTML, stylesheets and at most 500 ms of web fonts; scripts download on their own thread and run once they are in; `<img>` and CSS background images load in the background and appear as they land; fonts that miss the 500 ms swap in later (`font-display: swap`, through the existing font generation in the style key). A page's scripts wait up to 2 s for its first images, because a big page's scripts hold the engine for seconds (Flipkart: 8.8 s in priti12), and anything not on screen by then stays missing until they finish. The diag log now breaks every load down (`NirvanaPaint`: html, stylesheet wave and its slowest request, fonts, commit setup and first render, lock wait). L-06 checked: the client already pools connections, speaks h2 and decodes gzip/br |
| L-01 | — | Correction: the progress bar already exists and runs (seen at ~85 % in a 4 s screenshot). Keeping the old page until the new one paints is also what Chrome does. The real problem is load time (L-02..L-04) |

---

## A. Page loading and perceived speed (biggest user complaint)

| ID | P | Problem | Evidence | Fix plan |
|---|---|---|---|---|
| L-01 | P0 | No feedback after tapping a link or Enter: the old page stays for 4–10 s, so the app feels dead | Measured: phone survey, NDTV and BBC 4 s shots show the previous site | Show a progress bar at once in `NirvanaView.loadUrl`; blank or dim the old page once the response headers arrive; drive progress from real fetch events |
| L-02 | P0 | The network fetch for the main document plus CSS takes ~3.3 s on NDTV before anything paints | Measured: desktop profile | Paint as soon as HTML and blocking CSS arrive; do not wait for sub-resources; stream HTML (parse while downloading) |
| L-03 | P0 | No HTML streaming: the whole document downloads before parsing starts | Code: `fetch_navigation` returns the full body | Incremental tokenizer feed plus a first paint after ~N KB or the first `</head>` + body content |
| L-04 | P0 | Blocking stylesheets are fetched one wave at a time | Suspected: profile shows serial waves on some sites | Start every `<link rel=stylesheet>` and `@import` fetch in parallel as soon as it is parsed (preload scanner) |
| L-05 | P1 | No preload scanner for scripts, images and fonts | Code | Speculative tokenizer pass that starts fetches early |
| L-06 | P1 | HTTP connection reuse and HTTP/2 multiplexing: not verified on the phone | Suspected | Measure connections per page; make sure one pooled client with keep-alive and h2 (ALPN) is used for everything |
| L-07 | P1 | No HTTP disk cache across app restarts (check `Cache-Control`, `ETag`, `304`) | Suspected | Persistent HTTP cache in `nirvana_net` with validation; prove with a test that the second load does 0 full downloads |
| L-08 | P1 | DNS: no prefetch or cache across navigations | Suspected | DNS cache with TTL; `dns-prefetch` and `preconnect` hints |
| L-09 | P1 | `<link rel=preload/preconnect/modulepreload>` hints are ignored or only partly used | Suspected | Honour all hint types |
| L-10 | P1 | Web fonts block text: check whether text is invisible until fonts load | Suspected | `font-display` support (swap/fallback/optional) with a 100 ms block period |
| L-11 | P1 | Images decode at full size even when they are shown small | Suspected | Decode at display size (downscale during decode) to save CPU and memory on the phone |
| L-12 | P1 | `loading=lazy` images: confirm they wait until near the viewport | Suspected | Viewport-margin based fetch scheduling |
| L-13 | P1 | `srcset`/`sizes`/`<picture>` selection: confirm the right DPR candidate is chosen (phone DPR 2.625) | Suspected | Unit tests with the phone DPR |
| L-14 | P1 | The first engine created in the process pays ~0.35 s of font and UA-sheet setup (now prewarmed on a thread; check that it is not still on the critical path on the phone) | Measured on desktop | Time on the phone; move the system font scan into a cached index file |
| L-15 | P1 | Back/forward does not restore instantly (no bfcache) | Suspected | Keep the last N documents with display lists in memory; restore scroll position |
| L-16 | P1 | Style recalc for the whole tree after every JS mutation batch | Suspected: `has_mutated` triggers a full `compute_styles_animated` | Incremental style invalidation (dirty bits per subtree, selector invalidation sets) |
| L-17 | P1 | Layout re-runs for the whole tree after small changes | Suspected | Incremental layout with dirty flags; relayout boundaries |
| L-18 | P1 | Display list rebuilt from scratch every frame | Suspected | Retain display list items per box; rebuild only dirty subtrees |
| L-19 | P2 | Speculative prefetch of a link on touch-down (Chrome does this) | — | Start the fetch on `ACTION_DOWN` over a link; cancel if no click |
| L-20 | P2 | No prerender of the URL-bar suggestion | — | Later, after L-15 |
| L-21 | P2 | `Save-Data` / slow-network mode | — | Lower image quality and skip autoplay media on 2G/3G |
| L-22 | P1 | Third-party ad and analytics scripts still run when adblock misses them | Measured: NDTV and Flipkart spend seconds in scripts | Widen adblock lists; defer known analytics until idle |
| L-23 | P1 | Time-sliced dynamic scripts: a single huge script still blocks for its whole run (no preemption inside one script) | Measured: Flipkart 3 s script | Run page JS off the UI lock (see S-01), or add interpreter yield points for long scripts |
| L-24 | P2 | `requestIdleCallback` scheduling: confirm idle work never runs during scroll | Suspected | Idle deadline based on frame budget |
| L-25 | P2 | No measured "time to first paint" and "largest contentful paint" exposed in the app | — | Record FCP and LCP per navigation; show them in a debug overlay; write them to a local log the harness can read (vivo hides logcat) |

## B. Scrolling, tapping and the "laggy feel"

| ID | P | Problem | Evidence | Fix plan |
|---|---|---|---|---|
| S-01 | P0 | One global `TabManager` lock: commit, JS, render and scroll all wait on each other, so any long script freezes scrolling | Code: `manager()` in `jni_api.rs` | Split: a compositor that owns the last rastered tiles and scrolls them without the engine lock; JS and layout on their own thread |
| S-02 | P0 | Scroll still rasters on the CPU: phone raster is 2–3× slower than desktop | Measured | Tile-based raster cache (256×256 tiles) plus GPU compositing through `nirvana_gpu`; scrolling only moves tiles |
| S-03 | P0 | Pages with `backdrop-filter` (GitHub) fall back to a full raster every scroll frame (~20 ms desktop, ~50 ms phone) | Measured | Cache the backdrop region; or blur on the GPU |
| S-04 | P1 | No fling physics check against Chrome (velocity, friction, overscroll glow/stretch) | Suspected | Use Android `OverScroller` values; add the stretch overscroll effect |
| S-05 | P1 | Tap delay: check for a 300 ms wait or a double-tap zoom wait on pages with `width=device-width` | Suspected | No delay when the viewport is not zoomable |
| S-06 | P1 | Hit testing walks the whole box tree on every tap | Suspected | Spatial index for hit testing |
| S-07 | P1 | `:active` and `:hover` feedback on tap is slow or missing | Suspected | Apply the `:active` state on touch-down and repaint only that element |
| S-08 | P1 | Pinch zoom re-rasters each frame instead of scaling tiles | Suspected | Scale cached tiles while pinching; re-raster at the end |
| S-09 | P1 | Scrollable inner elements (`overflow:auto` divs, carousels) do not get the shifted-blit fast path | Suspected | Per-scroller layers |
| S-10 | P1 | `scroll-snap` carousels (Flipkart and Amazon banners) are not supported | Suspected: almost no code mentions `scroll-snap` | Implement `scroll-snap-type/align/stop` in fling end handling |
| S-11 | P1 | `overscroll-behavior` and `touch-action` are not honoured (maps, carousels, pull-to-refresh fights) | Suspected | Parse both and feed them to the gesture code |
| S-12 | P1 | Passive event listeners: a `touchmove` listener can block scroll | Suspected | Default passive for `touchstart`/`touchmove` on window, document and body, like Chrome |
| S-13 | P1 | CSS animations and transitions run on the main lock and re-raster everything | Suspected | Compositor-only animations for `transform` and `opacity` |
| S-14 | P1 | Full-band raster gives a 1 px difference against the full renderer at fractional scales | Measured: Flipkart row 2031 | Snap band edges to device pixels the same way in both paths |
| S-15 | P2 | Fractional clamp at the page bottom gives small anti-aliasing differences | Measured | Snap the final scroll offset to device pixels |
| S-16 | P2 | No frame-time overlay in the app to show jank on the phone | — | Debug overlay with frame times (vivo hides logs) |
| S-17 | P2 | Keyboard open/close re-lays out the page and jumps | Suspected | Visual viewport resize without relayout, matching Chrome's `resizes-visual` default |
| S-18 | P2 | Smooth `scrollTo({behavior:'smooth'})` and `scroll-behavior: smooth` | Suspected | Animate on the compositor |
| S-19 | P2 | Find-in-page highlight scroll and position | Suspected | Test with long pages |

## C. Layout correctness (why pages "don't look right")

| ID | P | Problem | Evidence | Fix plan |
|---|---|---|---|---|
| C-01 | P0 | The Guardian renders almost nothing right (content 6.7, block 6.3) | Measured: harness | Reduce with screenshot diff; likely grid or `display:contents` plus custom properties |
| C-02 | P0 | BBC News content score 14 | Measured | Same method; also see J-01 (React state commits) |
| C-03 | P0 | gnu.org content score 16, block 35 | Measured | Simple old-style HTML: likely float or table layout; find with the harness diff |
| C-04 | P1 | doc.rust-lang.org/book content 27: sidebar and theme JS | Measured | mdBook uses `localStorage` themes plus a fixed sidebar |
| C-05 | P1 | GitHub content 27 | Measured | Primer CSS: grid, `:has()`, container queries |
| C-06 | P1 | old.reddit content 24 | Measured | Tables plus floats |
| C-07 | P1 | Amazon home content 25 (when not blocked) | Measured | Flex wrap plus `aspect-ratio` carousels |
| C-08 | P1 | Wikipedia mobile content 42, desktop 49, Hindi 41 | Measured | Infobox tables, `hatnote`, collapsible sections; Hindi shaping widths |
| C-09 | P1 | MDN 46 | Measured | Grid areas plus `@layer` plus `:is()` |
| C-10 | P1 | python.org 51 and kubernetes.io 61 | Measured | — |
| C-11 | P1 | CSS Grid: auto-placement dense, `subgrid`, `minmax(auto, …)`, `fit-content()`, named lines across areas | Suspected | WPT `css/css-grid` subset in the harness |
| C-12 | P1 | Flexbox: `flex-basis: content`, nested percentages, `min-width:auto` in columns, baseline alignment | Suspected | WPT `css/css-flexbox` |
| C-13 | P1 | Tables: `colspan`/`rowspan` widths, `table-layout:fixed`, `border-collapse` conflicts | Suspected | WPT `css/css-tables` |
| C-14 | P1 | Floats and clearance around block formatting contexts | Suspected | WPT `css/CSS2/floats` |
| C-15 | P1 | `position: sticky` inside overflow containers and tables | Suspected | Tests |
| C-16 | P1 | Container queries (`@container`, `cqw/cqh`) | Suspected: partial | WPT `css/css-contain/container-queries` |
| C-17 | P1 | `:has()` invalidation after DOM changes | Suspected | Tests with mutation then render |
| C-18 | P1 | `aspect-ratio` with min/max and in flex items | Suspected | Tests |
| C-19 | P1 | Intrinsic sizing: `min-content`/`max-content`/`fit-content` for everything | Suspected | — |
| C-20 | P1 | `display: contents` children placement | Suspected | — |
| C-21 | P1 | Writing modes and RTL (`direction:rtl`, Arabic and Urdu sites) | Suspected | WPT `css/css-writing-modes` subset |
| C-22 | P1 | Text: `text-wrap: balance/pretty`, `hyphens`, `word-break: keep-all`, `overflow-wrap:anywhere` | Suspected: little code | Implement in the line breaker |
| C-23 | P1 | `line-clamp` / `-webkit-line-clamp` with ellipsis (used on almost every news card) | Suspected | Tests |
| C-24 | P1 | `text-overflow: ellipsis` in flex children | Suspected | — |
| C-25 | P1 | Multi-column layout (`column-count`, `column-gap`, breaking) | Suspected | — |
| C-26 | P2 | `shape-outside` | Suspected: no code found | Implement after floats are solid |
| C-27 | P2 | `zoom` property (old sites and some Chinese sites use it) | Suspected | — |
| C-28 | P2 | `env(safe-area-inset-*)` with display cutouts | Suspected | Feed real insets from Android |
| C-29 | P2 | `scrollbar-gutter`, classic scrollbars inside elements | Suspected | — |
| C-30 | P2 | Ruby (`<ruby>`) for Japanese sites | Suspected | — |
| C-31 | P2 | `<details>/<summary>` marker and open animation | Suspected | — |
| C-32 | P2 | `<dialog>` top layer and `::backdrop`; popover API top layer | Suspected: no `popover` code found | Top-layer stack in painter |
| C-33 | P2 | CSS anchor positioning | Suspected | Later; Chrome 125+ sites |
| C-34 | P2 | `@scope` and CSS nesting edge cases | Suspected | — |
| C-35 | P2 | Fragmentation for print and PDF (break-inside, orphans/widows) | Suspected | Tied to the PDF exporter |
| C-36 | P2 | Viewport units `dvh/svh/lvh` changing when the URL bar hides | Suspected | — |
| C-37 | P1 | Very large coordinates: f32 precision on pages taller than ~16M px (found a hang this session in tile planning) | Measured: fixed one case | Audit every `while` loop that adds f32 steps; use f64 for page coordinates in layout |
| C-38 | P2 | Inline formatting: `vertical-align` with mixed font sizes, `line-height` normal per font metrics | Suspected | — |

## D. Painting, colours, fonts and images ("buttons and colours wrong")

| ID | P | Problem | Evidence | Fix plan |
|---|---|---|---|---|
| D-01 | P0 | App force-dark makes some logos and text dark-on-dark (e.g. the "विकिपीडिया" wordmark) | Measured: phone screenshots | Chrome-style auto-dark: do not invert images or SVG logos; only invert when the page has no `color-scheme: dark`; add a per-site toggle, default off |
| D-02 | P0 | BBC images stay grey: placeholder removed by React state that never commits | Measured | See J-01 |
| D-03 | P1 | Form controls (buttons, inputs, selects, checkboxes) do not match Chrome Android's default look | Suspected: user reports "buttons wrong" | Copy Chrome's UA control metrics: 4 px radius, colours, `accent-color`, focus ring |
| D-04 | P1 | `appearance: none` styled buttons: check that the UA look is fully dropped | Suspected | Tests |
| D-05 | P1 | Modern colours: `oklch`, `color-mix()`, `lab`, `light-dark()`, relative colour syntax | Suspected: partial | Unit tests per function |
| D-06 | P1 | Colour management: images in Display-P3 or with ICC profiles look washed out | Suspected | Read ICC; convert to sRGB at decode |
| D-07 | P1 | Text anti-aliasing and hinting vs Chrome (gamma, subpixel positioning) | Suspected | Side-by-side glyph tests at phone DPR |
| D-08 | P1 | Font fallback for Indic scripts, emoji and CJK: wrong font chosen or tofu boxes | Suspected | Fallback chain from Android `fonts.xml`; test pages per script |
| D-09 | P1 | Colour emoji (COLRv1 / CBDT) rendering | Suspected | — |
| D-10 | P1 | `font-feature-settings`, `font-variant-*`, variable font axes (`font-variation-settings`) | Suspected | — |
| D-11 | P1 | `unicode-range` in `@font-face` was half-finished in an earlier session | `docs/NEXT_STEPS.md` | Finish it; it decides which font file downloads |
| D-12 | P1 | `document.fonts` / `FontFace` API missing | Code: no mention found | Implement; many sites wait on `document.fonts.ready` |
| D-13 | P1 | Box-shadow and blur quality and speed (large blur radius is slow) | Suspected | Fast box blur (3-pass) plus caching |
| D-14 | P1 | `filter` (drop-shadow, brightness, etc.) and `mix-blend-mode` correctness | Suspected | WPT `css/filter-effects` subset |
| D-15 | P1 | `clip-path` shapes and `mask` with SVG references | Suspected | — |
| D-16 | P1 | SVG: `<use>` across files, `<foreignObject>`, filters, markers, text on path | Suspected | Run resvg's test suite for the SVG module |
| D-17 | P1 | Gradients: banding on dark gradients (no dithering) | Suspected | Add dithering like Skia |
| D-18 | P2 | Image formats: AVIF and JPEG XL decode | Suspected | Check `nirvana_gfx` decoders |
| D-19 | P2 | `image-rendering: pixelated`, `object-position`, `object-fit` on video | Suspected | — |
| D-20 | P2 | Canvas 2D: text metrics, `filter`, `Path2D`, `createImageBitmap` (no code found) | Suspected | Run canvas WPT subset |
| D-21 | P2 | Focus rings (`:focus-visible`) to match Chrome | Suspected | — |
| D-22 | P2 | Scrollbar colours (`scrollbar-color`) | — | — |
| D-23 | P2 | Selection highlight colour and `::selection` | Suspected | — |
| D-24 | P2 | Cursor/caret blink and colour in inputs (`caret-color`) | Suspected | — |

## E. JavaScript engine (priti12): speed and correctness

| ID | P | Problem | Evidence | Fix plan |
|---|---|---|---|---|
| E-01 | P0 | Call overhead dominates: ~34M ops/s, obfuscated Flipkart script 3 s (Chrome V8 runs it in well under 100 ms) | Measured: op-stats | Inline caches for calls; avoid allocating a frame object per call; register-based calling convention |
| E-02 | P0 | test262 built-ins only 55.6 % | Measured | Work through failing directories by size: `Array`, `String`, `RegExp`, `Date`, `Intl`, `TypedArray` |
| E-03 | P1 | test262 language 78.7 % on an old binary | Measured | Re-run; fix by directory |
| E-04 | P1 | Property access: shapes/hidden classes and inline caches for get/set | Suspected | Profile property-heavy code (React reconciliation) |
| E-05 | P1 | JIT coverage: which functions go to the JIT, OSR, deopt correctness | `jit_differential_test` exists | Extend the differential test with React and lodash-like code |
| E-06 | P1 | GC pauses during scroll (stop-the-world) | Suspected | Measure pause times; incremental or generational GC |
| E-07 | P1 | Parse speed for big bundles (1–5 MB) | Suspected | Lazy function parsing (pre-parse inner functions) |
| E-08 | P1 | Bytecode cache across loads for the same script URL | — | Cache compiled bytecode keyed by script hash in the HTTP cache |
| E-09 | P1 | `RegExp` performance (backtracking engine?) and `v` flag, lookbehind, named groups | Suspected | Test262 RegExp plus a ReDoS guard |
| E-10 | P1 | `Intl` completeness (DateTimeFormat, NumberFormat, Segmenter, PluralRules with Indian locales) | Suspected | ICU4X data |
| E-11 | P1 | `async`/`await` and microtask ordering exactness (React 18 and frameworks rely on it) | Suspected | test262 `async` dirs plus tests with promise ordering |
| E-12 | P1 | Error stack traces (`Error.stack` format like V8): some libraries parse it | Suspected | V8-compatible stack strings |
| E-13 | P2 | `WeakRef`/`FinalizationRegistry` real semantics with the GC | Suspected | — |
| E-14 | P2 | `SharedArrayBuffer`/`Atomics` (needs cross-origin isolation) | Suspected | — |
| E-15 | P2 | Temporal, decorators, `using` declarations (newer syntax) | Suspected | — |
| E-16 | P2 | Memory per tab for JS heaps on low-end phones | Suspected | Measure; heap limit per tab |
| E-17 | P2 | Source maps and a debugger hook (for DevTools, see I-12) | — | — |

## F. DOM and Web APIs (why sites "don't work")

| ID | P | Problem | Evidence | Fix plan |
|---|---|---|---|---|
| F-01 | P0 | React (and possibly other frameworks) state updates do not commit after hydration on BBC: `onLoad` and `useEffect` updates do not change the DOM | Measured | Reduce with a minimal React 18 page in a test; check `MessageChannel` scheduling, `queueMicrotask`, `event.currentTarget`, and the `load` event on `<img>` |
| F-02 | P0 | `<img>` `load`/`error` events and `img.complete`/`naturalWidth` with background image loading (new this session) | Suspected: images now arrive later | Fire `load` on delivery from the background inbox; test it |
| F-03 | P1 | `history.pushState`: no code mention found in the JS layer; SPA navigation may be broken | Code grep: 0 matches | Verify with a test; implement `pushState/replaceState/popstate` plus the Navigation API |
| F-04 | P1 | Web Workers (`new Worker`) not wired: the `nirvana_workers` crate exists but the app does not use it | Code: not in `nirvana_android` deps | Wire it; many sites move work to workers |
| F-05 | P1 | Service Workers (`nirvana_sw`) not wired | Same | Wire; needed for PWAs and offline |
| F-06 | P1 | WebAssembly (`nirvana_wasm`) not wired | Same | Wire to priti12; many sites (Figma, Google apps) need it |
| F-07 | P1 | WebGL (`nirvana_webgl`) not wired | Same | Wire to `nirvana_gpu` |
| F-08 | P1 | `setImmediate` missing (some old libraries feature-test it; fine), `createImageBitmap` missing, `CompressionStream` missing | Code grep | Implement the last two |
| F-09 | P1 | `IntersectionObserver` root margins and thresholds accuracy (lazy loading and infinite scroll depend on it) | Suspected | Tests |
| F-10 | P1 | `ResizeObserver` loop limits and timing | Suspected | — |
| F-11 | P1 | Events: pointer events sequence, `click` after touch, `input`/`change`/`beforeinput`, composition (IME) events | Suspected | Event-order tests copied from Chrome behaviour |
| F-12 | P1 | Forms: submit with all encodings, `FormData`, file input with the Android picker, validation UI | Suspected | — |
| F-13 | P1 | Autofill and password manager integration (Android Autofill framework) | — | Expose form fields to the Android AutofillManager |
| F-14 | P1 | Cookies: `SameSite`, partitioned cookies, third-party blocking, `document.cookie` edge cases | Suspected | Test suite from WPT `cookies` |
| F-15 | P1 | `fetch`: streaming bodies, `AbortController`, CORS preflight, `keepalive`, redirects modes | Suspected | WPT `fetch/api` subset |
| F-16 | P1 | WebSocket and EventSource on the phone | Suspected | Test against an echo server |
| F-17 | P1 | `localStorage`/`sessionStorage`/IndexedDB quota and eviction (persistence added this session) | Partly measured | Quota per origin; eviction under storage pressure |
| F-18 | P1 | Custom elements: upgrade timing, `adoptedStyleSheets`, form-associated elements | Suspected | WPT `custom-elements` subset |
| F-19 | P1 | Shadow DOM: slots, `::part`, `:host-context`, event retargeting | Suspected | — |
| F-20 | P1 | `MutationObserver` delivery order and `attributeOldValue` | Suspected | — |
| F-21 | P2 | Clipboard API, Web Share (`navigator.share` missing), Notifications, Geolocation prompts | Code grep shows `share(` missing | Android intents for share; permission prompts UI |
| F-22 | P2 | Web Audio (`AudioContext` missing), MediaRecorder, getUserMedia, WebRTC | Code grep | Big items; after media is wired (K-*) |
| F-23 | P2 | Payment Request, WebAuthn / passkeys (Android Credential Manager) | Code grep | Passkeys first: many logins need them |
| F-24 | P2 | View Transitions API | Suspected | — |
| F-25 | P2 | `performance.*` timings real values (navigation timing, resource timing) | Suspected | — |
| F-26 | P2 | `BroadcastChannel` across tabs, `storage` events across tabs | Suspected | — |
| F-27 | P2 | `<iframe>`: sandbox, `srcdoc`, cross-origin isolation, `postMessage`, lazy iframes | Suspected | Run in a separate process once IPC is wired (I-10) |

## G. Network, security and site blocking

| ID | P | Problem | Evidence | Fix plan |
|---|---|---|---|---|
| G-01 | P0 | Google Search sends us to the `/sorry/` CAPTCHA page; Amazon serves an AWS WAF challenge | Measured | Do NOT try to get around these checks. Instead remove what makes us look unusual: a real Chrome-like `User-Agent` and UA client hints, correct `Accept`/`Accept-Language`/`Sec-Fetch-*` headers, HTTP/2, TLS behaviour. Then let the user solve any CAPTCHA themselves in the page (CAPTCHAs must render and work) |
| G-02 | P1 | arstechnica returns HTTP 405, stackoverflow 403 | Measured | Same header audit; compare our request headers with Chrome's byte by byte |
| G-03 | P1 | TLS: check certificate validation, OCSP stapling, HSTS preload list, certificate errors page | Suspected | Interstitial page like Chrome's |
| G-04 | P1 | Mixed content blocking and upgrade | Suspected | — |
| G-05 | P1 | Safe Browsing (malware/phishing lists) | — | Optional: use the Safe Browsing v4 API with user consent |
| G-06 | P1 | CSP enforcement (`script-src`, nonces, `strict-dynamic`) | Suspected | WPT `content-security-policy` subset |
| G-07 | P1 | CORS and CORB/ORB correctness | Suspected | — |
| G-08 | P2 | HTTP/3 (QUIC) | — | Later |
| G-09 | P2 | Brotli and zstd decoding | Suspected | Confirm both |
| G-10 | P2 | Proxy support and private DNS (DoH) | — | — |
| G-11 | P2 | Download manager: resume, large files, MIME sniffing, `Content-Disposition` names | Suspected | — |

## H. Site-by-site targets (top sites people actually open)

Each site gets a harness entry plus a phone screenshot check. Score target: content ≥ 85.

| ID | P | Site | Today | What is wrong |
|---|---|---|---|---|
| H-01 | P0 | google.com search | CAPTCHA page | G-01 |
| H-02 | P0 | youtube.com (mobile) | Empty "Try searching" home (normal for logged-out, no history), video playback not verified | Verify search results page and video play (K-01) |
| H-03 | P0 | amazon.in | WAF challenge, content 25 | G-01, C-07 |
| H-04 | P0 | flipkart.com | Now paints in 4 s on phone; endless "Hang on, loading content" at the bottom | Infinite scroll: F-09 and E-01 |
| H-05 | P0 | bbc.com/news | Grey images, content 14 | F-01, C-02 |
| H-06 | P1 | ndtv.com | 10 s to first content on phone | L-01..L-04 |
| H-07 | P1 | theguardian.com | Content 6.7 | C-01 |
| H-08 | P1 | github.com | Content 27; full raster scrolls | C-05, S-03 |
| H-09 | P1 | wikipedia (en/hi, mobile) | Content 41–49 | C-08, D-08 |
| H-10 | P1 | instagram.com, facebook.com, x.com | Not measured | Login flows, React, infinite scroll, video |
| H-11 | P1 | whatsapp web, gmail, google docs | Not measured | WebAssembly, workers, service workers |
| H-12 | P1 | hotstar / jiocinema / netflix | Not measured | DRM, see `docs/ROADMAP-2026-12.md` §1 |
| H-13 | P1 | stackoverflow | 403 | G-02 |
| H-14 | P1 | reddit (new) | Not measured | Web components + shadow DOM |
| H-15 | P2 | paytm, phonepe web, irctc | Not measured | Forms, captchas (user solves), payments pages |
| H-16 | P2 | news sites in Hindi (aajtak, bhaskar, amarujala) | Not measured | Indic fonts D-08, ads L-22 |
| H-17 | P2 | maps.google.com | Not measured | WebGL F-07, gestures S-11 |
| H-18 | P2 | chatgpt.com, claude.ai | Not measured | Streaming fetch, Cloudflare checks |

Extend `harness/sites.txt` from 30 to **200 sites** (Indian top sites included) and score them all every night.

## I. Android app: Chrome-like features and UI

| ID | P | Problem | Evidence | Fix plan |
|---|---|---|---|---|
| I-01 | P0 | No loading progress indicator (see L-01) | Measured | Thin progress bar under the URL bar; a stop button while loading |
| I-02 | P0 | Release app logs are invisible on vivo; we cannot see field problems | Measured | Write a rotating local log file plus a "Send debug report" option the user triggers |
| I-03 | P1 | Tab switcher speed and tab thumbnails | Suspected | — |
| I-04 | P1 | URL bar: suggestions from history and bookmarks, search engine choice, paste-and-go | Suspected | — |
| I-05 | P1 | Pull-to-refresh | Suspected | — |
| I-06 | P1 | Text selection handles, copy, "search for…", long-press menu on links and images | Suspected | — |
| I-07 | P1 | Site settings: permissions per site, clear data per site, JavaScript toggle | Suspected | — |
| I-08 | P1 | Incognito tabs fully isolated (storage isolation done this session; check cookies, cache, history) | Partly measured | Tests |
| I-09 | P1 | Crash recovery: restore tabs after a crash | `nirvana_ipc` has it, not wired | Wire |
| I-10 | P1 | Multi-process tab isolation (`nirvana_ipc`) not wired: one bad page can crash the whole app | Code | Wire after S-01 split |
| I-11 | P1 | Accessibility (`nirvana_a11y`) not wired: TalkBack cannot read pages | Code | Wire to Android's AccessibilityNodeProvider |
| I-12 | P2 | DevTools (`nirvana_devtools`) not wired | Code | Wire behind a developer setting |
| I-13 | P2 | Reader mode and find-in-page from `nirvana_ipc`: check which parts the app really uses | Suspected | — |
| I-14 | P2 | Translate page | — | Later |
| I-15 | P2 | Password manager, sync, payment autofill | — | Android Credential Manager first |
| I-16 | P2 | Desktop-site toggle | Suspected | — |
| I-17 | P2 | Text size / zoom setting, force-enable zoom | Suspected | — |
| I-18 | P2 | Dark mode UI vs page dark mode (see D-01) | Measured | — |
| I-19 | P2 | App size 34.7 MB APK: reduce (split ABIs, strip symbols, compress data) | Measured | — |
| I-20 | P2 | Battery and heat: background tabs must stop timers and animations | Suspected | Freeze hidden tabs after 5 min like Chrome |

## K. Media

| ID | P | Problem | Evidence | Fix plan |
|---|---|---|---|---|
| K-01 | P0 | `<video>` playback on YouTube and news sites not verified on the phone this session | — | Phone test: YouTube watch page, NDTV live, an MP4 file |
| K-02 | P1 | `nirvana_media` (HLS/DASH ABR, MSE, WebVTT) is not a dependency of `nirvana_android` | Code | Check what the app's player actually uses; wire or remove duplicate code |
| K-03 | P1 | Fullscreen video, picture-in-picture, background audio, media notification controls | Suspected | — |
| K-04 | P1 | Autoplay policy like Chrome (muted autoplay only) | Suspected | — |
| K-05 | P2 | DRM / EME | `docs/ROADMAP-2026-12.md` §1 | — |
| K-06 | P2 | Web Audio | F-22 | — |

## M. Stability, memory and testing

| ID | P | Problem | Evidence | Fix plan |
|---|---|---|---|---|
| M-01 | P0 | Brutal stress test found 4 infinite loops this session (f32 tile planning). More loops of the same kind may exist | Measured | Audit all `while` loops over f32/f64 in layout and gfx; add an iteration cap with a debug assertion |
| M-02 | P1 | Run the brutal stress test with 10× more seeds nightly; keep `NIRVANA_STRESS_DUMP` outputs as regression files | — | — |
| M-03 | P1 | Memory per tab on the phone not measured | — | `dumpsys meminfo` per site; set budgets |
| M-04 | P1 | Out-of-memory handling: huge images, huge DOMs | Suspected | Decode limits; discard tiles under pressure (`onTrimMemory`) |
| M-05 | P1 | Fuzzing: HTML, CSS and JS parsers with `cargo fuzz` | — | Run for 1 h per parser per week |
| M-06 | P1 | WPT (web-platform-tests) is not run as a whole; only small subsets | Code | Build a WPT runner that reports pass rate per directory; track it like test262 |
| M-07 | P1 | Harness has 30 sites; make it 200 with phone-DPR screenshots | — | H section |
| M-08 | P1 | Phone end-to-end test script (`perf_probe.py` lives in the scratchpad) should be in the repo | — | Move to `harness/phone/`, remove personal-data screens, document it |
| M-09 | P2 | Test for every fixed item in this file (no fix without a test) | — | Process rule |
| M-10 | P2 | CI: run workspace tests, Android build and a short stress test on every push | — | GitHub Actions |

---

## How to work through this list

1. Work in this order. Each step is one or more commits, with its test:
   1. **Feel**: L-01, I-01, D-01, I-02.
   2. **Loading**: L-02, L-03, L-04, L-07, L-10.
   3. **Smoothness**: S-01, S-02, S-03, S-10, S-12.
   4. **Broken sites**: F-01, F-02, F-03, C-01, C-02, C-03, G-01 (headers only).
   5. **JS speed**: E-01, E-04, E-07, E-08.
   6. **Wire the unused crates**: F-04, F-05, F-06, I-10, I-11, K-02.
   7. **Everything else**, by priority.
2. Before each fix, write a test that fails. After the fix, the test passes and the full workspace stays green.
3. After every group, build the release APK, install it on the vivo phone, and take the 4 s / 10 s / 25 s / scroll screenshots for the H-section sites. Never commit phone screenshots that show personal data.
4. Re-run the harness and append the score to `harness/out/history.csv`. Today's baseline is 50.7.
5. Update this file: move finished items to a "Done" section with the commit hash and the measured result.

## Rules that stay in force

- priti12 is our own JS engine. Do not switch to V8 or SpiderMonkey.
- `unsafe` only for FFI (`nirvana_gpu`, the Android JNI layer, the priti12 JIT's executable memory).
- Never bypass CAPTCHAs or bot checks. Make the browser behave correctly and let the user solve challenges.
- No padding lines of code to hit a number. Lines grow only with real features and tests.
