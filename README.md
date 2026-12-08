<div align="center">

<img src="docs/assets/nirvana-hero.svg" alt="Nirvana Browser Engine: a web engine written from scratch in Rust" width="100%"/>

<br/>

[![Rust 2024](https://img.shields.io/badge/Rust-2024_edition-b7410e?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
[![Tests](https://img.shields.io/badge/tests-553_passing-2f855a?style=flat-square)](#testing)
[![html5lib](https://img.shields.io/badge/html5lib-8%2C701%2F8%2C701-2f855a?style=flat-square)](#what-is-actually-ours)
[![Chrome match](https://img.shields.io/badge/visual_match_vs_Chrome-44.4%2F100-c05621?style=flat-square)](#how-close-is-it-to-chrome)
[![Download APK](https://img.shields.io/badge/Android_APK-arm64--v8a-3b5bdb?style=flat-square&logo=android&logoColor=white)](https://github.com/viroaryan/browserengine/releases/latest)
[![JS engine](https://img.shields.io/badge/JS_engine-priti12_(own)-7c3aed?style=flat-square)](#priti12-the-engines-own-javascript-engine)
[![test262](https://img.shields.io/badge/test262-language_78.7%25_·_built--ins_55.6%25-7c3aed?style=flat-square)](#testing)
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
on 26 real sites, pages currently match **44.4 out of 100** on average (up from **27.1** with
the old parser). Well-structured and responsive pages (example.com `96.5`, Go.dev `76.6`,
The Rust Book `75.0`, YouTube `75.0`, Kubernetes `62.8`, Python.org `58.0`, MDN `57.7`) look
close to Chrome; old-style pages with heavy tables (GNU, BBC, Archive, old Reddit) are the
weakest. Everything below is measured in this repository, and the numbers are what they are.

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
| Layout: CSS Grid | | [`taffy`](https://github.com/DioxusLabs/taffy) | Full Grid L1 with `calc()`, `MinContent` sizing, named lines (`[content-start]`) and `minmax(<length>, <length>)` resolved by our code (to be replaced with our own) |
| Display list + painting order | ✅ | — | CSS 2.1 Appendix E stacking, per-line inline fragments, `opacity` on SVG/images |
| Rasterizing (anti-aliased fills, gradients) | | [`tiny-skia`](https://github.com/RazrFalcon/tiny-skia) | Pure-Rust port of a Skia subset; also draws `<canvas>` 2D bitmaps |
| SVG | ✅ | `tiny-skia` for drawing | Own parser and renderer: styles, gradients, clip paths, `<use>`, inline `display: inline` |
| Fonts | ✅ matching | [`fontdue`](https://github.com/mooman219/fontdue), [`rustybuzz`](https://github.com/RazrFalcon/rustybuzz) | On-demand CJK/Arabic/Hebrew/Indic/Thai fallbacks, RTL BiDi shaping, icon fonts prioritized |
| Images (PNG/JPEG/WebP/GIF) | | [`image`](https://github.com/image-rs/image) | Lazy-image hydration, 2048px decode cap |
| JavaScript engine + DOM bindings | ✅ | — | Own pure-Rust engine [`priti12`](crates/priti12): ES2025 parser, bytecode VM, Shapes + inline caches, mark-sweep GC, RegExp, BigInt, TypedArrays, Proxy/Reflect, async generators, ES modules, `Intl` (en-US), `error.stack`. Runs every page script; **2.14× Boa's speed** (geometric mean, 21 workloads). test262: **78.7 %** of language tests, **55.6 %** of built-ins, 0 crashes. Boa is no longer linked into the browser |
| Networking + TLS | HTTP layer ✅ | [`ureq`](https://github.com/algesten/ureq), `rustls` (Android), OS TLS (Windows) | All HTTP methods (`GET`/`POST`/etc.), same-origin cookies, CSP & ad-block gating |
| Ad and tracker blocking | ✅ | — | Parses uBlock/AdBlock-style filter lists |
| Android app (Kotlin) | ✅ | AndroidX | Tabs, reader view, native `<video>` player, loading bar, find-in-page, themes |
| Test harness (vs Chrome) | ✅ | — | Talks to headless Chrome over the DevTools Protocol with its own WebSocket client |

14 of the 15 crates are compiled with `#![forbid(unsafe_code)]`. The exception is
`nirvana_android`, the JNI bridge to Kotlin, where every exported function is wrapped in
`catch_unwind` so a Rust panic cannot crash the app.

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

<p align="center"><img src="docs/assets/chart-fidelity.svg" alt="Bar chart of per-site visual match with Chrome. Highest: example.com 96.5, go.dev 76.6, doc.rust-lang.org 75.0, youtube.com 75.0, kubernetes.io 62.8, python.org 58.0, MDN 57.7. Overall 44.4." width="100%"/></p>

How to read this: a score in the 50s to 80s means the page structure, text and colours
largely line up. Scores under 25 mean a page that looks clearly different: wrong layout,
missing images, or content in the wrong place. Four sites (The Guardian, Ars Technica,
Amazon India, Stack Overflow) refuse the engine's requests outright with HTTP 403/405/202
and are not scored. The engine does not disguise itself as Chrome to get past that.

<p align="center"><img src="docs/assets/chart-progress.svg" alt="Line chart of overall visual match per harness run, rising from 27.1 with the old parser to 42.9 with the engine's own JavaScript engine and 44.4 with shadow DOM and CSS url() fixes." width="100%"/></p>

Each fix is checked against this score before it lands, using the same Chrome references
(`--reuse-reference`). The latest round (42.9 → **44.4**) was about modern component sites:

- **MDN 47.3 → 57.7.** MDN is built from Lit web components. Our `TreeWalker` ignored a
  reassigned `currentNode`, so Lit never processed its templates and raw markers such as
  `title$lit$` reached the screen. The walker now follows the DOM spec, and shadow roots,
  slots and scoped shadow CSS render.
- **CSS `url()`.** An unquoted `url(/static/icon.svg)` used to be cut down to one word, which
  silently broke background images, `mask-image` icons and web fonts on many sites. URLs
  inside external stylesheets now resolve against the stylesheet, as the spec says.
- **GitHub's animated hero now renders.** Its React and GSAP code runs to the end: timers fire
  in due order, the `MessageChannel` scheduler keeps up, and the Web Animations `animate()`
  API exists. Its score moves between about 44 and 50 from run to run, depending on timing.
- **Pseudo-elements and buttons.** Empty `content: ""` boxes (icons, clearfix), block-level
  `::before`, and styled flex buttons that size to their content.

Honest caveats: GitHub's score depends on how far its hydration gets before the screenshot.
The current Wikipedia desktop reference shows a random "install the app" banner that pushes
the article down, so that page scores low even though the article itself matches. Two sites
went down in the latest round, rfc-editor.org (42.4 → 22.9) and git-scm.com (54.3 → 41.2),
because web fonts that used to be ignored now load. Their `unicode-range` subsets are parsed,
but choosing the right subset for the text is not wired in yet. That fix comes first in
[`docs/NEXT_STEPS.md`](docs/NEXT_STEPS.md).

## priti12: the engine's own JavaScript engine

[`crates/priti12`](crates/priti12) is a JavaScript engine written for Nirvana in safe Rust
(`#![forbid(unsafe_code)]`): parser, bytecode compiler, a stack-based bytecode VM with
hidden-class Shapes and inline caches, a mark-sweep garbage collector, and the standard
library (part of it in a small JavaScript prelude). Since this release every page script
runs on it; [Boa](https://github.com/boa-dev/boa), which the engine started on, is no longer
linked into the browser (`cargo tree -e normal` has no `boa_*` crate). Boa stays only as a
dev-dependency so the benchmarks below can keep measuring against it.

<p align="center"><img src="docs/assets/chart-js-engine.svg" alt="Bar chart: priti12 speed relative to Boa on 21 workloads, geometric mean 2.14x. Fastest: string ops 7.74x, destructuring 5.03x, JSON 3.75x. Slower than Boa only on bigint (0.55x, a 1 ms workload where realm setup dominates)." width="100%"/></p>

The same 22 workloads also run on V8 (Node 26), with and without its JIT. This is the
honest picture: priti12 is about **2.1× faster than Boa**, but V8's interpreter alone
(`--jitless`) is still about **5× faster** than priti12, and full V8 with its JIT about
**17× faster**. Every workload returns the same answer on priti12 and V8; Boa fails
`16_try_catch` (stack limit) and gets `17_destructuring` wrong. Full table:
[`bench/RESULTS.md`](bench/RESULTS.md) (`cargo run --release -p nirvana_js --example bench_engines`).

| | Boa | **priti12** | V8 `--jitless` | V8 (JIT) |
| :--- | ---: | ---: | ---: | ---: |
| Speed vs priti12 (geometric mean, 21 workloads) | 0.47× | **1×** | 5.3× | 16.7× |
| `16_try_catch` (200k try/finally, 20k throws) | fails | **70 ms** | 74 ms | 73 ms |
| `15_string_ops` | 567 ms | **73 ms** | 12 ms | 12 ms |
| `05_string_build` (200k `s +=`) | 1,091 ms | **904 ms** | 37 ms | 33 ms |

<p align="center"><img src="docs/assets/chart-js-dom.svg" alt="Bar chart: DOM scripts through the same nirvana_js bindings, priti12 build versus Boa build. priti12 is faster on all 7: realm startup 2.0x, create/append 2.9x, querySelectorAll 3.4x, events 2.7x." width="100%"/></p>

Real pages mostly spend their time in DOM calls, not arithmetic, so the DOM benchmark
([`dom_bench.rs`](crates/nirvana_js/examples/dom_bench.rs)) runs the same scripts through the
same `nirvana_js` bindings on the last Boa build and on priti12: priti12 is faster on all
seven, from 1.4× (`style` writes) to 3.4× (`querySelectorAll`), and a fresh page realm with
the whole DOM API starts in 23 ms instead of 46 ms.

What changed while porting the browser onto priti12, found by loading real sites:

- **Hardening.** A page can no longer freeze the engine: microtask drains and network
  callbacks get a 500 ms wall-clock cap, event listeners 1 s (a self-scheduling promise
  chain on Flipkart used to keep the engine busy for over a minute).
- **Correctness.** Function declarations can reassign their own name (Babel's `_extends`
  helper; it broke Flipkart's app bundle), `Symbol` keys work with `hasOwnProperty`
  (GitHub), and array methods work on array-likes such as jQuery objects (python.org).
- **Errors you can debug.** `error.stack` with function names, script URLs and line numbers,
  captured cheaply and formatted only when read, plus "`a.b.c` is not a function (it is
  undefined)" messages that name the callee.
- **Standard library.** `Intl` (en-US number, date, plural, relative-time, list formats),
  `Object.groupBy`, the ES2025 `Set` methods and iterator helpers, `Array.prototype.with`
  / `toSorted` / `toSpliced`, `toPrecision` / `toExponential`, `WeakRef`,
  `Error.captureStackTrace`, and the CSSOM for `<style>` sheets.

Conformance is measured with the official [test262](https://github.com/tc39/test262) suite
(`cargo run --release -p priti12 --example test262 -- <test262>/test/language --harness <test262>/harness`):
**18,763 / 23,832 language tests (78.7 %)** and **13,276 / 23,897 built-ins tests (55.6 %)**,
with **0 crashes** in the built-ins run. The engine also guards its own native stack, so
deeply recursive scripts get a `RangeError` instead of crashing the browser. Identifiers
follow Unicode `ID_Start`/`ID_Continue`.

Known weak spots, in order: string building with `+=` copies the whole string each time (no
ropes yet), generators and `Map`/`Set` are only slightly faster than Boa, BigInt arithmetic is
simple schoolbook code, and there is no JIT.

## Visual proofs: Nirvana vs Chrome

Real screenshots captured by `nirvana-harness` at `412×915` (mobile viewport) on 2026-12-07:

| Site & Score | Nirvana Engine (Pure Rust) | Headless Chrome (Reference) |
| :--- | :---: | :---: |
| **BBC News**<br/>`4.9 → 39.8` (`+34.9`)<br/>`display: contents`, Grid `calc()` + `MinContent`, inline `<svg>` | <img src="docs/assets/proofs/bbc-nirvana.png" width="240" alt="BBC News rendered by Nirvana"/> | <img src="docs/assets/proofs/bbc-chrome.png" width="240" alt="BBC News rendered by Chrome"/> |
| **The Rust Book**<br/>`24.3 → 50.1` (`+25.8`)<br/>Per-line inline `<code>`, flex-wrap `flex: 1`, SVG menu icons | <img src="docs/assets/proofs/rustbook-nirvana.png" width="240" alt="Rust Book rendered by Nirvana"/> | <img src="docs/assets/proofs/rustbook-chrome.png" width="240" alt="Rust Book rendered by Chrome"/> |
| **example.com**<br/>`21.1 → 74.1` (`+53.0`)<br/>Arabic `dir="rtl"` BiDi shaping + CJK & Cyrillic font fallbacks | <img src="docs/assets/proofs/example-nirvana.png" width="240" alt="example.com rendered by Nirvana"/> | <img src="docs/assets/proofs/example-chrome.png" width="240" alt="example.com rendered by Chrome"/> |
| **rfc-editor.org**<br/>`priti12`<br/>With Boa the page's scripts threw and an error page was rendered; with priti12 the real page loads | <img src="docs/assets/proofs/rfc-nirvana.png" width="240" alt="rfc-editor.org rendered by Nirvana with priti12"/> | <img src="docs/assets/proofs/rfc-chrome.png" width="240" alt="rfc-editor.org rendered by Chrome"/> |
| **Flipkart**<br/>`priti12`<br/>No longer hangs on a self-scheduling promise chain; app bundle and CSSOM `sheet` now run | <img src="docs/assets/proofs/flipkart-nirvana.png" width="240" alt="Flipkart rendered by Nirvana with priti12"/> | <img src="docs/assets/proofs/flipkart-chrome.png" width="240" alt="Flipkart rendered by Chrome"/> |
| **W3Schools HTML5 Video**<br/>`0 JS errors`<br/>Fixed viewport CB (no header overlap), share icons, syntax highlighting | <img src="docs/assets/proofs/w3schools-nirvana.png" width="240" alt="W3Schools rendered by Nirvana"/> | *(live mobile render)* |

## Codebase

<p align="center"><img src="docs/assets/chart-code.svg" alt="Bar chart of lines of source per crate. priti12 is the largest crate with 26,302 lines. 84,264 lines of source in total (98,406 including tests)." width="100%"/></p>

**84,264 lines of source code** (`73,771` Rust across 15 crates, including `25,670` lines in `priti12`; `3,468` lines of embedded JavaScript preludes for the DOM, networking, canvas and priti12's standard library; `7,025` lines of Android Kotlin) plus **14,142 lines of automated tests** (**98,406 lines in total**, excluding examples, XML layouts and generated files).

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
| `cargo test --release --workspace` | **553 passed, 0 failed** (126 test suites, 2 ignored live-network tests) |
| test262 language (priti12) | **18,763 / 23,832 (78.7 %)** |
| test262 built-ins (priti12) | **13,276 / 23,897 (55.6 %)**, 0 crashes |
| html5lib tokenizer | **7,028 / 7,028** (4 skipped: tests for invalid lone surrogates, which Rust strings cannot hold) |
| html5lib tree construction | **1,673 / 1,673** |
| Android unit tests (`:app:testDebugUnitTest`) | **Passing** (`BrowserModelsTest`, `BrowserThemeTest`, `SearchTextTest`) |
| Live 100-site load test (`top_100_sites_test`, ignored by default) | Checks that 100 real sites load and render **without crashing**. It does not measure how correct they look; the Chrome harness above does that. |

## Roadmap

```mermaid
flowchart LR
    A["✅ Done<br/>Spec HTML parser, CSS cascade<br/>Own JS engine priti12 runs every page<br/>Shadow DOM, slots, Lit sites render"]
    B["🔨 Now<br/>unicode-range font subsets<br/>test262 failure groups<br/>String ropes, faster BigInt<br/>declarative shadow DOM"]
    C["⏭️ Next<br/>Own Grid layout<br/>(replace taffy)<br/>own image decoders"]
    D["🔭 Later<br/>Baseline JIT for priti12<br/>Own rasterizer<br/>Own text shaping"]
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
