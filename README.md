<div align="center">

<img src="docs/assets/nirvana-hero.svg" alt="Nirvana Browser Engine: a web engine written from scratch in Rust" width="100%"/>

<br/>

[![Rust 2024](https://img.shields.io/badge/Rust-2024_edition-b7410e?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
[![Tests](https://img.shields.io/badge/tests-562_passing-2f855a?style=flat-square)](#testing)
[![html5lib](https://img.shields.io/badge/html5lib-8%2C701%2F8%2C701-2f855a?style=flat-square)](#what-is-actually-ours)
[![Chrome match](https://img.shields.io/badge/visual_match_vs_Chrome-47.2%2F100-c05621?style=flat-square)](#how-close-is-it-to-chrome)
[![Download APK](https://img.shields.io/badge/Android_APK-arm64--v8a-3b5bdb?style=flat-square&logo=android&logoColor=white)](https://github.com/viroaryan/browserengine/releases/latest)
[![JS engine](https://img.shields.io/badge/JS_engine-priti12_(own)-7c3aed?style=flat-square)](#priti12-the-engines-own-javascript-engine)
[![test262](https://img.shields.io/badge/test262-language_91.9%25_·_built--ins_59.8%25-7c3aed?style=flat-square)](#testing)
[![License](https://img.shields.io/badge/license-source--available-6b7280?style=flat-square)](LICENSE)
[![Instagram](https://img.shields.io/badge/@viro.coder.aryan-E4405F?style=flat-square&logo=instagram&logoColor=white)](https://www.instagram.com/viro.coder.aryan/)
[![Website](https://img.shields.io/badge/website-web.arivna.com-2f6fd0?style=flat-square)](https://web.arivna.com)

**[Website](https://web.arivna.com)** · **[Download APK](https://github.com/viroaryan/browserengine/releases/latest)** · **[Status](#status-in-one-paragraph)** · **[JS engine](#priti12-the-engines-own-javascript-engine)** · **[Visual proofs](#visual-proofs-nirvana-vs-chrome)** · **[What's ours](#what-is-actually-ours)** · **[Architecture](#architecture)** · **[Chrome comparison](#how-close-is-it-to-chrome)** · **[Build](#building)** · **[Roadmap](#roadmap)** · **[License](#license)**

</div>

---

## Status in one paragraph

Nirvana is a browser engine I am writing from the ground up: it parses HTML, builds a DOM,
runs the CSS cascade, lays out boxes, paints pixels and runs JavaScript with its own code,
and it ships inside an Android browser app. It is **not** a wrapper around Android WebView,
Chromium, WebKit or Gecko, and it does not borrow a JavaScript engine either: every page
script runs on **[`priti12`](#priti12-the-engines-own-javascript-engine)**, the engine's own
JavaScript engine. It is also **not** ready to replace your browser: measured against Chrome
on 26 real sites, pages currently match **47.2 out of 100** on average (up from **27.1** with
the old parser). Well-structured and responsive pages (example.com `97.2`, Go.dev `76.6`,
The Rust Book `75.0`, Bing `69.7`, YouTube `69.4`, Kubernetes `62.8`, Python.org `58.0`,
Rust `57.9`, MDN `57.7`, info.cern.ch `52.0`, SQLite `51.5`, HN `51.1`, GitHub `50.7`) look
close to Chrome; old-style pages with heavy tables or slow SPA hydration (Flipkart, GNU,
BBC, Archive, old Reddit) are the weakest. Everything below is measured in this repository,
and the numbers are what they are.

## What is actually ours

A browser is many subsystems. Some are written here from scratch; for others the engine uses
well-known Rust libraries, the same way Firefox uses outside libraries for fonts and images.
This table is the honest split.

| Layer | Written here | Library used | Notes |
| :--- | :---: | :--- | :--- |
| HTML tokenizer + tree builder | ✅ | — | Passes **all 7,028** html5lib tokenizer tests and **all 1,673** tree-construction tests |
| DOM | ✅ | — | Arena tree with typed `NodeId`s |
| CSS tokenizer + parser | ✅ | — | Shorthands, `var()`, `@media`, `@layer`, `@supports`, `@container` (viewport-sized), `light-dark()`, `color-mix()`, modern units (`dvh`/`ch`/`turn`), typed `calc()`/`min()`/`max()`/`clamp()`, spec `url()` tokens, `@font-face` `unicode-range`, `mask-image` (also through `var()`) |
| Style cascade | ✅ | — | Specificity, inheritance, `display: contents`, HTML `dir="rtl"`, spec user-agent stylesheet, `::before`/`::after` (including empty `content: ""` boxes) |
| Shadow DOM + Web Components | ✅ | — | `attachShadow`, slots and the composed tree, scoped shadow CSS (`:host`, `::slotted`), custom elements. Lit-based sites (MDN) render |
| Layout: block, inline, flex, table, positioning | ✅ | — | Margin collapsing per CSS 2.1, anonymous table rows, `line-clamp`, viewport `position: fixed`, meta viewport |
| Layout: CSS Grid | ✅ | — | Own Grid L1 engine ([`grid.rs`](crates/nirvana_layout/src/grid.rs)): `calc()`, `minmax()`, `repeat(auto-fit/auto-fill)`, `fr` tracks, named lines, baseline & content sizing (`taffy` removed) |
| Display list + painting order | ✅ | — | CSS 2.1 Appendix E stacking, per-line inline fragments, `opacity` on SVG/images |
| Rasterizing (anti-aliased fills, gradients) | | [`tiny-skia`](https://github.com/RazrFalcon/tiny-skia) | Pure-Rust port of a Skia subset; also draws `<canvas>` 2D bitmaps |
| SVG | ✅ | `tiny-skia` for drawing | Own parser and renderer: styles, gradients, clip paths, `<use>`, inline `display: inline` |
| Fonts | ✅ matching, own WOFF/WOFF2 | [`fontdue`](https://github.com/mooman219/fontdue), [`rustybuzz`](https://github.com/RazrFalcon/rustybuzz) | On-demand CJK/Arabic/Hebrew/Indic/Thai fallbacks, RTL BiDi shaping, `unicode-range` subset filtering, icon fonts prioritized |
| Images (PNG/JPEG/WebP/GIF/BMP/ICO) | ✅ | — | Own decoders in [`codec`](crates/nirvana_gfx/src/codec): PNG (own DEFLATE), GIF, JPEG (progressive, CMYK), WebP lossy + lossless + alpha, BMP, ICO. Lazy-image hydration, 2048px decode cap |
| GPU painting (opt-in) | ✅ | Vulkan driver | Own Vulkan bindings ([`nirvana_gpu`](crates/nirvana_gpu)) and own GLSL→SPIR-V compiler ([`nirvana_shader`](crates/nirvana_shader)); draws the same display list as the CPU painter, within ±4 per channel. `NIRVANA_GPU=1` |
| JavaScript engine + DOM bindings | ✅ | — | Own pure-Rust engine [`priti12`](crates/priti12): ES2025 parser, bytecode VM, Shapes + inline caches, mark-sweep GC, RegExp, BigInt, TypedArrays, Resizable `ArrayBuffer`, `Proxy`/Reflect, async generators, direct `eval`, ES modules, `Intl` (en-US), `error.stack`. **2.96× Boa's speed** (geomean, 21 workloads). test262: **91.9%** language, **59.8%** built-ins (**72.5%** excl. `Temporal`), **0 crashes/panics**. Boa is no longer linked into the browser |
| Networking + TLS | HTTP/1.1, HTTP/2, gzip, Brotli ✅ | `rustls` (Android), OS TLS (Windows) | Own client, HPACK, inflate and Brotli; all HTTP methods, same-origin cookies, CSP & ad-block gating |
| Ad and tracker blocking | ✅ | — | Parses uBlock/AdBlock-style filter lists |
| Android app (Kotlin) | ✅ | AndroidX | Tabs, reader view, native `<video>` player, loading bar, find-in-page, themes |
| Test harness (vs Chrome) | ✅ | — | Talks to headless Chrome over the DevTools Protocol with its own WebSocket client |

15 of the 17 crates are compiled with `#![forbid(unsafe_code)]`. The exceptions are FFI only:
`nirvana_android`, the JNI bridge to Kotlin, where every exported function is wrapped in
`catch_unwind` so a Rust panic cannot crash the app, and `nirvana_gpu`, whose `unsafe` is
limited to calls into the Vulkan driver.

## Architecture

```mermaid
flowchart TB
    subgraph IN[" Input "]
        NET["nirvana_net<br/>HTTP, cookies, CSP"]
        ADB["nirvana_adblock<br/>filter lists"]
    end
    subgraph PARSE[" Parse "]
        HTML["nirvana_html<br/>WHATWG parser"]
        DOM["nirvana_dom<br/>arena tree"]
        CSS["nirvana_css<br/>CSS parser"]
    end
    subgraph RUN[" Compute "]
        STYLE["nirvana_style<br/>cascade"]
        JS["nirvana_js + priti12<br/>DOM/Web APIs & own JS engine"]
        LAYOUT["nirvana_layout<br/>block, inline, flex, table, grid"]
        FONT["nirvana_font<br/>matching, shaping"]
    end
    subgraph OUT[" Output "]
        GFX["nirvana_gfx<br/>display list, SVG, images"]
        APP["nirvana_android<br/>JNI + Kotlin app"]
    end
    NET --> HTML --> DOM
    ADB -. blocks .-> NET
    NET --> CSS --> STYLE
    DOM --> STYLE --> LAYOUT --> GFX --> APP
    JS <--> DOM
    FONT --> LAYOUT
    FONT --> GFX
    classDef box fill:#eef5ff,stroke:#84b9f3,color:#1f2937
    classDef out fill:#f3f0ff,stroke:#b6a8f2,color:#1f2937
    class NET,ADB,HTML,DOM,CSS,STYLE,JS,LAYOUT,FONT box
    class GFX,APP out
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
    BG->>E: fetch HTML, then parse it into a DOM
    par in parallel
        BG->>E: stylesheets
        BG->>E: images
        BG->>E: scripts (checked against CSP)
    end
    BG->>E: commit the prepared page
    E->>E: run JS (time-limited), style, layout, paint
    E-->>UI: pixels copied into a shared buffer
    UI->>UI: draw to screen
```

## How close is it to Chrome?

The harness in [`crates/nirvana_harness`](crates/nirvana_harness) renders each site with
Nirvana and with headless Chrome (same 412×915 mobile viewport, same user agent), then compares
the two images in 8×8-pixel blocks. 100 means the screenshots are identical. Chrome is only the
yardstick; no Chrome code is used by the engine.

<p align="center"><img src="docs/assets/chart-fidelity.svg" alt="Bar chart of per-site visual match with Chrome. Highest: example.com 97.2, go.dev 76.6, doc.rust-lang.org 75.0, bing.com 69.7, youtube.com 69.4, kubernetes.io 62.8, python.org 58.0, rust-lang.org 57.9, MDN 57.7. Overall 47.2." width="100%"/></p>

How to read this: a score in the 50s to 80s means the page structure, text and colours
largely line up. Scores under 25 mean a page that looks clearly different: wrong layout,
missing images, or content in the wrong place. Four sites (The Guardian, Ars Technica,
Amazon India, Stack Overflow) refuse the engine's requests outright with HTTP 403/405/202
and are not scored. The engine does not disguise itself as Chrome to get past that.

<p align="center"><img src="docs/assets/chart-progress.svg" alt="Line chart of overall visual match per harness run, rising from 27.1 with the old parser to 42.9 with priti12, 46.6 with our own CSS Grid engine, and 47.2 after Phase 3." width="100%"/></p>

Each fix is checked against this score before it lands, using the same Chrome references
(`--reuse-reference`). The latest rounds (`42.9 → 44.4 → 46.6 → **47.2**`, with `72.2%` block parity and `90.6%` pixel parity across 26 sites) brought own Grid, font subsetting, Shadow DOM, and URL fixes:

- **Own CSS Grid (`taffy` removed).** [`nirvana_layout/src/grid.rs`](crates/nirvana_layout/src/grid.rs) now implements full CSS Grid L1 track sizing, `fr` units, `minmax()`, `auto-fit`/`auto-fill`, `calc()`, named lines, and baseline alignment in engine code — removing `taffy` completely from the dependency tree.
- **Web font `unicode-range` subset filtering.** Fonts downloaded via `@font-face` now filter glyphs against `unicode-range` subsets before overriding fallback faces (`rfc-editor.org` jumped back from `22.9 → **43.4**`).
- **MDN 47.3 → 57.7 & modern Web Components.** Our `TreeWalker` now follows the DOM spec so Lit processes templates cleanly, rendering shadow roots, slots and scoped shadow CSS (`:host`, `::slotted`).
- **CSS `url()`, pseudo-elements, and GitHub hero (`50.7`).** Unquoted/relative `url()` values resolve against their stylesheet, empty `content: ""` pseudo-elements size properly, and React/GSAP bundles execute cleanly through `priti12` (`info.cern.ch 52.0`, `sqlite.org 51.5`, `news.ycombinator.com 51.1`).

Honest caveats: GitHub and Flipkart scores move between runs depending on how far SPA hydration gets before the screenshot. The current Wikipedia desktop reference shows a random "install the app" banner that pushes the article down, so that page scores `23.4` even though the article itself renders cleanly. Old table-heavy layouts (`gnu.org`, `archive.org`, `bbc.com/news`) remain the main targets in [`docs/NEXT_STEPS.md`](docs/NEXT_STEPS.md).

## priti12: the engine's own JavaScript engine

[`crates/priti12`](crates/priti12) is a JavaScript engine written for Nirvana in safe Rust
(`#![forbid(unsafe_code)]`): parser, bytecode compiler, a stack-based bytecode VM with
hidden-class Shapes and inline caches, a mark-sweep garbage collector, and the standard
library (part of it in a small JavaScript prelude). Since this release every page script
runs on it; [Boa](https://github.com/boa-dev/boa), which the engine started on, is no longer
linked into the browser (`cargo tree -e normal` has no `boa_*` crate). Boa stays only as a
dev-dependency so the benchmarks below can keep measuring against it.

<p align="center"><img src="docs/assets/chart-js-engine.svg" alt="Bar chart: priti12 speed compared with Boa on 21 workloads, geometric mean 2.96x. Fastest: string build 32.40x, JSON 9.49x, string ops 8.88x, destructuring 5.16x, object alloc 4.18x. Slower than Boa only on bigint (0.53x, a 2 ms workload)." width="100%"/></p>

The same 22 workloads also run on V8 (Node 26), with and without its JIT. This is the
honest picture: `priti12` is **2.96× faster than Boa** (geometric mean over 21 workloads),
while V8's interpreter alone (`--jitless`) is about **3.7× faster** (`0.27×` V8 jitless), and
full V8 with its JIT about **12× faster** (`0.083×` full V8). `priti12` already matches or
beats V8 `--jitless` on string-building (`35.5 ms` vs `36.9 ms`) and exception handling
(`65.9 ms` vs `70.1 ms`). Every workload returns the exact same answer (`22/22`) on `priti12`
and V8; Boa fails `16_try_catch` (stack limit) and gets `17_destructuring` wrong. Full table:
[`bench/RESULTS.md`](bench/RESULTS.md) (`cargo run --release -p nirvana_js --example bench_engines`).

| | Boa | **priti12** | V8 `--jitless` | V8 (JIT) |
| :--- | ---: | ---: | ---: | ---: |
| Speed vs priti12 (geometric mean, 21 workloads) | 0.34× | **1×** (`2.96×` Boa) | 3.7× | 12.0× |
| `05_string_build` (200k `s +=`) | 1,150.3 ms | **35.5 ms** | 36.9 ms | 26.4 ms |
| `08_json` (`JSON.parse` / `stringify`) | 726.5 ms | **76.6 ms** | 12.7 ms | 12.7 ms |
| `15_string_ops` | 547.5 ms | **61.6 ms** | 11.3 ms | 12.3 ms |
| `16_try_catch` (200k try/finally, 20k throws) | fails | **65.9 ms** | 70.1 ms | 62.7 ms |
| `03_object_alloc` (500k nested objects) | 661.7 ms | **158.2 ms** | 33.2 ms | 3.5 ms |

<p align="center"><img src="docs/assets/chart-js-dom.svg" alt="Bar chart: DOM scripts through the same nirvana_js bindings, priti12 build versus Boa build. priti12 is faster on all 7: realm startup 2.0x, create/append 2.9x, querySelectorAll 3.4x, events 2.7x." width="100%"/></p>

Real pages mostly spend their time in DOM calls, not arithmetic, so the DOM benchmark
([`dom_bench.rs`](crates/nirvana_js/examples/dom_bench.rs)) runs the same scripts through the
same `nirvana_js` bindings on the last Boa build and on priti12: priti12 is faster on all
seven, from 1.4× (`style` writes) to 3.4× (`querySelectorAll`), and a fresh page realm with
the whole DOM API starts in 23 ms instead of 46 ms.

What was built and fixed in Phase 3 across real sites and Test262:

- **ECMAScript semantics & Test262 conformance.** Block-scope & top-level declaration early errors (`block-scope` 100%), direct `eval` & `EvalDeclarationInstantiation` with split parameter scopes, `async function*` & `yield*` delegation with parameter TDZ (`Op::GenInit`), Resizable `ArrayBuffer` + `DataView`/`TypedArray` bounds tracking, `RegExp` `\p{...}`/`\P{...}` & `Symbol.{match,matchAll,replace,search,split}` dispatch, `Proxy` invariants, and `Array`/`StringBox` property descriptors.
- **Hot-path pure-Rust speedups.** AVL string ropes with in-place unique-owner `Buf` appends (`Op::AddToLocalPop`), allocation-free integer `numconv` & `js_rem` (bypassing `fmod`), streaming `JsonWriter` + interned-key `JsonParser`, precomputed-key / double-buffered merge sort, prebuilt `{ value, done }` iterator shapes, inline `Array`/`TypedArray` indexing, and GC slot buffer pooling.
- **Hardening & debuggability.** Microtask/callback timeouts (500 ms) and event caps (1 s), native stack guard (`RangeError` instead of abort), lazy `error.stack` with columns, callee-named `TypeError`s (`a.b.c is not a function`), plus `Intl` (en-US), `Object.groupBy`, ES2025 `Set` & iterator helpers, `WeakRef`, and CSSOM `<style>` support.

Conformance is measured with the official [test262](https://github.com/tc39/test262) suite
(`cargo run --release -p priti12 --example test262 -- <test262>/test/language`):
**21,898 / 23,832 language tests (91.9%)** and **14,293 / 23,897 built-ins tests (59.8%, or 72.5% excluding `Temporal`)**,
with **0 panics/crashes** across all **47,729** tests. Identifiers follow Unicode `ID_Start`/`ID_Continue`.

Known gaps: `$262.createRealm`, `Temporal`, and `SharedArrayBuffer`/`Atomics` in Test262; simple schoolbook BigInt arithmetic; and loop arithmetic / generators / `Map`+`Set` are still 3–5× behind V8 `--jitless` (no JIT yet).

## Visual proofs: Nirvana vs Chrome

Real screenshots captured by `nirvana-harness` at `412×915` (mobile viewport) on 2026-12-08:

| Site & Score | Nirvana Engine (Pure Rust) | Headless Chrome (Reference) |
| :--- | :---: | :---: |
| **example.com**<br/>`97.2` (blocks `99.2`, pixels `97.4`)<br/>Arabic `dir="rtl"` BiDi shaping + CJK & Cyrillic font fallbacks | <img src="docs/assets/proofs/example-nirvana.png" width="240" alt="example.com rendered by Nirvana"/> | <img src="docs/assets/proofs/example-chrome.png" width="240" alt="example.com rendered by Chrome"/> |
| **go.dev**<br/>`76.6`<br/>Own CSS Grid + Flexbox buttons + inline SVG & company logos | <img src="docs/assets/proofs/godev-nirvana.png" width="240" alt="go.dev rendered by Nirvana"/> | <img src="docs/assets/proofs/godev-chrome.png" width="240" alt="go.dev rendered by Chrome"/> |
| **The Rust Book**<br/>`75.0`<br/>Per-line inline `<code>`, flex-wrap `flex: 1`, SVG menu icons | <img src="docs/assets/proofs/rustbook-nirvana.png" width="240" alt="Rust Book rendered by Nirvana"/> | <img src="docs/assets/proofs/rustbook-chrome.png" width="240" alt="Rust Book rendered by Chrome"/> |
| **MDN Web Docs**<br/>`57.7`<br/>Lit Web Components, Shadow DOM `<slot>`s, scoped `:host` / `::slotted` styles | <img src="docs/assets/proofs/mdn-nirvana.png" width="240" alt="MDN rendered by Nirvana with Shadow DOM"/> | <img src="docs/assets/proofs/mdn-chrome.png" width="240" alt="MDN rendered by Chrome"/> |
| **rfc-editor.org**<br/>`43.4` (`+20.5` after font subset fix)<br/>`unicode-range` web fonts, card badges, SVG icons, `priti12` DOM scripts | <img src="docs/assets/proofs/rfc-nirvana.png" width="240" alt="rfc-editor.org rendered by Nirvana with priti12"/> | <img src="docs/assets/proofs/rfc-chrome.png" width="240" alt="rfc-editor.org rendered by Chrome"/> |
| **BBC News**<br/>`21.1` (headlines & photography crisp)<br/>`display: contents`, own CSS Grid `calc()`, inline `<svg>` badges | <img src="docs/assets/proofs/bbc-nirvana.png" width="240" alt="BBC News rendered by Nirvana"/> | <img src="docs/assets/proofs/bbc-chrome.png" width="240" alt="BBC News rendered by Chrome"/> |
| **Flipkart**<br/>`priti12`<br/>No longer hangs on self-scheduling promises; app bundle and CSSOM `sheet` run | <img src="docs/assets/proofs/flipkart-nirvana.png" width="240" alt="Flipkart rendered by Nirvana with priti12"/> | <img src="docs/assets/proofs/flipkart-chrome.png" width="240" alt="Flipkart rendered by Chrome"/> |
| **W3Schools HTML5 Video**<br/>`0 JS errors`<br/>Fixed viewport CB (no header overlap), share icons, syntax highlighting | <img src="docs/assets/proofs/w3schools-nirvana.png" width="240" alt="W3Schools rendered by Nirvana"/> | *(live mobile render)* |

## Codebase

<p align="center"><img src="docs/assets/chart-code.svg" alt="Bar chart of lines of source per crate. priti12 is the largest crate with 28,690 lines. 88,045 lines of source in total (102,613 including tests)." width="100%"/></p>

**88,045 lines of source code** (`77,576` Rust across 15 crates, including `28,058` Rust lines + `632` prelude lines in `priti12`; `3,622` lines of embedded JavaScript preludes for the DOM, networking, canvas and `priti12`'s standard library; `6,847` lines of Android Kotlin) plus **14,568 lines of automated tests** (**102,613 lines in total**, excluding examples, XML layouts and generated files).

```
crates/
  priti12           own pure-Rust JS engine (parser, bytecode VM, Shapes/ICs, GC, ES modules, Intl)
  nirvana_html      HTML5 tokenizer and tree builder
  nirvana_dom       DOM tree
  nirvana_css       CSS tokenizer, parser, calc()
  nirvana_style     cascade and computed styles
  nirvana_layout    block, inline, flex, table, grid, positioning
  nirvana_font      font matching, fallback, text runs
  nirvana_gfx       display list, painting, SVG, images
  nirvana_js        DOM, Web APIs and host bindings on priti12
  nirvana_net       HTTP, cookies, CSP, same-origin checks
  nirvana_adblock   filter-list ad and tracker blocking
  nirvana_url       URL parsing
  nirvana_core      shared geometry and colour types
  nirvana_android   engine API + JNI bridge for the Android app
  nirvana_harness   visual comparison against Chrome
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
# then open harness/out/report.html
```

## Testing

| Suite | Result |
| :--- | :--- |
| `cargo test --release --workspace` | **562 passed, 0 failed** (126 test suites, 2 ignored live-network tests) |
| test262 language (`priti12`) | **21,898 / 23,832 (91.9%)**, 0 panics |
| test262 built-ins (`priti12`) | **14,293 / 23,897 (59.8%)** (**72.5%** excl. `Temporal`), 0 panics |
| html5lib tokenizer | **7,028 / 7,028** (4 skipped: tests for invalid lone surrogates, which Rust strings cannot hold) |
| html5lib tree construction | **1,673 / 1,673** |
| Android unit tests (`:app:testDebugUnitTest`) | **Passing** (`BrowserModelsTest`, `BrowserThemeTest`, `SearchTextTest`) |
| Live 100-site load test (`top_100_sites_test`, ignored by default) | Checks that 100 real sites load and render **without crashing**. It does not measure how correct they look; the Chrome harness above does that. |

## Roadmap

```mermaid
flowchart LR
    A["✅ Done<br/>Spec HTML parser, CSS cascade<br/>Own Grid engine, font subsets<br/>Own JS engine priti12 (91.9% lang, Ropes)<br/>Shadow DOM & Lit sites render"]
    B["🔨 Now<br/>test262 createRealm & remaining built-ins<br/>Table/float parity (gnu/bbc/archive)<br/>declarative shadow DOM"]
    C["⏭️ Next<br/>Own image decoders<br/>Faster BigInt & loop superinstructions<br/>WebGPU/offscreen canvas"]
    D["🔭 Later<br/>Baseline JIT for priti12<br/>Own rasterizer<br/>Multi-process sandbox"]
    A --> B --> C --> D
    style A fill:#e8f8ef,stroke:#7fd1a0,color:#1f2937
    style B fill:#eef5ff,stroke:#84b9f3,color:#1f2937
    style C fill:#f3f0ff,stroke:#b6a8f2,color:#1f2937
    style D fill:#fff6ec,stroke:#f3c38f,color:#1f2937
```

The long-term goal is to replace each library in the table above with engine code, one at
a time, keeping the Chrome-match score as the guard against regressions. A library is only
replaced when our version is better for the engine. Text shaping (`rustybuzz`), TLS and the
Unicode data tables stay as they are. The detailed, phase-by-phase plan is in
[`docs/NEXT_STEPS.md`](docs/NEXT_STEPS.md).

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
