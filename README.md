<div align="center">

<img src="docs/assets/nirvana-hero.svg" alt="Nirvana Browser Engine: a web engine written from scratch in Rust" width="100%"/>

<br/>

[![Rust 2024](https://img.shields.io/badge/Rust-2024_edition-b7410e?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
[![Tests](https://img.shields.io/badge/tests-714_passing-2f855a?style=flat-square)](#testing)
[![html5lib](https://img.shields.io/badge/html5lib-8%2C701%2F8%2C701-2f855a?style=flat-square)](#what-is-actually-ours)
[![Chrome match](https://img.shields.io/badge/visual_match_vs_Chrome-53.2%2F100_(27_sites)-2f855a?style=flat-square)](#how-close-is-it-to-chrome)
[![Download APK](https://img.shields.io/badge/Android_APK-arm64--v8a-3b5bdb?style=flat-square&logo=android&logoColor=white)](https://github.com/viroaryan/browserengine/releases/latest)
[![JS engine](https://img.shields.io/badge/JS_engine-priti12_(own)-7c3aed?style=flat-square)](#priti12-the-engines-own-javascript-engine)
[![test262](https://img.shields.io/badge/test262-language_91.9%25_·_built--ins_59.8%25-7c3aed?style=flat-square)](#testing)
[![Vulkan GPU](https://img.shields.io/badge/GPU_painter-Vulkan_+_own_GLSL→SPIR--V-0f766e?style=flat-square)](#what-is-actually-ours)
[![License](https://img.shields.io/badge/license-source--available-6b7280?style=flat-square)](LICENSE)
[![Instagram](https://img.shields.io/badge/@viro.coder.aryan-E4405F?style=flat-square&logo=instagram&logoColor=white)](https://www.instagram.com/viro.coder.aryan/)
[![Website](https://img.shields.io/badge/website-web.arivna.com-2f6fd0?style=flat-square)](https://web.arivna.com)

**[Website](https://web.arivna.com)** · **[Download APK](https://github.com/viroaryan/browserengine/releases/latest)** · **[Status](#status-in-one-paragraph)** · **[JS engine](#priti12-the-engines-own-javascript-engine)** · **[Visual proofs](#visual-proofs-nirvana-vs-chrome)** · **[What's ours](#what-is-actually-ours)** · **[Architecture](#architecture)** · **[Chrome comparison](#how-close-is-it-to-chrome)** · **[Build](#building)** · **[Roadmap](#roadmap)** · **[License](#license)**

</div>

---

## Status in one paragraph

Nirvana is a browser engine written from the ground up in Rust: it fetches pages over its
own **HTTP/1.1 + HTTP/2 (HPACK) + RFC 6455 WebSocket + Brotli** client with **RFC 8305 Happy Eyeballs**, parses **HTML5**, builds a **DOM + Shadow DOM**,
runs the CSS cascade, lays out boxes (including **own CSS Grid**), decodes **PNG / JPEG / WebP (incl. animated) / GIF / APNG / AVIF (incl. HDR) / BMP / ICO**
images and **WOFF / WOFF2** fonts with its own decoders, paints on CPU or its own **Vulkan GPU + GLSL→SPIR-V**
renderer, supports **Media Source Extensions (`MediaSource`/`SourceBuffer`)**, and executes scripts on **[`priti12`](#priti12-the-engines-own-javascript-engine)**, its own
JavaScript engine — shipped inside an Android browser app. It is **not** a wrapper around Android WebView,
Chromium, WebKit or Gecko, and it does not link Boa, `ureq`, `taffy`, `brotli`, `wuff` or `image` in release builds.
It is also **not** ready to replace your browser: measured against fresh Chrome references on **27 scored live sites**, pages
currently match **53.2 out of 100** overall (**`74.3%` blocks**, **`90.5%` pixels**, **0 failures**, **3 WAF-blocked**; up from **27.1** with the old parser and **46.5** earlier). Well-structured pages
(example.com `99.6`, lite.cnn.com `84.6`, YouTube `82.0`, The Rust Book `74.9`, go.dev `70.5`, SQLite `66.6`, Kubernetes `60.6`, GNU `60.0`, GitHub `59.0`, HN `57.2`, BBC News `57.1`, Rust `56.2`, Hindi Wikipedia `54.8`, info.cern.ch `52.0`, Wikipedia `50.4`) look
close to Chrome; dynamic client-hydrated SPAs and third-party consent overlays (`theguardian.com` `9.0` cookie CMP, `old.reddit.com` `22.2` Lit loader, `archive.org` `27.6`, `flipkart.com` `41.4`) remain the main fidelity gaps.
Everything below is measured in this repository, and the numbers are what they are.

## What is actually ours

A browser is many subsystems. Some are written here from scratch; for others the engine uses
well-known Rust libraries, the same way Firefox uses outside libraries for fonts and images.
This table is the honest split.

| Layer | Written here | Library used | Notes |
| :--- | :---: | :--- | :--- |
| HTML tokenizer + tree builder | ✅ | — | Passes **all 7,028** html5lib tokenizer tests and **all 1,673** tree-construction tests |
| DOM | ✅ | — | Arena tree with typed `NodeId`s |
| CSS tokenizer + parser | ✅ | — | Shorthands, `var()`, `@media`, `@layer`, `@supports`, `@container` (viewport-sized), `light-dark()`, `color-mix()`, modern units (`dvh`/`ch`/`turn`), typed `calc()`/`min()`/`max()`/`clamp()`, spec `url()` tokens, `@font-face` `unicode-range`, `mask-image` (also through `var()`) |
| Style cascade | ✅ | — | Specificity, inheritance, `display: contents`, HTML `dir="rtl"`, spec user-agent stylesheet, `::before`/`::after` (incl. `position: absolute`), `::placeholder` (`opacity`/`color`), `justify-self` / `place-self` |
| Shadow DOM + Web Components | ✅ | — | `attachShadow`, slots and the composed tree, scoped shadow CSS (`:host`, `::slotted`), custom elements. Lit-based sites (MDN) render |
| Layout: block, inline, flex, table, positioning | ✅ | — | Margin collapsing per CSS 2.1, CSS 2.1 §10.1 containing blocks, flex/grid `static_origin`, `line-clamp`, viewport `position: fixed`, meta viewport |
| Layout: CSS Grid | ✅ | — | Own Grid L1 engine ([`grid.rs`](crates/nirvana_layout/src/grid.rs)): `calc()`, `minmax()`, `repeat(auto-fit/auto-fill)`, `fr` tracks, named lines, `justify-self`/`place-self`, percentage row heights, baseline & content sizing (`taffy` removed) |
| Display list + painting order | ✅ | — | CSS 2.1 Appendix E stacking, per-line inline fragments, `opacity` on SVG/images |
| Rasterizing (anti-aliased fills, gradients) | | [`tiny-skia`](https://github.com/RazrFalcon/tiny-skia) | Pure-Rust port of a Skia subset; also draws `<canvas>` 2D bitmaps |
| SVG | ✅ | `tiny-skia` for drawing | Own parser and renderer: styles, gradients, clip paths, `<use>`, inline `display: inline`, percentage height `viewBox` scaling |
| Fonts | ✅ matching, own WOFF/WOFF2 | [`fontdue`](https://github.com/mooman219/fontdue), [`rustybuzz`](https://github.com/RazrFalcon/rustybuzz) | On-demand CJK/Arabic/Hebrew/Indic/Thai fallbacks, RTL BiDi shaping, `unicode-range` subset filtering, icon fonts prioritized |
| Images & Media | ✅ | — | Own decoders in [`codec`](crates/nirvana_gfx/src/codec): PNG (own DEFLATE), animated GIF/APNG/WebP, HDR AVIF, JPEG (progressive, CMYK), BMP, ICO + full Android Media3 player (`MP4`/`WebM`/`MKV`/`HLS`/`.m3u8`/`DASH`/`.mpd`/SmoothStreaming/`MSE`/`blob:`/`<audio>`, multi-`<source>` fallback, `Origin`/`Referer` retry, subtitles, speed/aspect/HD track picker) + `navigator.mediaCapabilities`. Lazy-image hydration, 2048px decode cap |
| GPU painting (opt-in) | ✅ | Vulkan driver | Own Vulkan bindings ([`nirvana_gpu`](crates/nirvana_gpu)) and own GLSL→SPIR-V compiler ([`nirvana_shader`](crates/nirvana_shader)); draws flat SDF display lists, backdrop blur, and offscreen compositing layers (nested group `opacity`, color-matrix filters, 3×3 transforms) within ±1–4 per channel (blur/drop-shadow filter, `clip-path`, and non-normal blend fallback to CPU). `NIRVANA_GPU=1` |
| JavaScript engine + DOM bindings | ✅ | — | Own pure-Rust engine [`priti12`](crates/priti12): ES2025 parser (incl. `Promise.try`, `Error.isError`, `RegExp.escape`), bytecode VM, Shapes + inline caches, mark-sweep GC, ASCII-bitmask RegExp (4.4× speedup on `09_regex`), WHATWG Streams (`ReadableStream`/`WritableStream`/`TransformStream` + `Response.body`), OS CSPRNG `crypto.getRandomValues` + `randomUUID()`, `blob:` URL resolution, `BigInt`, `TypedArray`, `Proxy`/Reflect (incl. `for..in` traps), ES modules, `Intl`, `error.stack`. Boa is no longer linked into the browser |
| Networking + TLS | HTTP/1.1, HTTP/2, WebSocket, Brotli ✅ | `rustls` (Android), OS TLS (Windows) | Own client, RFC 8305 Happy Eyeballs (IPv6/IPv4 race), RFC 6455 WebSocket, HPACK, inflate & Brotli; all HTTP methods, same-origin cookies, CSP & ad-block gating |
| Ad and tracker blocking | ✅ | — | Parses uBlock/AdBlock-style filter lists |
| Android app (Kotlin) | ✅ | AndroidX | Tabs, reader view, native `<video>` player, loading bar, find-in-page, themes |
| Test harness (vs Chrome) | ✅ | — | Talks to headless Chrome over the DevTools Protocol with its own WebSocket client |

15 of the 17 crates are compiled with `#![forbid(unsafe_code)]`. The exceptions are FFI only:
`nirvana_android`, the JNI bridge to Kotlin, where every exported function is wrapped in
`catch_unwind` so a Rust panic cannot crash the app, and `nirvana_gpu`, whose `unsafe` is
limited to calls into the Vulkan driver.

## Architecture

<p align="center"><img src="docs/assets/nirvana-architecture.svg" alt="Nirvana Browser Engine end-to-end architecture: Network and Security, Parse and DOM, Layout Fonts and priti12 JS, Paint Vulkan GPU and Android Media3." width="100%"/></p>

```mermaid
flowchart TB
    subgraph IN[" Input & Transport "]
        NET["nirvana_net + nirvana_core<br/>HTTP/1.1, HTTP/2 (HPACK), Brotli, TLS"]
        ADB["nirvana_adblock<br/>filter lists"]
    end
    subgraph PARSE[" Parse "]
        HTML["nirvana_html<br/>WHATWG parser"]
        DOM["nirvana_dom<br/>arena tree & Shadow DOM"]
        CSS["nirvana_css<br/>CSS parser & url()"]
    end
    subgraph RUN[" Compute & Codecs "]
        STYLE["nirvana_style<br/>cascade"]
        JS["nirvana_js + priti12<br/>DOM/Web APIs & own JS engine"]
        LAYOUT["nirvana_layout<br/>block, inline, flex, table, own grid"]
        FONT["nirvana_font<br/>own WOFF/WOFF2, subsets, shaping"]
    end
    subgraph OUT[" Output "]
        GFX["nirvana_gfx<br/>display list, SVG, own PNG/JPEG/WebP"]
        GPU["nirvana_gpu + nirvana_shader<br/>Vulkan SDF painter, own GLSL→SPIR-V"]
        APP["nirvana_android<br/>JNI + Kotlin app"]
    end
    NET --> HTML --> DOM
    ADB -. blocks .-> NET
    NET --> CSS --> STYLE
    DOM --> STYLE --> LAYOUT --> GFX --> APP
    GFX --> GPU --> APP
    JS <--> DOM
    FONT --> LAYOUT
    FONT --> GFX
    FONT --> GPU
    classDef box fill:#eef5ff,stroke:#84b9f3,color:#1f2937
    classDef out fill:#f3f0ff,stroke:#b6a8f2,color:#1f2937
    class NET,ADB,HTML,DOM,CSS,STYLE,JS,LAYOUT,FONT box
    class GFX,GPU,APP out
    style IN fill:#fbfdff,stroke:#d6e6fb
    style PARSE fill:#fbfdff,stroke:#d6e6fb
    style RUN fill:#fbfdff,stroke:#d6e6fb
    style OUT fill:#fbfdff,stroke:#d6e6fb
```

What happens when you open a page:

```mermaid
%%{init: {'theme':'base','themeVariables':{'actorBkg':'#eef5ff','actorBorder':'#84b9f3','actorTextColor':'#1f2937','noteBkgColor':'#f3f0ff','noteBorderColor':'#b6a8f2','activationBkgColor':'#eef5ff','sequenceNumberColor':'#ffffff','signalColor':'#5b6575','signalTextColor':'#5b6575'}}}%%
sequenceDiagram
    autonumber
    participant UI as Kotlin UI thread
    participant BG as Background workers
    participant E as Rust engine
    UI->>BG: open URL (UI is not blocked)
    BG->>E: fetch HTML over HTTP/2 + Brotli, parse into DOM
    par in parallel
        BG->>E: stylesheets (CSS)
        BG->>E: images (own PNG/JPEG/WebP/GIF)
        BG->>E: fonts (own WOFF/WOFF2) & CSP scripts
    end
    BG->>E: commit the prepared page
    E->>E: run priti12 JS, style, layout, CPU or Vulkan GPU paint
    E-->>UI: pixels copied into a shared buffer
    UI->>UI: draw to screen
```

## How close is it to Chrome?

The harness in [`crates/nirvana_harness`](crates/nirvana_harness) renders each site with
Nirvana and with headless Chrome (same 412×915 mobile viewport, same user agent), then compares
the two images in 8×8-pixel blocks. 100 means the screenshots are identical. Chrome is only the
yardstick; no Chrome code is used by the engine.

<p align="center"><img src="docs/assets/chart-fidelity.svg" alt="Bar chart of per-site visual match with Chrome across 27 scored sites. Overall 53.2 (blocks 74.3%, pixels 90.5%)." width="100%"/></p>

How to read this: a score in the 50s to 80s means the page structure, text and colours
largely line up. Scores under 25 mean a page that looks clearly different: wrong layout,
missing images, or content in the wrong place. Three sites (Ars Technica HTTP 405, Amazon.in HTTP 202, and
Stack Overflow HTTP 403) block non-browser HTTP requests outright and are not scored (the engine does not bypass WAFs or spoof Chrome).

<p align="center"><img src="docs/assets/chart-progress.svg" alt="Line chart of overall visual match per harness run, rising from 27.1 with the old parser across 23 milestones to 53.2 across 27 scored sites." width="100%"/></p>

Each fix is checked against fresh headless Chrome renders across **27 scored sites**
(overall **`53.2`**, **`74.3%` block parity**, **`90.5%` pixel parity**, **0 failed sites**, **3 WAF-blocked**):

- **RFC 8305 Happy Eyeballs & RFC 6455 WebSocket.** Concurrent IPv6/IPv4 racing in
  [`client.rs`](crates/nirvana_net/src/client.rs) (200 ms stagger) + TLS retry eliminated IPv4 CDN
  stalls (`github.com` `100.9s → 13.7s`, `theguardian.com` `4.1s`, `bbc.com/news` `4.4s`), and
  [`nirvana_net/src/ws.rs`](crates/nirvana_net/src/ws.rs) adds full RFC 6455 WebSocket support.
- **CSS Layout & Pseudo-Elements.** Added `::placeholder` (`opacity`/`color`), Grid
  `justify-self`/`place-self`, Grid percentage row heights + `<svg>` viewBox aspect scaling
  (`bbc.com/news` `21.7 → 34.8`, displaying the centered red NEWS logo), CSS 2.1 §10.1
  containing blocks + Flex/Grid `static_origin`, `position: absolute` on `::before`/`::after`,
  and `inline-block` whitespace trimming (`html.duckduckgo.com` `v` chevrons single-line).
- **JS Engine, Streams, MSE & Codecs.** Added WHATWG Streams (`ReadableStream`/`WritableStream`/`TransformStream`,
  `Response.body`), OS-seeded CSPRNG `crypto.getRandomValues` / `randomUUID()`, `blob:` URL
  execution (`import()`, `<script>`, `<link>`, `fetch()`), Proxy `for..in` prototype traps
  (`rfc-editor.org` Nuxt hydration), `window.onload` & `document.onreadystatechange` property
  dispatch, ES2025 `Promise.try`/`Error.isError`/`RegExp.escape`, RegExp ASCII bitmask
  optimization (`09_regex.js` **4.4× faster**, `182.8 ms → 41.4 ms`), plus animated GIF/APNG/WebP,
  HDR AVIF, and `MediaSource`/`SourceBuffer` MSE playback.
- **Live DOM Collections, Shared HTTP Cache & CSS Layout Fixes.** Added live version-cached
  `Proxy`-backed `NodeList`/`HTMLCollection` (`childNodes`, `children`, `getElementsByTagName/ClassName`,
  plus `Proxy instanceof` in `priti12`), re-entrant `terminating` budget propagation across host calls,
  shared public `ResourceCache` on same-origin `fetch`/XHR GETs, `appearance: none` `<select>` UA arrow
  omission (`duckduckgo.com` `32.9 → 51.6`), flex-column `position: absolute` static center (`flipkart.com`),
  and CSS Flexbox §4.5 intrinsic `min-width: auto` calculation (`en.m.wikipedia.org` search + user icons).
- **Vulkan GPU Offscreen Compositing Layers, Video/Media Upgrade & SVG/CSS/Layout Parity.** Implemented Vulkan offscreen `LayerTarget` passes (`PushLayer`/`PopLayer`) in [`nirvana_gpu`](crates/nirvana_gpu) and `paint.frag` (`8/8` `gpu_vs_cpu` parity tests, `https://go.dev` renders on Intel Iris Xe Vulkan GPU in **`1.67 ms`** vs `3.22 ms` CPU, `716` instances, `16` draws, `diff max=2, >8:0`). Resolved CSS custom-property `stop-color` `var(..., fallback)` in SVG gradients ([`svg.rs`](crates/nirvana_gfx/src/svg.rs) / [`compute.rs`](crates/nirvana_style/src/compute.rs)), fixing dark gradient fills (`github.com` **`16.2 → 59.0`**, `blocks 84.7%`; `bbc.com/news` **`18.8 → 57.1`**). Upgraded the Android Media3 player & `media_prelude.js` for universal video playback (H.264/HEVC/VP9/AV1/Opus/HLS/DASH/SmoothStreaming/MKV/MSE/`blob:`/`<audio>`, custom overlay tap detection, multi-`<source>` & no-referer 403 fallback, MSE seek sync, speed/aspect/HD track picker, immersive fullscreen, `navigator.mediaCapabilities`). Fixed CSS `@import` semicolons inside quoted URLs (`vuejs.org`), `background-clip: text` + `-webkit-text-fill-color`, CSS 2.1 §9.7 `position: absolute`/`float` blockification (`git-scm.com` `48.1`), `<button>` empty block `::before` sizing (MDN `≡`), out-of-flow inline children (`rfc-editor.org` `46.1`, `blocks 70.2%`), `min-width: fit-content`, `<center> table` alignment (`news.ycombinator.com` `57.2`), and `Response.body` lazy `pull()`.
- **Honest caveats:** `theguardian.com` (`9.0`) serves a third-party cookie CMP overlay; `old.reddit.com` (`22.2`, `blocks 83.4%`) awaits Reddit's async Lit custom-element hydration; and dynamic e-commerce/archive layouts (`archive.org` `27.6`, `flipkart.com` `41.4`) still trail full Chrome layout fidelity.

## priti12: the engine's own JavaScript engine

[`crates/priti12`](crates/priti12) is a JavaScript engine written for Nirvana in safe Rust
(`#![forbid(unsafe_code)]`): parser, bytecode compiler, a stack-based bytecode VM with
hidden-class Shapes and inline caches, a mark-sweep garbage collector, and the standard
library (part of it in a small JavaScript prelude). Since this release every page script
runs on it; [Boa](https://github.com/boa-dev/boa), which the engine started on, is no longer
linked into the browser (`cargo tree -e normal` has no `boa_*` crate). Boa stays only as a
dev-dependency so the benchmarks below can keep measuring against it.

<p align="center"><img src="docs/assets/chart-js-engine.svg" alt="Bar chart: priti12 speed compared with Boa on 21 workloads, geometric mean 4.63x. Fastest: string build 43.04x, string ops 22.32x, sort 14.47x, JSON 11.33x, regex 10.48x, array HOF 9.58x, sieve 6.13x, typed array 6.07x." width="100%"/></p>

The same 22 workloads also run on V8 (Node 26), with and without its JIT. This is the
honest picture: `priti12` is **4.63× faster than Boa** (geometric mean over 21 workloads),
while V8's interpreter alone (`--jitless`) is **2.49× faster** (`0.40×` V8 jitless, up from `0.10×`),
and full V8 with its JIT is **7.61× faster** (`0.13×` full V8 on 21 workloads). `priti12`
**beats full V8 (with JIT)** on `10_sort` (`72.9 ms` vs `80.0 ms` V8 JIT / `122.2 ms` V8 `--jitless` / `1,054.6 ms` Boa)
and `16_try_catch` (`59.5 ms` vs `63.3 ms` V8 JIT / `68.9 ms` V8 `--jitless`), and **beats V8 `--jitless`** on
`05_string_build` (`26.4 ms` vs `29.8 ms`) while matching its heels on `13_typed_array` (`39.3 ms` vs `35.7 ms`).
Every workload returns the exact same answer (`22/22`) on `priti12` and V8; Boa fails `16_try_catch`
(stack limit) and gets `17_destructuring` wrong. Full table:
[`bench/RESULTS.md`](bench/RESULTS.md) (`cargo run --release -p nirvana_js --example bench_engines`).

| | Boa | **priti12** | V8 `--jitless` | V8 (JIT) |
| :--- | ---: | ---: | ---: | ---: |
| Speed vs priti12 (geometric mean, 21 workloads) | 0.22× | **1×** (`4.63×` Boa) | 2.49× | 7.61× |
| `05_string_build` (200k `s +=`) | 1,136.4 ms | **26.4 ms** | 29.8 ms | 22.7 ms |
| `04_array_hof` (`map` + `filter` + `reduce`) | 782.7 ms | **81.7 ms** | 42.9 ms | 22.8 ms |
| `10_sort` (numeric comparator) | 1,054.6 ms | **72.9 ms** | 122.2 ms | 80.0 ms |
| `08_json` (`JSON.parse` / `stringify`) | 707.9 ms | **62.5 ms** | 13.8 ms | 12.6 ms |
| `15_string_ops` | 542.4 ms | **24.3 ms** | 11.8 ms | 12.1 ms |
| `16_try_catch` (200k try/finally, 20k throws) | fails | **59.5 ms** | 68.9 ms | 63.3 ms |
| `09_regex` | 395.2 ms | **37.7 ms** | 8.6 ms | 3.5 ms |
| `20_sieve` (prime sieve) | 1,045.7 ms | **170.6 ms** | 115.5 ms | 11.1 ms |
| `22_bigint` | 0.9 ms | **1.0 ms** | 0.3 ms | 0.4 ms |

<p align="center"><img src="docs/assets/chart-js-dom.svg" alt="Bar chart: DOM scripts through the same nirvana_js bindings, priti12 build versus Boa build. priti12 is faster on all 7: realm startup 2.0x, create/append 2.9x, querySelectorAll 3.4x, events 2.7x." width="100%"/></p>

Real pages mostly spend their time in DOM calls, not arithmetic, so the DOM benchmark
([`dom_bench.rs`](crates/nirvana_js/examples/dom_bench.rs)) runs the same scripts through the
same `nirvana_js` bindings on the last Boa build and on priti12: priti12 is faster on all
seven, from 1.4× (`style` writes) to 3.4× (`querySelectorAll`), and a fresh page realm with
the whole DOM API starts in 23 ms instead of 46 ms.

What was recently upgraded in `priti12` and `nirvana_js`:

- **Stackless Pure-Leaf VM, ASCII/JSON Shape Interning & Superinstructions.** Added compile-time leaf frame bounds (`leaf_max_arg`/`leaf_max_stack`) in [`bytecode.rs`](crates/priti12/src/bytecode.rs) + stackless `Copy`-only `f64` fast evaluator (`eval_pure_leaf_num`), stateless chunked dense-array HOF loops (`04_array_hof` `270.0 → 81.7 ms`, **3.31× faster**), ASCII byte fast paths in string ops (`15_string_ops` `52.5 → 24.3 ms`), single-char `ascii_chars` + `FxHashMap` shape-cursor `JsonParser` + `transition_data_shape`/`alloc_object_from_slice_drain`, bottom-tested loops with fused superinstructions (`20_sieve` `170.6 ms`), and numeric sort fast-path (`10_sort` `72.9 ms`, beating V8 JIT `80.0 ms`); geomean reached **`4.63×` Boa** (**`0.40×` V8 `--jitless`**, `22/22` V8 agree).
- **Browser Web APIs (`nirvana_js` + `nirvana_net`).** WHATWG Streams (`ReadableStream`, `WritableStream`, `TransformStream`, `TextEncoderStream`, `TextDecoderStream`, `ReadableStream.from`, `Response.body`), same-origin `iframe.contentDocument`/`contentWindow`/`srcdoc`, `PerformanceEntry`/`PerformanceMark`/`PerformanceMeasure` + virtual `performance.now()`/`rAF` monotonic clock, OS-seeded CSPRNG `crypto.getRandomValues` + RFC 4122 `randomUUID()`, in-memory `blob:` URL resolution (`fetch`, ES `import()`, `<script>`, `<link>`), RFC 6455 WebSocket, `MediaSource`/`SourceBuffer` MSE playback, and `window.onload`/`document.onreadystatechange` property dispatch.
- **ECMAScript semantics & baseline harness.** Block-scope & top-level declaration early errors (`block-scope` 100%), direct `eval` & `EvalDeclarationInstantiation`, `async function*` & `yield*` delegation, Resizable `ArrayBuffer`, `Intl` (en-US), `Object.groupBy`, `Set` & iterator helpers, `WeakRef`, and CSSOM `<style>` support.

Conformance (previously measured on full [test262](https://github.com/tc39/test262), `cargo run --release -p priti12 --example test262 -- <test262>/test/language`):
**21,898 / 23,832 language tests (91.9%)** and **14,293 / 23,897 built-ins tests (59.8%, or 72.5% excluding `Temporal`)**,
with **0 panics/crashes** across **47,729** tests. Known gaps: `$262.createRealm`, `Temporal`, `SharedArrayBuffer`/`Atomics`, and no JIT yet.

## Visual proofs: Android device, Nirvana CPU, Vulkan GPU & Chrome

Real screenshots captured both on physical ARM64 Android hardware (`I2217`, installed `app-debug.apk`) and via `nirvana-harness` at `412×915` (mobile viewport) on 2026-12-10 using our own HTTP/2 + Happy Eyeballs + Brotli + WOFF/WOFF2 + PNG/JPEG/WebP stack and `priti12`:

### Real Android device (`app-debug.apk`, ARM64 `I2217`)

| Nirvana Browser Home | `m.youtube.com` on Phone | `kubernetes.io` on Phone |
| :---: | :---: | :---: |
| <img src="docs/assets/proofs/android-home.png" width="230" alt="Nirvana Browser Android app home screen on phone"/> | <img src="docs/assets/proofs/android-youtube.png" width="230" alt="YouTube mobile loaded in Nirvana Browser Android app"/> | <img src="docs/assets/proofs/android-k8s.png" width="230" alt="kubernetes.io rendered dark theme in Nirvana Browser Android app"/> |

### Own Vulkan GPU (`nirvana_gpu` + `nirvana_shader`) vs CPU vs Chrome (`go.dev` · `70.5`)

| Nirvana CPU (`tiny-skia`, `3.22 ms`) | Nirvana Vulkan GPU (`own GLSL→SPIR-V`, `1.67 ms`) | Headless Chrome (Reference) |
| :---: | :---: | :---: |
| <img src="docs/assets/proofs/godev-nirvana.png" width="230" alt="go.dev rendered by Nirvana CPU"/> | <img src="docs/assets/proofs/godev-gpu.png" width="230" alt="go.dev rendered by Nirvana own Vulkan GPU"/> | <img src="docs/assets/proofs/godev-chrome.png" width="230" alt="go.dev rendered by Chrome"/> |

### Site-by-site parity (`nirvana-harness`)

| Site & Score | Nirvana Engine (Pure Rust) | Headless Chrome (Reference) |
| :--- | :---: | :---: |
| **example.com**<br/>`99.6` (`blocks 99.9`, `pixels 97.4`)<br/>Exact typographic & card alignment | <img src="docs/assets/proofs/example-nirvana.png" width="240" alt="example.com rendered by Nirvana"/> | <img src="docs/assets/proofs/example-chrome.png" width="240" alt="example.com rendered by Chrome"/> |
| **lite.cnn.com**<br/>`84.6` (`blocks 92.3`, `pixels 90.8`)<br/>Clean live news typography & list parity | <img src="docs/assets/proofs/litecnn-nirvana.png" width="240" alt="lite.cnn.com rendered by Nirvana"/> | <img src="docs/assets/proofs/litecnn-chrome.png" width="240" alt="lite.cnn.com rendered by Chrome"/> |
| **YouTube**<br/>`82.0` (`blocks 98.2`, `pixels 98.8`)<br/>Own WOFF2 font decode + SVG icons + bottom nav | <img src="docs/assets/proofs/youtube-nirvana.png" width="240" alt="YouTube rendered by Nirvana"/> | <img src="docs/assets/proofs/youtube-chrome.png" width="240" alt="YouTube rendered by Chrome"/> |
| **The Rust Book**<br/>`74.9` (`blocks 89.6`, `pixels 93.8`)<br/>Per-line inline `<code>`, flex-wrap `flex: 1`, SVG menu icons | <img src="docs/assets/proofs/rustbook-nirvana.png" width="240" alt="Rust Book rendered by Nirvana"/> | <img src="docs/assets/proofs/rustbook-chrome.png" width="240" alt="Rust Book rendered by Chrome"/> |
| **SQLite**<br/>`66.6` (`blocks 85.0`, `pixels 93.1`)<br/>SVG feather logo, nav bar & link tree | <img src="docs/assets/proofs/sqlite-nirvana.png" width="240" alt="sqlite.org rendered by Nirvana"/> | <img src="docs/assets/proofs/sqlite-chrome.png" width="240" alt="sqlite.org rendered by Chrome"/> |
| **Kubernetes**<br/>`60.6` (`blocks 77.0`, `pixels 92.4`)<br/>Hero backdrop, SVG cluster diagram & CTA layout | <img src="docs/assets/proofs/kubernetes-nirvana.png" width="240" alt="kubernetes.io rendered by Nirvana"/> | <img src="docs/assets/proofs/kubernetes-chrome.png" width="240" alt="kubernetes.io rendered by Chrome"/> |
| **GNU**<br/>`60.0` (`blocks 74.4`, `pixels 91.0`)<br/>Multi-column floats, tables & classic web layout | <img src="docs/assets/proofs/gnu-nirvana.png" width="240" alt="gnu.org rendered by Nirvana"/> | <img src="docs/assets/proofs/gnu-chrome.png" width="240" alt="gnu.org rendered by Chrome"/> |
| **GitHub**<br/>`59.0` (`blocks 84.7`, `pixels 90.8`, `0 JS errors`)<br/>React + GSAP `<react-app>`, resolved SVG `stop-color` `var()`, Mona art | <img src="docs/assets/proofs/github-nirvana.png" width="240" alt="GitHub rendered by Nirvana with React and GSAP"/> | <img src="docs/assets/proofs/github-chrome.png" width="240" alt="GitHub rendered by Chrome"/> |
| **Hacker News**<br/>`57.2` (`blocks 67.9`, `pixels 88.6`)<br/>`<center> table` vote triangles, header bar & threads | <img src="docs/assets/proofs/hn-nirvana.png" width="240" alt="news.ycombinator.com rendered by Nirvana"/> | <img src="docs/assets/proofs/hn-chrome.png" width="240" alt="news.ycombinator.com rendered by Chrome"/> |
| **BBC News**<br/>`57.1` (`blocks 74.2`, `pixels 91.4`)<br/>Grid percentage row SVG wordmark (`NEWS`), `min-width: fit-content`, own JPEG/WebP photos | <img src="docs/assets/proofs/bbc-nirvana.png" width="240" alt="BBC News rendered by Nirvana"/> | <img src="docs/assets/proofs/bbc-chrome.png" width="240" alt="BBC News rendered by Chrome"/> |
| **Hindi Wikipedia**<br/>`54.8` (`blocks 68.6`, `pixels 91.3`)<br/>`rustybuzz` Devanagari conjunct shaping + wrapped hero card | <img src="docs/assets/proofs/hiwiki-nirvana.png" width="240" alt="hi.wikipedia.org rendered by Nirvana"/> | <img src="docs/assets/proofs/hiwiki-chrome.png" width="240" alt="hi.wikipedia.org rendered by Chrome"/> |
| **Git SCM**<br/>`48.1` (`blocks 79.3`, `pixels 93.7`)<br/>CSS 2.1 §9.7 absolute/float blockification & hero card | <img src="docs/assets/proofs/gitscm-nirvana.png" width="240" alt="git-scm.com rendered by Nirvana"/> | <img src="docs/assets/proofs/gitscm-chrome.png" width="240" alt="git-scm.com rendered by Chrome"/> |
| **MDN Web Docs**<br/>`48.0` (`blocks 65.6`, `pixels 82.9`)<br/>Lit Web Components, Shadow DOM `<slot>`s, scoped `:host` / `::slotted`, empty `::before` `≡` menu | <img src="docs/assets/proofs/mdn-nirvana.png" width="240" alt="MDN rendered by Nirvana with Shadow DOM"/> | <img src="docs/assets/proofs/mdn-chrome.png" width="240" alt="MDN rendered by Chrome"/> |
| **rfc-editor.org**<br/>`46.1` (`blocks 70.2`, `pixels 88.8`)<br/>`Response.body` lazy stream, `unicode-range` subsets, single-line RFC headings | <img src="docs/assets/proofs/rfc-nirvana.png" width="240" alt="rfc-editor.org rendered by Nirvana with priti12"/> | <img src="docs/assets/proofs/rfc-chrome.png" width="240" alt="rfc-editor.org rendered by Chrome"/> |
| **DuckDuckGo HTML**<br/>`45.6` (`blocks 69.7`, `pixels 90.8`)<br/>`appearance: none` `<select>` parity + clean result layout | <img src="docs/assets/proofs/ddg-nirvana.png" width="240" alt="DuckDuckGo rendered by Nirvana"/> | <img src="docs/assets/proofs/ddg-chrome.png" width="240" alt="DuckDuckGo rendered by Chrome"/> |
| **Wikipedia (Mobile)**<br/>`43.4` (`blocks 64.0`, `pixels 90.5`)<br/>CSS Flexbox §4.5 `min-width: auto` search & user menu header | <img src="docs/assets/proofs/wikipedia-nirvana.png" width="240" alt="Wikipedia Mobile rendered by Nirvana"/> | <img src="docs/assets/proofs/wikipedia-chrome.png" width="240" alt="Wikipedia Mobile rendered by Chrome"/> |
| **Flipkart**<br/>`41.4` (`blocks 58.5`, `pixels 84.2`)<br/>HTTP/2 + Brotli + flex-column `static_origin` + own WebP/JPEG/PNG product cards | <img src="docs/assets/proofs/flipkart-nirvana.png" width="240" alt="Flipkart rendered by Nirvana"/> | <img src="docs/assets/proofs/flipkart-chrome.png" width="240" alt="Flipkart rendered by Chrome"/> |
| **W3Schools HTML5 Video**<br/>`0 JS errors`<br/>Fixed viewport CB (no header overlap), share icons, syntax highlighting | <img src="docs/assets/proofs/w3schools-nirvana.png" width="240" alt="W3Schools rendered by Nirvana"/> | *(live mobile render)* |

## Codebase

<p align="center"><img src="docs/assets/chart-code.svg" alt="Bar chart of lines of source per crate. 118,092 lines of source in total (tests excluded)." width="100%"/></p>

**118,092 lines of source code** (`110,044` lines across **17 Rust crates** — including Rust, GLSL shaders, and embedded JavaScript preludes — plus `8,048` lines of Android Kotlin in `android/app/src/main`), excluding unit/integration test files, XML layouts, and generated artifacts.

```
crates/
  priti12           own pure-Rust JS engine (parser, bytecode VM, Shapes/ICs, GC, ES modules, Intl)
  nirvana_gfx       display list, CPU painting, SVG, own PNG/JPEG/WebP/GIF/BMP/ICO codecs
  nirvana_gpu       own Vulkan bindings & instanced SDF GPU painter (NIRVANA_GPU=1)
  nirvana_shader    own GLSL 4.50 subset -> SPIR-V 1.0 bytecode compiler
  nirvana_js        DOM, Web APIs and host bindings on priti12
  nirvana_android   engine API + JNI bridge for the Android app
  nirvana_html      HTML5 tokenizer and tree builder
  nirvana_layout    block, inline, flex, table, positioning, own CSS Grid
  nirvana_css       CSS tokenizer, parser, calc()
  nirvana_style     cascade and computed styles
  nirvana_net       own HTTP/1.1 + HTTP/2 (HPACK), cookies, CSP, same-origin checks
  nirvana_font      own WOFF/WOFF2 decoder, font matching, fallback, text runs
  nirvana_core      geometry, colour, own RFC 7932 Brotli & DEFLATE inflate decoders
  nirvana_harness   Chrome CDP visual parity + GPU-vs-CPU comparison harness
  nirvana_adblock   filter-list ad and tracker blocking
  nirvana_dom       arena DOM tree & Shadow DOM
  nirvana_url       URL parsing
android/            Kotlin browser app
docs/               design notes: rendering, sandboxing, plans
harness/            site list for the comparison harness
```

## Building

**Requirements:** Rust stable (2024 edition). For Android: Android SDK 35, NDK r25 or newer,
Gradle 8.9, and `rustup target add aarch64-linux-android`.

```bash
# Engine and all tests
cargo test --workspace --no-fail-fast

# Android native library (arm64), then the APK
./scripts/build_android.ps1          # Windows (or ./scripts/build_android.sh)
cd android && gradle assembleDebug

# Visual comparison against Chrome (needs Chrome or Edge installed)
cargo build --release -p nirvana_harness
./target/release/nirvana-harness run --label "my-change"
# Compare own Vulkan GPU vs CPU on a single page:
NIRVANA_GPU_COMPARE=1 ./target/release/nirvana-harness shot https://go.dev gpu.png 412 915
# then open harness/out/report.html
```

## Testing

| Suite | Result |
| :--- | :--- |
| `cargo test --release --workspace --no-fail-fast` | **714 passed, 0 failed** (145 test suites, 2 ignored live-network tests) |
| `./gradlew :app:compileDebugKotlin :app:testDebugUnitTest :app:assembleDebug --no-daemon` | **BUILD SUCCESSFUL** (`arm64-v8a` `libnirvana_engine.so` + `app-debug.apk`) |
| test262 language (`priti12`) | **21,898 / 23,832 (91.9%)**, 0 panics |
| test262 built-ins (`priti12`) | **14,293 / 23,897 (59.8%)** (**72.5%** excl. `Temporal`), 0 panics |
| html5lib tokenizer | **7,028 / 7,028** (4 skipped: tests for invalid lone surrogates, which Rust strings cannot hold) |
| html5lib tree construction | **1,673 / 1,673** |
| Own Vulkan GPU + GLSL→SPIR-V (`nirvana_gpu` / `nirvana_shader`) | **Passing** (`spirv-val` + CPU pixel parity within `±2–4` per channel) |
| Own codecs (`PNG/JPEG/WebP/GIF/BMP/ICO`, `Brotli`, `WOFF/WOFF2`) | **Bit-exact / byte-exact** vs reference oracle dev-deps across fixtures |
| Android unit tests (`:app:testDebugUnitTest`) | **Passing** (`BrowserModelsTest`, `BrowserThemeTest`, `SearchTextTest`) |
| Live 100-site load test (`top_100_sites_test`, ignored by default) | Checks that 100 real sites load and render **without crashing**. It does not measure how correct they look; the Chrome harness above does that. |

## Roadmap

```mermaid
flowchart LR
    A["✅ Done<br/>Own HTTP/1.1+HTTP/2, Brotli & WOFF/WOFF2<br/>Own PNG/JPEG/WebP/GIF/BMP/ICO codecs<br/>Own Vulkan GPU + GLSL→SPIR-V compiler<br/>Own CSS Grid & priti12 JS (91.9% lang)"]
    B["🔨 Now<br/>Table/float parity (gnu/bbc/archive)<br/>test262 createRealm & remaining built-ins<br/>Declarative shadow DOM"]
    C["⏭️ Next<br/>Make Vulkan GPU default on capable devices<br/>Faster BigInt & loop superinstructions<br/>WebGPU/offscreen canvas"]
    D["🔭 Later<br/>Baseline JIT for priti12<br/>Own rasterizer fallback<br/>Multi-process sandbox"]
    A --> B --> C --> D
    style A fill:#e8f8ef,stroke:#7fd1a0,color:#1f2937
    style B fill:#eef5ff,stroke:#84b9f3,color:#1f2937
    style C fill:#f3f0ff,stroke:#b6a8f2,color:#1f2937
    style D fill:#fff6ec,stroke:#f3c38f,color:#1f2937
```

The long-term goal is to keep replacing third-party crates with verified engine code, using
Chrome-match and bit-exact oracle tests as the regression guard. `tiny-skia` (CPU fallback),
`fontdue` / `rustybuzz` (glyph raster/shaping), TLS (`rustls` / SChannel), and Unicode tables
remain. See [`docs/NEXT_STEPS.md`](docs/NEXT_STEPS.md) for the detailed plan.

## Contributing and security

- Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request. The license below
  affects your rights in what you contribute.
- Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md), not in a
  public issue.
- A site that renders wrong is the most useful bug report: use the
  [site compatibility template](.github/ISSUE_TEMPLATE/site_compat.yml).

## License

**Source-available, not open source.** You may read the code, build it, and run it
privately to study or evaluate it. You may not redistribute it, ship it in another product,
or use it commercially without written permission. Forking on GitHub is possible because
GitHub's Terms of Service allow it for public repositories, but a fork carries no extra
rights. The full terms are in [LICENSE](LICENSE); third-party libraries keep their own
licenses, listed in [NOTICE](NOTICE).

## Author

Built by **Aryan**. Progress updates and a plain-words explanation of how the engine works
are on the project website, **[web.arivna.com](https://web.arivna.com)**.

[![GitHub](https://img.shields.io/badge/GitHub-viroaryan-181717?style=for-the-badge&logo=github)](https://github.com/viroaryan)
[![Instagram](https://img.shields.io/badge/Instagram-viro.coder.aryan-E4405F?style=for-the-badge&logo=instagram&logoColor=white)](https://www.instagram.com/viro.coder.aryan/)

If you find this interesting, a ⭐ helps other people find it.
