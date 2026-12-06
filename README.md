<div align="center">

<img src="docs/assets/nirvana-hero.svg" alt="Nirvana Browser Engine: a web engine written from scratch in Rust" width="100%"/>

<br/>

[![Rust 2024](https://img.shields.io/badge/Rust-2024_edition-b7410e?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
[![Tests](https://img.shields.io/badge/tests-404_passing-2f855a?style=flat-square)](#testing)
[![html5lib](https://img.shields.io/badge/html5lib-8%2C701%2F8%2C701-2f855a?style=flat-square)](#what-is-actually-ours)
[![Chrome match](https://img.shields.io/badge/visual_match_vs_Chrome-36%2F100-c05621?style=flat-square)](#how-close-is-it-to-chrome)
[![Platform](https://img.shields.io/badge/platform-Android_arm64-3b5bdb?style=flat-square&logo=android&logoColor=white)](android)
[![License](https://img.shields.io/badge/license-source--available-6b7280?style=flat-square)](LICENSE)
[![Instagram](https://img.shields.io/badge/@viro.coder.aryan-E4405F?style=flat-square&logo=instagram&logoColor=white)](https://www.instagram.com/viro.coder.aryan/)
[![Website](https://img.shields.io/badge/website-web.arivna.com-2f6fd0?style=flat-square)](https://web.arivna.com)

**[Website](https://web.arivna.com)** · **[Status](#status-in-one-paragraph)** · **[What's ours](#what-is-actually-ours)** · **[Architecture](#architecture)** · **[Chrome comparison](#how-close-is-it-to-chrome)** · **[Build](#building)** · **[Roadmap](#roadmap)** · **[License](#license)**

</div>

---

## Status in one paragraph

Nirvana is a browser engine I am writing from the ground up: it parses HTML, builds a DOM,
runs the CSS cascade, lays out boxes and paints pixels with its own code, and it ships inside
an Android browser app. It is **not** a wrapper around Android WebView, Chromium, WebKit or
Gecko. It is also **not** ready to replace your browser: measured against Chrome on 27 real
sites, pages currently match **36 out of 100** on average. Simple, well-structured pages look
close; heavy sites (GitHub, BBC) still look badly wrong. Everything below is measured in this
repository, and the numbers are what they are.

## What is actually ours

A browser is many subsystems. Some are written here from scratch; for others the engine uses
well-known Rust libraries, the same way Firefox uses outside libraries for fonts and images.
This table is the honest split.

| Layer | Written here | Library used | Notes |
| :--- | :---: | :--- | :--- |
| HTML tokenizer + tree builder | ✅ | — | Passes **all 7,028** html5lib tokenizer tests and **all 1,673** tree-construction tests |
| DOM | ✅ | — | Arena tree with typed `NodeId`s |
| CSS tokenizer + parser | ✅ | — | Shorthands, `var()`, `@media`, typed `calc()`/`min()`/`max()`/`clamp()` |
| Style cascade | ✅ | — | Specificity, inheritance, spec user-agent stylesheet |
| Layout: block, inline, flex, table, positioning | ✅ | — | Margin collapsing per CSS 2.1, meta viewport |
| Layout: CSS Grid | | [`taffy`](https://github.com/DioxusLabs/taffy) | To be replaced with our own |
| Display list + painting order | ✅ | — | CSS 2.1 Appendix E stacking |
| Rasterizing (anti-aliased fills, gradients) | | [`tiny-skia`](https://github.com/RazrFalcon/tiny-skia) | Pure-Rust port of a Skia subset |
| SVG | ✅ | `tiny-skia` for drawing | Own parser and renderer: styles, gradients, clip paths, `<use>` |
| Fonts | ✅ matching | [`fontdue`](https://github.com/mooman219/fontdue), [`rustybuzz`](https://github.com/RazrFalcon/rustybuzz) | Font matching and fallback are ours; glyph rasterizing and shaping are not |
| Images (PNG/JPEG/WebP/GIF) | | [`image`](https://github.com/image-rs/image) | |
| JavaScript | DOM bindings ✅ | [`boa_engine`](https://github.com/boa-dev/boa) | The JS interpreter is Boa; the DOM and Web API bindings are ours |
| Networking + TLS | HTTP layer ✅ | [`ureq`](https://github.com/algesten/ureq), `rustls` (Android), OS TLS (Windows) | `rustls` uses `ring`, which contains C and assembly for cryptography |
| Ad and tracker blocking | ✅ | — | Parses uBlock/AdBlock-style filter lists |
| Android app (Kotlin) | ✅ | AndroidX | Tabs, reader view, find-in-page, themes |
| Test harness (vs Chrome) | ✅ | — | Talks to headless Chrome over the DevTools Protocol with its own WebSocket client |

13 of the 14 crates are compiled with `#![forbid(unsafe_code)]`. The exception is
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
        JS["nirvana_js<br/>DOM + Web APIs on Boa"]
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

<p align="center"><img src="docs/assets/chart-fidelity.svg" alt="Bar chart of per-site visual match with Chrome. Highest: youtube.com 80.4, go.dev 69.2, kubernetes.io 61.9. Lowest: bbc.com 9.5, github.com 9.1. Overall 36.3." width="100%"/></p>

How to read this: a score in the 50s to 80s means the page structure, text and colours
largely line up. Scores under 25 mean a page that looks clearly different: wrong layout,
missing images, or content in the wrong place. Three sites (The Guardian, Ars Technica,
Stack Overflow) refuse the engine's requests outright with HTTP 403/405 and are not scored.
The engine does not disguise itself as Chrome to get past that.

<p align="center"><img src="docs/assets/chart-progress.svg" alt="Line chart of overall visual match per harness run, rising from 27.1 with the old parser to 36.3 after the SVG, font and calc work." width="100%"/></p>

Each fix is checked against this score before it lands. The latest run dipped by 0.2 because
amazon.in started loading (it was blocked before) and scored low, pulling the average down;
the sites that were scored in both runs went up.

## Codebase

<p align="center"><img src="docs/assets/chart-code.svg" alt="Bar chart of lines of source per crate. nirvana_html 6,414; nirvana_android 6,207; Kotlin app 5,775; nirvana_layout 4,705; nirvana_gfx 4,603. 46,531 lines in total." width="100%"/></p>

```
crates/
  nirvana_html      HTML5 tokenizer and tree builder
  nirvana_dom       DOM tree
  nirvana_css       CSS tokenizer, parser, calc()
  nirvana_style     cascade and computed styles
  nirvana_layout    block, inline, flex, table, grid, positioning
  nirvana_font      font matching, fallback, text runs
  nirvana_gfx       display list, painting, SVG, images
  nirvana_js        DOM and Web API bindings for the Boa JS engine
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
| `cargo test --workspace` | **404 passed, 0 failed** |
| html5lib tokenizer | **7,028 / 7,028** (4 skipped: tests for invalid lone surrogates, which Rust strings cannot hold) |
| html5lib tree construction | **1,673 / 1,673** |
| Live 100-site load test (`top_100_sites_test`, ignored by default) | Checks that 100 real sites load and render **without crashing**. It does not measure how correct they look; the Chrome harness above does that. |

## Roadmap

```mermaid
flowchart LR
    A["✅ Done<br/>Spec HTML parser<br/>CSS cascade, calc()<br/>margin collapsing<br/>SVG, font matching"]
    B["🔨 Now<br/>Fix the worst sites<br/>(GitHub, BBC, Amazon)<br/>percentage heights"]
    C["⏭️ Next<br/>Own Grid layout<br/>(replace taffy)<br/>own image decoders"]
    D["🔭 Later<br/>Own rasterizer<br/>Own text shaping<br/>Own JS engine"]
    A --> B --> C --> D
    style A fill:#e8f8ef,stroke:#7fd1a0,color:#1f2937
    style B fill:#eef5ff,stroke:#84b9f3,color:#1f2937
    style C fill:#f3f0ff,stroke:#b6a8f2,color:#1f2937
    style D fill:#fff6ec,stroke:#f3c38f,color:#1f2937
```

The long-term goal is to replace each library in the table above with engine code, one at
a time, keeping the Chrome-match score as the guard against regressions.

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
