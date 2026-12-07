# Nirvana Browser: handoff report

Status as of 2026-12-07. Everything below is committed and pushed to `main`.
Start by reading this file, then run the checks in "How to build and verify" before changing anything.

## 1. Project in one paragraph

A Rust browser engine (`crates/`) plus an Android app (`android/`, Kotlin views). Crates: `nirvana_html`, `nirvana_dom`, `nirvana_css`, `nirvana_style`, `nirvana_layout`, `nirvana_gfx`, `nirvana_font`, `nirvana_js` (Boa 0.22), `nirvana_net` (ureq), `nirvana_adblock`, `nirvana_android` (JNI library `nirvana_engine`, main file `crates/nirvana_android/src/engine.rs`) and `nirvana_harness` (renders sites and scores them against Chrome).

## 2. Rules to keep

- Commit or push only when the owner asks.
- Never try to get past bot detection or CAPTCHAs. Sites that answer 403/405/202 to the engine (guardian, arstechnica, stackoverflow, sometimes amazon.in) stay blocked.
- Keep wording honest in the UI (for example the results page says "Results from DuckDuckGo").
- The owner prefers light colours. Pages render in the light scheme.
- On the phone: the owner's search engine preference is BRAVE. Restore it after any test that changes it. Don't drive the phone while the owner is using it.

## 3. How to build and verify

```
cargo test --release --workspace            # 442 tests, all passing at handoff
cargo build --release -p nirvana_harness
./target/release/nirvana-harness.exe shot <url|file.html> out.png 412 900
./target/release/nirvana-harness.exe run --label NAME --timeout 45 [--reuse-reference]
```

- `run` writes `harness/out/report.html`, `results.json`, `history.csv` and `sites/<site>/{nirvana,reference,diff}.png`.
- Harness debug switches (environment variables, all for `shot`):
  - `NIRVANA_JS_LOG=1` prints page script errors.
  - `NIRVANA_JS_EVAL="<js expression>"` prints the result of an expression after load. Very useful for finding why a page breaks.
  - `NIRVANA_NO_JS=1` turns scripts off, for A/B comparisons.
  - `NIRVANA_PROFILE=1` prints timings: navigation fetch, each page script, script waves, slow timer callbacks (with their source), and each harness timer step.
- **Scoring caveat:** Chrome references change between runs on some sites (Wikipedia app banner, Bing, Flipkart, DuckDuckGo, news sites). Compare only against the same `reference.png`, or use `--reuse-reference`.
- **Android library:** set
  `CC_aarch64_linux_android=C:\Users\aryan\.mozbuild\android-ndk-r30\toolchains\llvm\prebuilt\windows-x86_64\bin\aarch64-linux-android24-clang.cmd` and `AR_aarch64_linux_android=<same dir>\llvm-ar.exe`.
  Then run `cargo build --release -p nirvana_android --target aarch64-linux-android` and copy the `.so` to `android/app/src/main/jniLibs/arm64-v8a/`.
- **App:** `cd android; ./gradlew.bat :app:assembleDebug :app:testDebugUnitTest`.
- **Phone:** adb is at `%LOCALAPPDATA%\Android\Sdk\platform-tools\adb.exe`; the screen is 1080×2400. Prefs are in `shared_prefs/nirvana_prefs.xml` (`search_engine`).

**Done:** the Android `.so` (`28.3 MB`) and debug APK (`63.0 MB`) have been rebuilt with all JavaScript, font, inline-fragment, RTL, `position: fixed`, and `display: contents` Grid fixes, installed on the phone (`10BD7A1MFJ0003F`), and published in GitHub Releases (`v0.2.0-alpha`).

## 4. Done this round

### Score

The harness score went from **36.5 → 38.5 → 40.9 → 41.4** (26 scored sites, `--reuse-reference`). Latest round: Rust Book 75.1, MDN 47.7, GitHub 36.3 (ES modules), Bing no longer times out. Biggest jumps: **BBC News `4.9 → 39.8`**, **The Rust Book `24.3 → 50.1`**, **example.com `21.1 → 74.1`**, **YouTube `77.0 → 80.3`**, **GNU.org `17.5 → 21.0`**, **MDN `27.1 → 30.5`**. **427 Rust tests** passing across 119 suites.

### App (Kotlin)

- New loading bar: `ui/chrome/LoadProgressBar.kt`.
- Native video player: `ui/media/VideoPlayerDialog.kt`. Tapping a `<video>` plays it.
- Redesigned search results page with site logos, breadcrumbs and correct text decoding, in `data/BrowserModels.kt`. Tests are in `SearchTextTest.kt`.
- Fixed the blank results page by calling `render()` after `loadHtml`.

### Engine: JavaScript (`crates/nirvana_js`)

- **Real `fetch()` and `XMLHttpRequest`** (`src/net.rs`, `src/net_prelude.js`).
  - Requests run on worker threads. Responses are delivered by `JsRuntime::pump_network()`, which also runs on every timer step.
  - Cookies are sent and stored only for same-origin requests.
  - Limits: 12 requests in flight, 400 per page, 16 MB per body.
  - The engine routes every request through the ad blocker and the CSP gate (`install_js_request_filter` in engine.rs).
  - Supporting change: `HttpHandler::request` (any method, any body) was added in `nirvana_net/src/http.rs`.
- **DOM layer** (`src/dom/dom_prelude.js` and `src/dom/extras.rs`).
  - Every node wrapper now has a real prototype chain (`HTMLElement`, `Element`, `Node`, `EventTarget`), so `instanceof` and page polyfills work.
  - New element APIs: insertAdjacentHTML/Element/Text, append, prepend, before, after, replaceWith, replaceChildren, the element-sibling getters, getAttributeNames, toggleAttribute, reflected attributes, a `dispatchEvent` with capture and bubble phases, click(), offset/client sizes, Event subclasses, createTreeWalker, and a detached `createHTMLDocument`/`DOMParser`.
  - New document properties: `document.currentScript`, visibilityState and fonts.
  - Plus many window/navigator stubs.
- Boa's `annex-b` feature is enabled: `String.prototype.substr`, `escape` and the other legacy web methods now exist.
- Script errors (including timer callbacks) are now logged. Module and JSON scripts are skipped.
- Tests are in `crates/nirvana_js/tests/dom_prelude_test.rs` (12 tests) and `crates/nirvana_gfx/tests/canvas2d_test.rs`.

### Engine: CSS, fonts, layout, paint

- Styles added by scripts during load now apply (stylesheets are rebuilt after load scripts).
- `<link disabled>` and `rel="alternate stylesheet"` are no longer applied (needed for mdBook theme switching).
- CSS `light-dark()` uses its light value.
- The `font:` shorthand now works when the family is `var(...)`. This fixed the italic, wrongly sized URLs on Brave Search.
- Fonts for Chinese/Japanese/Korean, Arabic, Hebrew, Indic scripts and Thai load on demand when a page uses those characters (`nirvana_font/src/registry.rs`, `ensure_script_fallbacks`).
- Chinese/Japanese text no longer gets fake spaces between characters (`block_flow_text.rs`).
- `opacity` now applies to SVG icons, images and background images.
- Icon fonts (Font Awesome and similar) are fetched before text fonts. Up to 12 web fonts per page within 1.5 s.
- From earlier in this round:
  - lazy-image hydration (`nirvana_html/src/lazy_media.rs`);
  - `line-clamp`;
  - a flex min-width fix;
  - `nowrap` atomic inlines;
  - list markers only for `display: list-item`;
  - an image downscale to 2048 px;
  - higher image budgets.

## 5. Work left, in priority order

Done since the last handoff: ES module scripts (with import maps and `modulepreload`), Canvas 2D (`nirvana_js/src/dom/canvas_prelude.js` records commands, `nirvana_gfx/src/canvas2d.rs` rasterises them each frame), `color-mix()` (also with `var()` arguments), `@container` queries (evaluated against the viewport) and `@supports not (...)`.

1. **JavaScript still missing:**
   - Web Workers (constructor throws `NotSupportedError`);
   - WebSocket (always fails);
   - Canvas pixel read-back: `getImageData` returns transparent pixels and `toDataURL` returns `data:,`; WebGL returns `null`;
   - Players that need JavaScript (YouTube) don't play. Plain `<video>` files do, through the native player.
2. **CSS still missing:** real container sizes for `@container` (needs layout before style), separate shadow DOM trees (`attachShadow` currently returns the host element itself).
3. **Remaining lower-scoring sites:** see `harness/out/report.html` after a run; `gnu.org`, `archive.org`, `old.reddit.com`, `en.wikipedia.org` and `info.cern.ch` were the lowest.
4. **Brave results:** verify snippet line wrapping on live phone results.

## 6. Notes from debugging this round

- **jQuery 3.x wiping the page.** jQuery calls `document.implementation.createHTMLDocument("").body.innerHTML = ...` at startup. If that returns the live document, the page body is wiped. It now returns a detached document. Keep it that way.
- **Bisecting a page.** To find which script breaks a page:
  1. Mirror the page and its scripts into a folder.
  2. Serve it with `python -m http.server 8765 --bind 127.0.0.1`.
  3. Remove one `<script>` at a time and check with `NIRVANA_JS_EVAL`.
- **Element-only properties.** Element-specific properties (`options`, `elements`, `submit`, `width`…) are defined only on the matching element prototypes. Don't put them on every `HTMLElement`, because scripts test `if (el.options)`.
- **Throwing constructors.** Don't define throwing constructors for APIs that pages feature-detect and then construct (AudioContext, PerformanceObserver…). Either implement a harmless no-op or leave it undefined.
