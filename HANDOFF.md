# Nirvana Browser Engine — Handoff Report

## Latest status (31 December 2026, work resumed; six threads run in parallel)

Other threads write their notes in `docs/handoff/<area>.md` (JS engine, languages, dead code, errors and tests, page-load speed). This file is the browser rendering thread's.

- **Round 61** (browser rendering, 1 Jan 2027): SVG `<text>` draws (it drew nothing, so chart axis labels, titles and d3 charts were blank). `nirvana_font::text_path` turns a shaped run into glyph outlines, and `svg.rs` (`lay_out_text`, `paint_text_runs`) places them by `x`/`y`/`dx`/`dy` (with `em`), `<tspan>` pieces in order and in their own paint, `text-anchor`, `dominant-baseline`, transforms (rotated labels) and fill/stroke like any shape. Inline SVG text takes the page's font (the builder passes `font-*` to the outer `<svg>` and wherever page CSS changes them). `content-visibility: hidden` on an `<svg>` skips its contents. `align-content: space-evenly` spreads grid rows and flex lines evenly (it acted as space-around), and `align-content: start` no longer stretches grid rows. Full suites +15 (3 losses come from main's JS round 41: stretch-flex-item-checkbox/radio-input, contain-size-064); css-grid 470 → 476 on today's main. The errors-and-tests thread landed its own SVG text drawing (0f52df3) minutes before this round; this round's version replaced its `render_text` and `Font::text_outline` because it also handles `em` in `dy` (d3 writes `dy="0.71em"`), `dominant-baseline`, `letter-spacing`, per-glyph font fallback and the page's font, and its 3 tests still pass beside this round's 4.
- **Round 60** (browser rendering, 1 Jan 2027): a float met after a forced line break stays in its inline run and is placed on its own line (it was hoisted to the top of the block), and `children_flow_inline` lets floats sit among inline content. line-clamp cuts the floats it keeps at the clamped block's content edge. Buttons, text fields, colour wells, list boxes, text areas, meters and progress bars fall back to their primitive look when the page styles their background or border (CSS UI 4 §5.2.2, `devolvable_widget` in `nirvana_style::compute`); check boxes, radios, sliders and drop-down selects keep their native look. A meter or progress bar in its primitive look still draws its value (`native_controls::primitive_value_bar`). The new native widgets on main had ignored author styles, which had cost 137 reftests. Reftests 5,859 → 6,049 on today's main. floats-placement-vertical-004 was an accidental pass (its reference now renders right). The installable APK of main comes from the "Android APK & UI screenshots" workflow (artifact `nirvana-apk`).
- **Round 59** (browser rendering): `ch`, `ex`, `cap` and `ic` are measured from the element's own face (`nirvana_font::font_units`, cached per face choice in `nirvana_style::font_units`); they were a 0.5em guess. `line-clamp` (`crates/nirvana_layout/src/line_clamp.rs`): the ellipsis follows the last whole word that fits (a run it pushes off takes its inline boxes and their abspos children with it), and it is drawn in the style of the block whose line it ends. `line-clamp: auto` clamps to `height` as well as `max-height`, never under `min-height`; it can clamp between blocks of their own formatting context (no ellipsis there), counts the end padding, border, margin and set height of the nested blocks a line sits in, and shows nothing when no line fits. A hidden last child's bottom margin no longer stays collapsed into its parent (`LayoutBox::own_margin_bottom`). A plain inline box's vertical padding no longer adds to its block's height. Reftests 5,900 → 5,987 (line-clamp 240 → 261). The two dialog-backdrop container-query tests that fail also fail on main before this round.
- **Round 58** (browser rendering): tables built from `display: table-*` elements follow CSS 2.1 §17.2.1. Stray content in a row gets an anonymous cell, and stray content in a table or row group gets an anonymous row. `table-caption`, `table-column` and `table-column-group` are recognised (a column makes no box but its width sizes the column). Table columns now measure text in its own font and `white-space` (they used a default 14px face), so `nowrap` text sets a column's minimum. Reftests 5,863 → 5,900; lists 729 → 738. The wide-table tests that overflow the page stay failing on purpose: the phone layout fits wide tables to the screen (`mobile_viewport` `contain_wide_tables`).
- **Round 57 merged** (browser rendering): documents served as XHTML are parsed as XML (`crates/nirvana_html/src/xml_parser.rs`, `parse_xhtml_document`), plus the layout fixes that this exposed:
  - Column flex containers are as wide as their widest item; growing columns honour `min-height`/`max-height`; `flex-basis: auto` takes only a fixed `height`.
  - A wrapped atomic inline starts its line where the line above ends.
  - Border rings paint on whole device pixels (backgrounds keep layout positions).
  - Auto table layout: percentage columns take their share first; a spanning cell widens auto columns first.
  - An auto-width inline-block is never narrower than its min-content width; size-contained boxes measure as empty.
- **Speed**: the scroll benchmark (`performance_bench_test`, carousel + 20 scroll frames, callgrind) went from 2.50G to 1.27G instructions:
  - `crates/nirvana_glyph` (new): fontdue 0.9.5's outline and raster code (MIT), without `unsafe`, building each glyph's outline on first use instead of all outlines at parse time. `nirvana_font` uses it instead of fontdue. Coverage matches fontdue within one step (tested).
  - The implicit fallback fonts are parsed only when a character needs them.
  - Circular corners take a one-square-root path in `Radii::inside_distance`.
- Scores: layout reftests 5,807 → 5,861; flexbox 561 → 581; lists 726 → 729; cssom 3,436 → 3,441. Workspace tests 3,600 pass, 0 fail.
- Accepted losses (earlier accidental passes, now that XHTML style sheets apply): `margin-em-inherit-001.xht` (1 px font-descent difference) and `line-clamp-033.html` (line-clamp counts lines by position, so a zero-height line merges with the next; needs line indices from inline layout).
- Detailed per-round notes: `/mnt/project-files/.task-notes/cmsg_01GVAKWRoGJo7daSmGEtrbJwGKJnbt23YFjBeuXy2Z34Y7/working-notes.md` (project files).

---

**Updated:** 2026-12-16 (**Bug-Fix Scale-Up Phases 1–5/5 COMPLETE — +40,016 Non-Test LOC over 571,546 Baseline → 611,562 Non-Test / 697,382 Total LOC**)
## JS engine (`priti12`) status, paused 2026-12-19

Work is paused at Aryan's request until he resumes it (planned for the following Friday).
Last JS engine round on main: Round 34 (`5e752a1`). Nothing unfinished is outstanding; Round 35 had not started.

- **test262 (Dec 18):** language 23,914 / 23,979; built-ins 23,791 / 23,908; intl402 3,420 / 3,421; annexB 1,060 / 1,086. The `Atomics.waitAsync/waiterlist-block-indexedposition-wake` pair fails on Round 33 code too when run alone (timing).
- **Other checks:** workspace 3,399 pass with 1 known fail (`print_to_pdf_test` Hindi glyphs, browser side); `tools/realworld` 19/19 match Node; callgrind empty program 17.19M instructions, dperf 1,726M, ifperf 5,319M.
- **Round 34:** ICU-style word segmentation with dictionaries (`src/intl/dictbreak.rs`, data from `tools/gen_intl_dict_data.mjs`), O(1) shared string appends (`AppendBuf` in `value.rs`), faster compile (memoized free-variable walk, indexed scopes), cached Intl lookups.
- **Next step when work resumes:** JS function call overhead (about 120 ns per call vs about 12 ns in Node: `prepare_call`, `push_frame`, `take_call_args`). Working notes: `.task-notes/cmsg_01GVAKWRoGJo7daSmGEtrbJw2aTv5x5XYybDyJiwCp5mit/working-notes.md` in the project files.


**Verification status:**
- **Bug-Fix Phase 1/5 (`nirvana_net::search_engine` + JNI + Android Search Pipeline):** `search_engine_test` **26/26** (`--release`), `cargo clippy -p nirvana_android --no-deps` (`exit 0`), Android Gradle (`BUILD SUCCESSFUL`).
- **Bug-Fix Phase 2/5 (`nirvana_layout::mobile_viewport` + `NirvanaEngine` + `NirvanaView` Axis Lock):** `mobile_viewport_test` **26/26**, `mobile_containment_e2e_test` **2/2**, `abspos_static_position_test` **6/6**, `cell_align_flex_start_test` **18/18**, `line_clamp_test` **10/10**, `sticky_relative_test` **7/7**, `table_width_test` **6/6**, `tap_interaction_test` **5/5**, `element_scroll_test` **18/18**, `m6_phase2_css_layout_woff2_stacking_test` **19/19**, `performance_bench_test` **3/3**, `scroll_test` **1/1**, `meta_viewport_test` **7/7**, Android Gradle (`BUILD SUCCESSFUL`).
- **Bug-Fix Phase 3/5 (`nirvana_android::smooth_scroll_sched` + `engine.rs` + `NirvanaView.kt`):** `smooth_scroll_sched_test` **27/27**, `css_animation_test` **30/30**, `compositor_test` **11/11**, `loading_metrics_test` **7/7**, `interactive_e2e_test` **1/1**, Android Gradle (`BUILD SUCCESSFUL`).
- **Bug-Fix Phase 4/5 (`nirvana_media::streaming_resilience` + `nirvana_gfx::safe_image_decode` + `mse_jni.rs` + `engine.rs` + `VideoPlayerDialog.kt`):** `streaming_resilience_test` **26/26**, `safe_image_decode_test` **27/27**, `css_animation_test` **30/30**, `render_cache_test`, `render_fidelity_test`, `cargo clippy -p nirvana_media -p nirvana_gfx -p nirvana_android --no-deps` (`exit 0`), Android Gradle (`BUILD SUCCESSFUL`). Wires OOM-safe header-first image decompression bomb blocking + animated frame capping into all 6 `NirvanaEngine` image decode paths, hardens `mse_jni.rs` with `MseStreamBoundsValidator` + per-reader `MseSwitchStateRegistry`, and moves `VideoPlayerDialog` `blob:` materialization off the Android UI main thread.
- **Bug-Fix Phase 5/5 (`nirvana_android::runtime_health_guard` + `engine.rs` + `jni_api.rs` + `NirvanaEngine.kt` + Workspace Dead-Code Elimination):** `bugfix_5phase_e2e_test` **18/18** (`--release`), `nirvana_webgl` **9/9**, `cargo clippy --workspace --all-targets` (`exit 0`, **0** `dead_code`/`unused_*` warnings across all 27 crates), Android Gradle (`BUILD SUCCESSFUL`). Wires live `UnifiedRuntimeHealthHub`, `SitePolicyResolver`, `RuntimeMitigationLedger`, 4-pillar invariant checks, and `nativeGetRuntimeHealthJson` JNI telemetry, and removes all remaining dead/unused symbols across `nirvana_android`, `nirvana_layout`, `nirvana_css`, `nirvana_style`, `nirvana_gpu`, `nirvana_storage`, `nirvana_webgl`, and `priti12`.
- **All 19 Prior 550K Scale-Up `--release` Integration Suites (16 crates):** **0 failed** across every Phase 1–10 suite (`ssa_regalloc_test` 24/24, `wasm_simd_gc_test` 26/26, `container_scroll_anim_test` 26/26, `typed_om_houdini_test` 28/28, `wgsl_compiler_test` 27/27, `webgpu_device_test` 32/32, `webrtc_transport_test` 30/30, `av_codecs_pipeline_test` 26/26, `intl_shaping_bidi_test` 26/26, `privacy_shield_test` 24/24, `rich_edit_selection_test` 24/24, `forms_custom_elements_test` 23/23, `runtime_polish_test` 28/28, `grid_subgrid_tables_test` 26/26, `pdf_reader_renderer_test` 24/24, `texture_atlas_glyphs_test` 26/26, `extensions_mv3_test` 26/26, `vault_fts_history_test` 29/29, `platform_services_hub_test` 25/25)
- **GitHub CI Clippy Check (`cargo clippy --workspace --all-targets`):** **`exit 0`** (0 errors across all 27 crates; 0 warnings in all new Phase 1–10 files)
- **Android Gradle QA (`:app:compileDebugKotlin :app:testDebugUnitTest --no-daemon`):** **`BUILD SUCCESSFUL`** (`exit 0`)
- **Non-Test Source LOC:** **611,562 LOC** (`596,322` Rust `src/` + `8,687` Kotlin `main/` + `6,553` Shaders/Preludes — **+40,016 non-test LOC** added across Bug-Fix Phases 1–5 over the `571,546` baseline; **+187,140 non-test LOC** total since `424,422`; **697,382** grand total LOC incl. `85,820` test LOC)
- **200-Site Harness Catalog (`M-07`):** [harness/sites.txt](harness/sites.txt) expanded to **200 unique valid `https://` websites** across 12 categories (`0` duplicates, `0` slug collisions).
- **Phase 1–5 Engine Wiring (Zero Dead Code, `#![forbid(unsafe_code)]` on all new safe modules):** All 8 production crates (`nirvana_wasm`, `nirvana_webgl`, `nirvana_workers`, `nirvana_sw`, `nirvana_media`, `nirvana_a11y`, `nirvana_devtools`, `nirvana_ipc`) + `nirvana_storage`/`nirvana_pdf` wired into `NirvanaEngine` (`WebPlatformRuntime`, `MediaA11yPdfBridge`, `BrowserUxBridge`) and JNI (`nativeGetTalkBackTreeJson`, `nativeDispatchDevToolsRpc`, `nativeGetBrowserUxStatusJson`), alongside Phases 1–4 (`DiskResourceCache`, `DnsPrefetchCache`, `NavigationProgressTracker`, `WebVitalsTracker`, `DiagRingBuffer`, `CompositorSharedState`, `PinchZoomController`, `ScrollAnchorTracker`, `BfCacheStore`, `IdleCallbackScheduler`, `ImeController`, `PointerEventDispatcher`).

---

## 0. 15-Phase 300K LOC Scale-Up Progress (`196,087 → 335,586 LOC` — 100% COMPLETE)

- **Phases 1–11 [DONE — 297,155 Total LOC, 0 gap]:** `nirvana_wasm`, `priti12` Tier-2 SSA JIT, Incremental GC + 30-locale CLDR `Intl`/DurationFormat/IANA TZ, `nirvana_workers` + `SharedArrayBuffer`/`Atomics`, `nirvana_storage` IndexedDB/B+Tree/CacheStorage/OPFS, `nirvana_sw` Service Workers + Push/Sync/NavigationPreload, `nirvana_webgl` WebGL 1.0 + Cubemaps/Stencil/Validator, CSS Layout v2 + Selectors 4/Cascade Layers/Fragmentation, Pan-Indian 9-script shaping + `ttcf` + Animated WebP + AVIF + W3C Filters + Vulkan GPU Backdrop-Blur SPIR-V, Streaming HTML5 + `Range`/`Selection`/`CustomElements`/Shadow DOM + `crypto.subtle`, and Sovereign Networking/Security (DoH, QUIC/HTTP/3/QPACK, CHIPS/HSTS/SRI/CSP3/CORS/SSE, uBO cosmetic/scriptlet rules).
- **Phase 12/15 [DONE — +10,895 LOC (`crates/nirvana_media`)]:** Full Media Engine (`#![forbid(unsafe_code)]`): RFC 8216 HLS M3U8 + ISO/IEC 23009-1 DASH MPD + EWMA/BOLA ABR (`hls_dash.rs`), pure-Rust ISO-BMFF/fMP4 & WebM/EBML MSE `MediaSource`/`SourceBuffer` (`mse.rs`), WebVTT/SRT/TTML timed-text subtitles (`subtitles.rs`), and W3C Web Audio API 128-sample DSP graph + Cooley-Tukey radix-2 FFT `AnalyserNode` + `MediaSession` + PiP (`web_audio.rs`) — `16/16` tests pass.
- **Phase 13/15 [DONE — +8,828 LOC (`crates/nirvana_a11y` + `crates/nirvana_pdf`)]:** Accessibility, Rich Forms & Print-to-PDF (`#![forbid(unsafe_code)]`): W3C ARIA 1.2 + HTML-AAM + AccName 1.2 (`aria.rs`), `AxTree` tab order + hit-testing + Android TalkBack `AccessibilityNodeInfo` JSON export (`tree.rs`), HTML5 Constraint Validation + form encoding (`forms.rs`), and pure-Rust PDF 1.7 Writer (`writer.rs`) + direct `DisplayList -> Multi-Page PDF 1.7` exporter (`renderer.rs`) — `18/18` tests pass.
- **Phase 14/15 [DONE — +11,083 LOC (`crates/nirvana_devtools`)]:** Built-in DevTools (`#![forbid(unsafe_code)]`): RFC 8259 JSON (`json.rs`), loopback RFC 6455 WebSocket server + `/json/list` & `/json/version` (`ws_server.rs`), 6 JSON-RPC 2.0 domains (`DOM`, `CSS`, `Runtime`, `Console`, `Network` + HAR 1.2, `Performance`/`Profiler` in `domains.rs`), and `InspectorViewModel` + self-contained HTML5 Inspector UI (`inspector_ui.rs`) — `29/29` tests pass.
- **Phase 15/15 [DONE — +9,325 LOC (`crates/nirvana_ipc`) → 335,586 Total LOC]:** Multi-Process Tab Isolation & Browser UX (`#![forbid(unsafe_code)]`): `NIPC` CRC-32 framed binary IPC + `TileRingBuffer` + duplex `IpcChannel` (`protocol.rs`), `ProcessManager` site-isolation affinity + watchdog + automatic Tab Crash Recovery (`isolation.rs`), resumable HTTP `Range` Downloads Manager (`downloads.rs`), Readability-style `ReaderModeExtractor` + Unicode `FindInPageEngine` (`reader_find.rs`) — `22/22` tests pass.

---

## 1. Current Verified State (12 December 2026)

| Metric | Verified Value | Source |
|---|---|---|
| Git history | **254 commits** (`HEAD 955aae3` + local P0 fixes) | `git rev-list --count HEAD` |
| Rust LOC (all `.rs` / `src/` only) | **190,853** total / **160,295** `src/` | direct `crates/` scan |
| Non-test `src/` panic points | **326** (`nirvana_android`: **0**, `nirvana_style`: **0**, `nirvana_net`: **0**, `nirvana_html`: **0**, `nirvana_layout`: **0**, `nirvana_css`: **1**; remaining: `priti12`: 239, `nirvana_shader`: 57, `nirvana_gpu`: 15, `nirvana_gfx`: 5, `nirvana_font`: 4, `nirvana_js`: 2, `nirvana_harness`: 2, `nirvana_core`: 1) | direct `src/` AST/regex scan (excluding `#[cfg(test)]`) |
| `unsafe_code` policy | **14 / 17** crates `#![forbid(unsafe_code)]`; **3** isolated exceptions: `nirvana_android` (JNI + `catch_unwind`), `nirvana_gpu` (Vulkan FFI), `priti12::jit::exec_mem` (`unsafe_code = "deny"` on rest of `priti12`) | `Cargo.toml` + `crates/*/src/` |
| Automated tests | **1,400 passed, 0 failed, 3 ignored** (207 suites) + Android unit tests pass | `cargo test --release --workspace` + Gradle |
| html5lib conformance | **7,028 / 7,028** tokenizer + **1,673 / 1,673** tree construction (**100%**) | `README.md` |
| test262 conformance (`priti12`) | **96.6%** language (`23,011 / 23,832`), **99.0%** built-ins (`23,665 / 23,897`), **100%** `Temporal` (`4,626 / 4,626`), **0** crashes | `README.md` |
| `priti12` speed (21 workloads) | **6.79×** Boa, **0.64×** V8 `--jitless`, **0.21×** full V8 JIT (beats full V8 JIT on `01_fib`, `10_sort`, `16_try_catch`; matches V8 on `13_typed_array` 6.7 ms vs 5.8 ms; x86-64 Windows/Linux + ARM64 baseline & Hot-Loop OSR TypedArray JIT) | `README.md` / `bench/RESULTS.md` |
| Phone survey (20 live sites, `I2217`) | Mean **49.0 / 100** (`66.8%` blocks, `83.0%` pixels), median load **4.0 s** (`scripts/phone_survey.py`) | `README.md` |
| Desktop harness (27 live sites) | Mean **53.3 / 100** (`73.2%` blocks, `89.5%` pixels) | `README.md` |
| CI & Fuzzing | `.github/workflows/ci.yml` (Rust clippy + release tests + Android Kotlin/unit tests) + 5 `cargo-fuzz` targets under `fuzz/` (`html_parse`, `css_parse`, `url_parse`, `js_eval`, `image_decode`) | `.github/workflows/ci.yml`, `fuzz/` |

---

## 2. P0 Fixes Landed in This Verification Pass

1. **Fixed GPU `styled_borders_match_cpu` failure** (`crates/nirvana_gpu/src/shaders/paint.frag:198`):
   - IEEE-754 reciprocal approximation in `along - period * floor(along / period)` flipped from `0` to `period` at exact integer dash multiples (`along == period == 17.625` at `(128, 10)`), causing `max diff 64`. Clamping the remainder back into `[0, period)` brought `styled_borders` and `styled_borders_scaled` down to **`max diff 1, 0 px > 1`**.
2. **Fixed `priti12` `deep_yield_star_recursion_throws_range_error` failure** (`crates/priti12/src/builtins.rs:3112`, `crates/priti12/src/yield_star.rs:123`):
   - Added address-checked fast path for unmodified `Generator.prototype.next` inside `yield_star_call`, avoiding redundant `call_v` → `with_native_depth` → `prepare_call` → `generator_next` native stack frames on recursive `yield*`. Restored `g(60)` while still throwing `RangeError` on `g(100000)`.
   - Silenced `dead_code` warning on `flush_icache` (`crates/priti12/src/jit/exec_mem.rs:112`).
3. **Hardened 26 production `unwrap()`/`expect()` sites**:
   - `crates/nirvana_android/src/engine.rs`: converted all 20 `Mutex::lock().unwrap()` / `into_inner().unwrap()` calls to poison-safe `.unwrap_or_else(|e| e.into_inner())` (`20 → 0`).
   - `crates/nirvana_style/src/{compute.rs,animation.rs}`: eliminated both production unwraps (`2 → 0`).
   - `crates/nirvana_css/src/{calc.rs,parser.rs,tokenizer.rs}`: eliminated 4 production unwraps (`5 → 1`).
   - Cleaned clippy warnings in `crates/nirvana_android/examples/{audit_100_sites.rs,wpt_reftest.rs}`.
4. **Added GitHub Actions CI & Fuzzing Infrastructure**:
   - `.github/workflows/ci.yml` (Rust clippy + release tests + Android Kotlin compile & unit tests).
   - `fuzz/` (`Cargo.toml`, `README.md`, 5 `cargo-fuzz` targets; excluded from workspace in `Cargo.toml`).
5. **Corrected stale documentation**:
   - Updated `README.md` test badge/table (`1,398 passed, 0 failed`) and honest `unsafe_code` count (`14 of 17` crates forbid `unsafe`, documenting `priti12::jit::exec_mem`).

---

## 3. P1 Production Upgrades Landed (12 December 2026)

1. **`priti12` Native JIT + Hot-Loop OSR TypedArray Engine (x86-64 Windows/Linux + ARM64 Android):**
   - Enabled Windows x86-64 JIT (`VirtualAlloc`/`VirtualProtect` + `extern "sysv64"` ABI bridge).
   - Added direct self-recursive native calls (`01_fib` `97.7 ms → 18.7 ms` in `bench_engines`, `2.9 ms` standalone; beats full V8 JIT), exact Lemire 64-bit magic-multiplier modulo (`ModConst`), and Hot-Loop OSR (`crates/priti12/src/jit/osr.rs`) with direct bounds-checked `Uint8Array`/`Int32Array`/`Uint32Array`/`Float32Array`/`Float64Array` loads/stores & liveness-aware exact deopt (`13_typed_array` `161.7 ms → 6.7 ms`, `20_sieve` `195.8 ms → 50.2 ms`).
   - Overall geometric mean jumped **`4.29× → 6.79×` Boa**, **`0.44× → 0.64×` V8 `--jitless`**, **`0.14× → 0.21×` full V8 JIT**; 2 new JIT test suites (`self_recursion_and_mod_const_match_interpreter`, `osr_typed_array_loops_match_interpreter`), `1200/1200` random programs passing.
2. **Android 1:1 Native Sharpness, Non-Blocking Scroll & Video Playback:**
   - `NirvanaView.kt`: fixed `RENDER_SCALE` `0.75f → 1.0f` (eliminating 1.33× bilinear blur and aligning 1:1 with Vulkan swapchain), moved `beginScrollGesture` off the UI main thread, and deferred `loopTick` `stepTimers` during active touch scroll/fling to eliminate scroll jank.
   - `InlineVideoLayer.kt`: added Chrome Mobile `User-Agent`, `Origin` header, 8s/12s HTTP timeouts, and `DefaultRenderersFactory.setEnableDecoderFallback(true)` matching `VideoPlayerDialog.kt`.
3. **Network Preload Scanner & Subresource Hang Elimination:**
   - `nirvana_net/src/http.rs`: lowered fast subresource timeout `8s → 4s` and stopped retrying timed-out `fast` subresources across alt-IP (eliminating 16-second dead-tracker stalls).
   - `nirvana_android/src/engine.rs`: wired `nirvana_html::scan_preload_hints` into Wave-1 parallel preloading and tightened Wave-1 cap `3.5s → 2.5s`.
4. **Spec-Exact Layout & SPA Unblockers (Fixed `sqlite.org`, `hi.wikipedia.org`, `bbc.com/news`, `bing.com`):**
   - `nirvana_layout/src/block.rs` & `inline.rs`: fixed squared `%` float containing-block width (`hi.wikipedia.org`), `pseudo_style` lookup for `::before`/`::after` `clear: both` clearfixes + floats nested inside inline elements (`sqlite.org` `32.2 → 68.2` content / `85.8` block), and out-of-flow `align_inline_children` vertical shift (`bbc.com/news`).
   - `nirvana_js`: fixed React 18 / Next.js hydration scheduler starvation (`RUNAWAY_TIMER_MS = 1200`, only blacklist forcibly aborted callbacks → BBC hero & thumbnail photos render live), added HTML5 `GlobalEventHandlers`/`WindowEventHandlers` on `window` (`bing.com` homepage wallpaper + search `0.1 → 66.5` content / `99.1` block!), and fixed HTML5 §13.3 rawtext `innerHTML` serialization for `<script>`/`<style>`.

---

## 4. Remaining Priority Next Steps

1. **P1 — Platform & SPA Completeness:** Web Workers (thread-backed `priti12::Vm`), IndexedDB (SQLite-backed), Android `AccessibilityNodeProvider` (TalkBack), and tab crash recovery UI.
2. **P2 — Performance & Conformance:** `priti12` Tier-2 JIT (property ICs, polymorphic calls, object/string ops) + incremental GC + multi-locale `Intl` (Indian locales priority), WebAssembly MVP, WebGL 1 subset over `nirvana_gpu`, CHIPS/HSTS/SRI enforcement, and public WPT dashboard.
3. **P3 — Multi-Process Isolation & Release Engineering:** `android:isolatedProcess="true"` renderer services, Widevine L3 `MediaDrm`/EME, DevTools v0, and OEM QA matrix.
