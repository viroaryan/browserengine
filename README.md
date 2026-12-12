<div align="center">

<img src="docs/assets/nirvana-hero.svg" alt="Nirvana: a browser engine written from scratch in Rust. Pipeline: bytes, HTML, DOM, CSS, JS, layout, paint, pixels." width="100%"/>

<br/>

[![Tests](https://img.shields.io/badge/tests-717_passing-000000?style=flat-square)](#testing)
[![Phone vs Chrome](https://img.shields.io/badge/phone_match_vs_Chrome-40.5%2F100_(37_sites)-257de0?style=flat-square)](#on-a-real-phone-today)
[![Desktop vs Chrome](https://img.shields.io/badge/desktop_harness-53.6%2F100_(27_sites)-257de0?style=flat-square)](#desktop-harness)
[![test262](https://img.shields.io/badge/test262-language_91.9%25_·_built--ins_61.7%25-000000?style=flat-square)](#priti12-the-javascript-engine)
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
documentation and news sites come close (the Rust book scores **91.5 / 100**, git-scm.com
**84.1**, NDTV **83.0**), while script-heavy apps such as Reddit, Bing search and Google search
do not render properly yet. Every number on this page comes from a script in this repository
and was measured on **12 December 2026**.

## On a real phone, today

Websites change every day, so comparing against stored screenshots says little. The phone
survey ([`scripts/phone_survey.py`](scripts/phone_survey.py)) opens each of 40 live sites in
Chrome on an Android phone (vivo `I2217`, 1080×2400), takes a screenshot, opens the same URL in
Nirvana seconds later, takes a screenshot, crops both browsers' toolbars and scores the page
area (8×8-pixel blocks, 0–100, 100 = identical).

<p align="center"><img src="docs/assets/chart-phone.svg" alt="Dot chart of 40 live sites on a real phone, Nirvana versus Chrome. Mean over 37 comparable sites rose from 28.7 to 40.5 between app 1.164.0 and 1.164.2229." width="100%"/></p>

Two runs of the same 40 sites, same phone, same day:

| Run | App version | Mean, 37 comparable sites | All 40 sites | Matching 8×8 blocks | Matching pixels |
| :--- | :--- | ---: | ---: | ---: | ---: |
| before | 1.164.0 | 28.7 | 26.6 | 36.8% | 60.3% |
| after | 1.164.2229 | **40.5** | **37.6** | **55.9%** | **76.5%** |

GitHub, YouTube and Google search are drawn on the chart but left out of the comparable mean:
Chrome on the test phone is signed in to them, so it shows a personal page where Nirvana shows
the public one.

What the first run found, and what changed between the runs:

- **Dark mode.** The phone is in dark mode, so Chrome serves sites their dark theme. Nirvana
  always asked for the light one. It now follows the phone's theme for
  `prefers-color-scheme`, `color-scheme: light dark`, `light-dark()` and the `CanvasText` /
  `LinkText` system colours. Rust book 1.4 → 91.5, git-scm.com 0.2 → 84.1, rfc-editor.org
  3.1 → 52.6, example.com 0 → 58.2.
- **Media queries.** `@import url(dark.css) (prefers-color-scheme: dark) and (not (prefers-contrast: more))`
  was matched by searching the text, so the nested `not` threw the stylesheet away. Media
  queries now go through one Media Queries 4 evaluator (`not`, `and`, `or`, nesting, user
  preferences). lobste.rs 0 → 44.0.
- **Fonts on Android.** Chinese and Japanese text drew as empty boxes because the phone's
  `NotoSansCJK-Regular.ttc` calls itself "Noto Sans CJK JP"; symbols such as △ were missing
  because Android ships them in subset files. Both are found now.

What is still wrong, from the same screenshots:

- **Bing search (0.1)** shows its tabs but no results, and **Reddit (0.2)** stops at its
  loading logo: both are client-side apps whose scripts do not finish on priti12 yet.
- **Google search (1.9)** serves Nirvana its "having trouble accessing Google Search" page.
- **The Guardian, Apple, Amazon, archive.org and Cricbuzz** score below 20: missing layout
  and late-loading images.

### Screenshots from the survey

Left: Chrome. Right: Nirvana. Same phone, same minute, cropped to the page.

| Site | Chrome | Nirvana |
| :--- | :---: | :---: |
| **The Rust book**<br/>91.5 | <img src="docs/assets/phone/doc_rust_lang_org_book-chrome.jpg" width="260" alt="The Rust book in Chrome on the phone"/> | <img src="docs/assets/phone/doc_rust_lang_org_book-nirvana.jpg" width="260" alt="The Rust book in Nirvana on the phone"/> |
| **git-scm.com**<br/>84.1 | <img src="docs/assets/phone/git_scm_com-chrome.jpg" width="260" alt="git-scm.com in Chrome"/> | <img src="docs/assets/phone/git_scm_com-nirvana.jpg" width="260" alt="git-scm.com in Nirvana"/> |
| **NDTV**<br/>83.0 | <img src="docs/assets/phone/ndtv_com-chrome.jpg" width="260" alt="NDTV in Chrome"/> | <img src="docs/assets/phone/ndtv_com-nirvana.jpg" width="260" alt="NDTV in Nirvana"/> |
| **gnu.org**<br/>69.6 | <img src="docs/assets/phone/gnu_org-chrome.jpg" width="260" alt="gnu.org in Chrome"/> | <img src="docs/assets/phone/gnu_org-nirvana.jpg" width="260" alt="gnu.org in Nirvana"/> |
| **Hindi Wikipedia**<br/>58.8 | <img src="docs/assets/phone/hi_wikipedia_org-chrome.jpg" width="260" alt="Hindi Wikipedia in Chrome"/> | <img src="docs/assets/phone/hi_wikipedia_org-nirvana.jpg" width="260" alt="Hindi Wikipedia in Nirvana"/> |
| **example.com**<br/>58.2 | <img src="docs/assets/phone/example_com-chrome.jpg" width="260" alt="example.com in Chrome"/> | <img src="docs/assets/phone/example_com-nirvana.jpg" width="260" alt="example.com in Nirvana"/> |
| **rfc-editor.org**<br/>52.6 | <img src="docs/assets/phone/rfc_editor_org-chrome.jpg" width="260" alt="rfc-editor.org in Chrome"/> | <img src="docs/assets/phone/rfc_editor_org-nirvana.jpg" width="260" alt="rfc-editor.org in Nirvana"/> |
| **kubernetes.io**<br/>49.5 | <img src="docs/assets/phone/kubernetes_io-chrome.jpg" width="260" alt="kubernetes.io in Chrome"/> | <img src="docs/assets/phone/kubernetes_io-nirvana.jpg" width="260" alt="kubernetes.io in Nirvana"/> |
| **lobste.rs**<br/>44.0 | <img src="docs/assets/phone/lobste_rs-chrome.jpg" width="260" alt="lobste.rs in Chrome"/> | <img src="docs/assets/phone/lobste_rs-nirvana.jpg" width="260" alt="lobste.rs in Nirvana"/> |
| **Bing search**<br/>0.1, broken | <img src="docs/assets/phone/bing_com_search_q_rust_programming-chrome.jpg" width="260" alt="Bing search results in Chrome"/> | <img src="docs/assets/phone/bing_com_search_q_rust_programming-nirvana.jpg" width="260" alt="Bing search in Nirvana with the results missing"/> |
| **Reddit**<br/>0.2, broken | <img src="docs/assets/phone/reddit_com-chrome.jpg" width="260" alt="Reddit in Chrome"/> | <img src="docs/assets/phone/reddit_com-nirvana.jpg" width="260" alt="Reddit in Nirvana stuck on its loading logo"/> |

The example.com and lobste.rs rows show what is left once the colours match: Nirvana sets text
a little wider than Chrome, so lines break in different places and the score drops even though
the page reads the same.

## Desktop harness

The harness ([`crates/nirvana_harness`](crates/nirvana_harness)) runs the same comparison on a
computer: Nirvana against headless Chrome at a 412×915 phone viewport, with fresh Chrome
screenshots on every run. It is quicker than the phone, so it runs after every change.

<p align="center"><img src="docs/assets/chart-fidelity.svg" alt="Bar chart: desktop harness, 27 live sites against headless Chrome, mean 53.6 (blocks 73.5%, pixels 90.5%)." width="100%"/></p>

<p align="center"><img src="docs/assets/chart-progress.svg" alt="Line chart: desktop harness mean over 49 recorded runs, from 27.1 with the old parser to 53.6 today." width="100%"/></p>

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

DRM (Widevine / EME) is not implemented. 15 of the 17 crates forbid `unsafe` code; the other
two only call the Vulkan driver (`nirvana_gpu`) and the JNI bridge (`nirvana_android`, where
every entry point is wrapped in `catch_unwind`).

## priti12, the JavaScript engine

[`crates/priti12`](crates/priti12) is a JavaScript engine written for Nirvana in safe Rust:
parser, bytecode compiler, a stack VM with hidden-class shapes and inline caches, a
mark-and-sweep garbage collector, and the standard library. Every page script runs on it.

<p align="center"><img src="docs/assets/chart-js-engine.svg" alt="Bar chart: priti12 against Boa on 21 workloads, geometric mean 4.33 times faster." width="100%"/></p>

The same 22 workloads also run on V8 (Node 26) with and without its JIT, and all 22 give the
same answer on priti12 and V8. Geometric mean over the 21 workloads Boa can run: priti12 is
**4.33× faster than Boa**, V8's interpreter alone (`--jitless`) is **2.3× faster than
priti12**, and full V8 with its JIT is **7.1× faster**. priti12 beats full V8 on two of them,
`10_sort` and `16_try_catch`.

| Workload | Boa | **priti12** | V8 `--jitless` | V8 (JIT) |
| :--- | ---: | ---: | ---: | ---: |
| `05_string_build` | 1,273.1 ms | **29.1 ms** | 38.4 ms | 28.2 ms |
| `10_sort` | 1,051.0 ms | **89.6 ms** | 164.3 ms | 106.5 ms |
| `16_try_catch` | fails (stack limit) | **63.8 ms** | 77.2 ms | 72.8 ms |
| `04_array_hof` | 744.7 ms | **91.2 ms** | 54.9 ms | 24.9 ms |
| `08_json` | 741.0 ms | **70.6 ms** | 13.7 ms | 14.1 ms |
| `09_regex` | 403.4 ms | **42.6 ms** | 9.8 ms | 5.2 ms |
| `01_fib` | 213.5 ms | **98.4 ms** | 76.1 ms | 52.0 ms |
| `20_sieve` | 1,298.0 ms | **166.6 ms** | 128.3 ms | 12.8 ms |

Best of 3, release builds, one Windows laptop. Full table: [`bench/RESULTS.md`](bench/RESULTS.md)
(`cargo run --release -p nirvana_js --example bench_engines`).

Conformance on [test262](https://github.com/tc39/test262), measured today
(`cargo run --release -p priti12 --example test262 -- <test262>/test/<suite>`):

| Suite | Passed | |
| :--- | ---: | ---: |
| language | 21,907 / 23,832 | **91.9%** |
| built-ins | 14,737 / 23,897 | **61.7%** |
| built-ins without `Temporal` | 14,737 / 19,271 | **76.5%** |

No test crashes the engine. Missing: `Temporal`, `SharedArrayBuffer` / `Atomics`,
`DisposableStack`, and any JIT.

## Codebase

<p align="center"><img src="docs/assets/chart-code.svg" alt="Bar chart of lines per crate: 118,310 lines in total, 110,236 Rust and 8,074 Kotlin." width="100%"/></p>

118,310 lines: 110,236 in the 17 Rust crates (including GLSL shaders and JavaScript preludes)
and 8,074 in the Kotlin app, not counting tests.

## Testing

| Suite | Result |
| :--- | :--- |
| `cargo test --release --workspace --no-fail-fast` | **717 passed, 0 failed** (147 suites, 2 ignored live-network tests) |
| html5lib tokenizer / tree construction | 7,028 / 7,028 and 1,673 / 1,673 |
| test262 language / built-ins | 91.9% / 61.7% (see above) |
| Phone survey, 40 live sites | mean 40.5 on 37 comparable sites (see above) |
| Desktop harness, 27 live sites | mean 53.6 |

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
