<div align="center">

<img src="docs/assets/nirvana-hero.svg" alt="Nirvana: a browser engine written from scratch in Rust. Pipeline: bytes, HTML, DOM, CSS, JS, layout, paint, pixels." width="100%"/>

<br/>

[![Tests](https://img.shields.io/badge/tests-1%2C400_passing-000000?style=flat-square)](#testing)
[![Phone vs Chrome](https://img.shields.io/badge/phone_match_vs_Chrome-49.0%2F100_(20_sites)-257de0?style=flat-square)](#on-a-real-phone-today)
[![Desktop vs Chrome](https://img.shields.io/badge/desktop_harness-53.3%2F100_(27_sites)-257de0?style=flat-square)](#desktop-harness)
[![test262](https://img.shields.io/badge/test262-language_96.6%25_·_built--ins_99.0%25-000000?style=flat-square)](#priti12-the-javascript-engine)
[![html5lib](https://img.shields.io/badge/html5lib-8%2C701%2F8%2C701-000000?style=flat-square)](#testing)
[![Download APK](https://img.shields.io/badge/Android_APK-arm64--v8a-000000?style=flat-square&logo=android&logoColor=white)](https://github.com/viroaryan/browserengine/releases/latest)

**[Website](https://web.arivna.com)** · **[Download APK](https://github.com/viroaryan/browserengine/releases/latest)** · **[Phone results](#on-a-real-phone-today)** · **[What is ours](#what-is-ours-and-what-is-borrowed)** · **[priti12](#priti12-the-javascript-engine)** · **[Build](#building)** · **[License](#license)**

</div>

---

## What this is

Nirvana is a web browser engine written from the ground up in Rust, running inside an Android
app. It downloads a page with its own HTTP client, parses the HTML into its own DOM, runs the CSS
cascade, executes scripts on **priti12** (its own JavaScript engine), lays the page out and paints
it on the CPU or with its own Vulkan renderer. It is **not** a skin over Android WebView,
Chromium, WebKit or Gecko.

It is also not ready to be your daily browser. Measured today on a real phone against Chrome,
documentation and news sites come close (the Rust book scores **96.6 / 100**, git-scm.com
**71.7**, gnu.org **69.1**, go.dev **67.1**), while script-heavy apps such as Reddit and Bing
search do not render properly yet. A page takes a median **4.0 seconds** to load. Every number on this page comes from a script in this repository
and was measured on **12 December 2026**.

## On a real phone, today

Websites change every day, so comparing against stored screenshots says little. The phone
survey ([`scripts/phone_survey.py`](scripts/phone_survey.py)) opens each of 20 live sites in
Chrome on an Android phone (vivo `I2217`, 1080×2400) and waits 15 seconds, takes a screenshot,
then opens the same URL in Nirvana and waits 45 seconds so even slow pages finish, and takes a
screenshot. It crops both browsers' toolbars and scores the page area (8×8-pixel blocks, 0–100,
100 = identical). The 20 sites are documentation, news and Indian sites plus two script-heavy
apps (Reddit, Bing); none is a site Chrome on the phone is signed in to.

<p align="center"><img src="docs/assets/chart-phone.svg" alt="Dot chart of 20 live sites on a real phone, Nirvana versus Chrome: mean 35.2 with app 1.164.0, 49.0 with app 1.251.18." width="100%"/></p>

| Run | App version | Mean, 20 sites | Matching 8×8 blocks | Matching pixels |
| :--- | :--- | ---: | ---: | ---: |
| earlier today | 1.164.0 | 35.2 | 45.0% | 66.9% |
| now | 1.251.18 | **49.0** | **66.8%** | **83.0%** |

<p align="center"><img src="docs/assets/chart-load.svg" alt="Bar chart of Nirvana page load times on the phone: median 4.0 seconds, fastest lite.cnn.com 0.5 s, slowest ndtv.com 15.0 s." width="100%"/></p>

Loading is the weak spot: half the pages take longer than 4 seconds and NDTV, BBC News and
rfc-editor.org take 9–15 seconds, where Chrome shows them in about one to three.

What changed between the two runs:

- **Dark mode.** The phone is in dark mode, so Chrome serves sites their dark theme. Nirvana
  always asked for the light one. It now follows the phone's theme for
  `prefers-color-scheme`, `color-scheme: light dark`, `light-dark()` and the `CanvasText` /
  `LinkText` system colours (Rust book 1.4 → 96.6, git-scm.com 0.2 → 71.7).
- **Media queries.** `@import url(dark.css) (prefers-color-scheme: dark) and (not (prefers-contrast: more))`
  was matched by searching the text, so the nested `not` threw the stylesheet away. Media
  queries now go through one Media Queries 4 evaluator (lobste.rs 0 → 47.1).
- **Fonts on Android.** Chinese and Japanese text drew as empty boxes and symbols such as △
  were missing; both fonts are found now.
- **Rounds 1–37 merged** from the other branches: CSS animations and transitions, tables,
  floats, SVG sizing, backgrounds, gaps and many layout fixes (go.dev 13.0 → 67.1, gnu.org 51.7 → 69.1,
  MDN 57.3 → 59.8).

Still wrong, from the same screenshots:

- **Reddit (0.3)** stops at its loading logo and **Bing search (0.1)** shows no results: both
  are client-side apps whose scripts do not finish on priti12 yet.
- **Five sites got worse** between the runs: sqlite.org 68.9 → 32.2, hi.wikipedia.org
  58.8 → 39.6, bbc.com 46.6 → 27.0, w3schools.com 46.9 → 33.6 and Bing 28.3 → 0.1. The
  screenshots show text wrapping and line heights that no longer match Chrome, and BBC's photo
  area left grey. These came in with the merged layout rounds and are the next thing to fix.

### Screenshots from the survey

Left: Chrome. Right: Nirvana. Same phone, same minute, cropped to the page.

| Site | Chrome | Nirvana |
| :--- | :---: | :---: |
| **The Rust book**<br/>96.6 | <img src="docs/assets/phone/doc_rust_lang_org_book-chrome.jpg" width="260" alt="The Rust book in Chrome on the phone"/> | <img src="docs/assets/phone/doc_rust_lang_org_book-nirvana.jpg" width="260" alt="The Rust book in Nirvana on the phone"/> |
| **git-scm.com**<br/>71.7 | <img src="docs/assets/phone/git_scm_com-chrome.jpg" width="260" alt="git-scm.com in Chrome on the phone"/> | <img src="docs/assets/phone/git_scm_com-nirvana.jpg" width="260" alt="git-scm.com in Nirvana on the phone"/> |
| **gnu.org**<br/>69.1 | <img src="docs/assets/phone/gnu_org-chrome.jpg" width="260" alt="gnu.org in Chrome on the phone"/> | <img src="docs/assets/phone/gnu_org-nirvana.jpg" width="260" alt="gnu.org in Nirvana on the phone"/> |
| **go.dev**<br/>67.1 | <img src="docs/assets/phone/go_dev-chrome.jpg" width="260" alt="go.dev in Chrome on the phone"/> | <img src="docs/assets/phone/go_dev-nirvana.jpg" width="260" alt="go.dev in Nirvana on the phone"/> |
| **MDN**<br/>59.8 | <img src="docs/assets/phone/developer_mozilla_org_en_US-chrome.jpg" width="260" alt="MDN in Chrome on the phone"/> | <img src="docs/assets/phone/developer_mozilla_org_en_US-nirvana.jpg" width="260" alt="MDN in Nirvana on the phone"/> |
| **lite.cnn.com**<br/>59.4 | <img src="docs/assets/phone/lite_cnn_com-chrome.jpg" width="260" alt="lite.cnn.com in Chrome on the phone"/> | <img src="docs/assets/phone/lite_cnn_com-nirvana.jpg" width="260" alt="lite.cnn.com in Nirvana on the phone"/> |
| **NDTV**<br/>57.6 | <img src="docs/assets/phone/ndtv_com-chrome.jpg" width="260" alt="NDTV in Chrome on the phone"/> | <img src="docs/assets/phone/ndtv_com-nirvana.jpg" width="260" alt="NDTV in Nirvana on the phone"/> |
| **Hindi Wikipedia**<br/>39.6 | <img src="docs/assets/phone/hi_wikipedia_org-chrome.jpg" width="260" alt="Hindi Wikipedia in Chrome on the phone"/> | <img src="docs/assets/phone/hi_wikipedia_org-nirvana.jpg" width="260" alt="Hindi Wikipedia in Nirvana on the phone"/> |
| **BBC News**<br/>27.0 | <img src="docs/assets/phone/bbc_com_news-chrome.jpg" width="260" alt="BBC News in Chrome on the phone"/> | <img src="docs/assets/phone/bbc_com_news-nirvana.jpg" width="260" alt="BBC News in Nirvana on the phone"/> |
| **Reddit**<br/>0.3, broken | <img src="docs/assets/phone/reddit_com-chrome.jpg" width="260" alt="Reddit in Chrome on the phone"/> | <img src="docs/assets/phone/reddit_com-nirvana.jpg" width="260" alt="Reddit in Nirvana on the phone"/> |

## Desktop harness

The harness ([`crates/nirvana_harness`](crates/nirvana_harness)) runs the same comparison on a
computer: Nirvana against headless Chrome at a 412×915 phone viewport, with fresh Chrome
screenshots on every run. It is quicker than the phone, so it runs after every change.
On the merged code (rounds 1–37) the mean is 53.3, against 53.6 just before the merge.

<p align="center"><img src="docs/assets/chart-fidelity.svg" alt="Bar chart: desktop harness, 27 live sites against headless Chrome, mean 53.3 (blocks 73.2%, pixels 89.5%)." width="100%"/></p>

<p align="center"><img src="docs/assets/chart-progress.svg" alt="Line chart: desktop harness mean over 50 recorded runs, from 27.1 with the old parser to 53.3 today." width="100%"/></p>

Three sites (Ars Technica, Amazon.in and Stack Overflow) refuse requests that do not come from
a known browser and are not scored; the engine does not disguise itself to get past them.

## What is ours and what is borrowed

<p align="center"><img src="docs/assets/nirvana-architecture.svg" alt="Architecture: 17 Rust crates in four groups (network, parse and style, layout and script, paint and app), each listing the outside libraries it uses at runtime." width="100%"/></p>

The diagram is generated from `cargo metadata`, so the libraries it names are exactly the ones
the engine links. In words:

| Part | Written here | Outside library |
| :--- | :--- | :--- |
| HTTP/1.1, HTTP/2 + HPACK, WebSocket, cookies, cache | yes | TLS: `rustls` + `webpki-roots` (Android), `native-tls` (Windows) |
| Brotli and DEFLATE decompression | yes | — |
| HTML tokenizer and tree builder | yes (all 8,701 html5lib tests) | — |
| DOM, shadow DOM, CSS parser, cascade, media queries | yes | `rayon` for parallel styling |
| Layout: block, inline, flex, grid, table, positioning | yes | — |
| JavaScript: parser, bytecode VM, GC, standard library | yes ([priti12](#priti12-the-javascript-engine)) | — |
| PNG, JPEG, WebP, GIF, BMP image decoders | yes | — |
| AVIF, JPEG XL, TIFF image decoders | no | `rav1d`, `jxl-oxide`, `tiff` |
| WOFF / WOFF2 decoding, font matching and fallback | yes | — |
| Glyph shaping and rasterising, Unicode BiDi and line breaking | no | `rustybuzz`, `ttf-parser`, `fontdue`, `unicode-bidi`, `unicode-linebreak` |
| CPU painting | display list and SVG: yes | rasterising: `tiny-skia` |
| GPU painting | yes: Vulkan renderer and a GLSL → SPIR-V compiler | the Vulkan driver |
| Android app | yes, in Kotlin; video through AndroidX Media3 | `jni` |

DRM (Widevine / EME) is not implemented. 14 of the 17 crates forbid `unsafe` code; the other
three isolate it to the Vulkan driver (`nirvana_gpu`), the JNI bridge (`nirvana_android`, where
every entry point is wrapped in `catch_unwind`), and the JIT executable-memory allocator
(`priti12::jit::exec_mem`, with `unsafe_code = "deny"` on the rest of `priti12`).

## priti12, the JavaScript engine

[`crates/priti12`](crates/priti12) is a JavaScript engine written for Nirvana in Rust:
parser, bytecode compiler, a stack VM with hidden-class shapes and inline caches, a native
x86-64 / ARM64 baseline + Hot-Loop OSR JIT compiler (with self-recursion, Lemire magic-multiplier
modulo, and direct TypedArray loops), a mark-and-sweep garbage collector, and the standard library.
Every page script runs on it.

<p align="center"><img src="docs/assets/chart-js-engine.svg" alt="Bar chart: priti12 against Boa on 21 workloads, geometric mean 6.79 times faster." width="100%"/></p>

The same 22 workloads also run on V8 (Node 26) with and without its JIT, and all 22 give the
same answer on priti12 and V8. Geometric mean over the 21 workloads Boa can run: priti12 is
**6.79× faster than Boa**, **0.64×** V8's interpreter (`--jitless`), and **0.21×** full V8 with
its JIT (4.8× gap overall). priti12 beats full V8 (JIT) on **`01_fib` (18.7 ms vs 202.4 ms)**,
**`10_sort` (85.4 ms vs 98.3 ms)**, and **`16_try_catch` (60.1 ms vs 72.1 ms)**, is neck-and-neck
on **`13_typed_array` (6.7 ms vs 5.8 ms)** and **`05_string_build` (32.8 ms vs 29.4 ms)**, and
beats V8 `--jitless` on 7 of 22 workloads.

| Workload | Boa | **priti12** | V8 `--jitless` | V8 (JIT) |
| :--- | ---: | ---: | ---: | ---: |
| `01_fib` | 768.7 ms | **18.7 ms** | 273.1 ms | 202.4 ms |
| `13_typed_array` | 277.0 ms | **6.7 ms** | 35.1 ms | 5.8 ms |
| `05_string_build` | 1,103.9 ms | **32.8 ms** | 33.0 ms | 29.4 ms |
| `10_sort` | 1,009.2 ms | **85.4 ms** | 144.6 ms | 98.3 ms |
| `16_try_catch` | fails (stack limit) | **60.1 ms** | 79.7 ms | 72.1 ms |
| `20_sieve` | 1,249.1 ms | **50.2 ms** | 139.6 ms | 12.8 ms |
| `04_array_hof` | 2,087.1 ms | **102.4 ms** | 62.0 ms | 25.4 ms |
| `09_regex` | 412.9 ms | **30.1 ms** | 10.1 ms | 5.2 ms |

Best of 3, release builds, one Windows laptop. Full table: [`bench/RESULTS.md`](bench/RESULTS.md)
(`cargo run --release -p nirvana_js --example bench_engines`).

Conformance on [test262](https://github.com/tc39/test262), measured today
(`cargo run --release -p priti12 --example test262 -- <test262>/test/<suite>`):

| Suite | Passed | |
| :--- | ---: | ---: |
| language | 23,011 / 23,832 | **96.6%** |
| built-ins | 23,665 / 23,897 | **99.0%** |
| built-ins / `Temporal` | 4,626 / 4,626 | **100%** |

No test crashes the engine. Still missing: a few hundred language edge cases (821 failures)
and built-ins (232).

## Codebase

<p align="center"><img src="docs/assets/chart-code.svg" alt="Bar chart of lines per crate: 175,777 lines in total, 166,845 Rust and 8,932 Kotlin." width="100%"/></p>

175,777 lines: 166,845 in the 17 Rust crates (including GLSL shaders and JavaScript preludes)
and 8,932 in the Kotlin app, not counting tests.

## Testing

| Suite | Result |
| :--- | :--- |
| `cargo test --release --workspace --no-fail-fast` | **1,400 passed, 0 failed** (207 suites, 3 ignored). Runs on push via [`.github/workflows/ci.yml`](.github/workflows/ci.yml); parser/decoder fuzz targets live in [`fuzz/`](fuzz/). |
| html5lib tokenizer / tree construction | 7,028 / 7,028 and 1,673 / 1,673 |
| test262 language / built-ins | 96.6% / 99.0% (see above) |
| Phone survey, 20 live sites | mean 49.0, median load 4.0 s (see above) |
| Desktop harness, 27 live sites | mean 53.3 |

## Building

Rust stable (2024 edition). For Android: SDK 35, NDK r25 or newer, and
`rustup target add aarch64-linux-android`.

```bash
cargo test --workspace --no-fail-fast                      # engine and tests

./scripts/build_android.ps1                                # arm64 native library (or .sh)
cd android && ./gradlew :app:assembleDebug                 # the APK

cargo build --release -p nirvana_harness
./target/release/nirvana-harness run --label my-change     # desktop comparison with Chrome
python scripts/phone_survey.py --label my-change           # phone comparison (adb + Chrome on the phone)
python scripts/gen_readme_charts.py                        # redraw the charts from those results
```

The app's version is `1.<commits>.<minutes since that commit>`, shown in Settings → About with
the commit hash and build time, so every build can be told apart.

## Contributing and security

- Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request. The license below
  affects your rights in what you contribute.
- Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).
- A site that renders wrong is the most useful bug report: use the
  [site compatibility template](.github/ISSUE_TEMPLATE/site_compat.yml).

## License

**Source-available, not open source.** You may read the code, build it and run it privately to
study or evaluate it. You may not redistribute it, ship it in another product, or use it
commercially without written permission. The full terms are in [LICENSE](LICENSE); third-party
libraries keep their own licenses, listed in [NOTICE](NOTICE).

## Author

Built by **Aryan**. Progress notes and a plain-words explanation of how the engine works are on
**[web.arivna.com](https://web.arivna.com)**.

[![GitHub](https://img.shields.io/badge/GitHub-viroaryan-000000?style=flat-square&logo=github)](https://github.com/viroaryan)
[![Instagram](https://img.shields.io/badge/Instagram-viro.coder.aryan-000000?style=flat-square&logo=instagram&logoColor=white)](https://www.instagram.com/viro.coder.aryan/)
