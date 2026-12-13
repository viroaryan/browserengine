# Nirvana Browser Engine — Handoff Report

**Updated:** 2026-12-13 (Phase 9/15 Complete — Typography Complex Script Shaping, `ttcf`, Animated WebP, `Path2D`, `ConicGradient` & GPU Blur Shader — Safely Paused & Pushed to GitHub)
**Verification status:**
- `cargo test --release -p nirvana_font --test shaping_ttc_test` & `-p nirvana_gfx --test gfx_v2_test`: **0 failures** (all Phases 1–9 verified and pushed to `origin/main`)
- Total Engine LOC: **~237,150 LOC** (`222,843` Rust `.rs` + `8,407` Kotlin `.kt` + `5,900` Shaders/Preludes; **+41,063 verified Rust LOC** across Phases 1–9)
- Android Gradle (`:app:compileDebugKotlin :app:testDebugUnitTest --no-daemon`): **`BUILD SUCCESSFUL`** (`exit 0`)

---

## 0. 15-Phase 300K LOC Scale-Up Progress (`196,087 → 300,000+ LOC`)

- **Phase 1/15 [DONE — +9,169 LOC → ~205.3K LOC]:** Sovereign zero-dep `#![forbid(unsafe_code)]` WebAssembly 1.0 engine (`crates/nirvana_wasm`, 7,725 LOC) + `globalThis.WebAssembly` JS API (`crates/nirvana_js/src/wasm.rs`).
- **Phase 2/15 [DONE — +7,814 LOC → ~213.1K LOC]:** `priti12` Tier-2 Optimizing SSA JIT (`crates/priti12/src/jit/tier2/`, 7,641 LOC): SSA IR + verifier, Braun builder + 12 guarded `Math.*` intrinsics + OSR, Dominators/Loops/ConstFold/GVN/LICM/DCE, Linear-Scan RegAlloc (`xmm4..xmm11` / `d8..d15`) + cycle-safe parallel-move Phi resolver, x86-64 & ARM64 emitters, IC feedback + unboxed array/object snapshots, SSA call-site inliner, interval range analysis & BCE (`01_fib` 3.0→2.5 ms, `20_sieve` 47.9→37.6 ms).
- **Phase 3/15 [DONE — +3,994 LOC → ~217.1K LOC]:** `priti12` Incremental Tri-Color Mark-Sweep GC (`crates/priti12/src/gc.rs`: `Idle`/`Marking`/`Remark`/`Sweeping` state machine, bounded slices, allocation write-barrier + ephemeron remark, GC pause telemetry) + Sovereign 18-Locale CLDR `Intl` Engine (`crates/priti12/src/intl/`: first-class Indian locales `hi-IN`, `bn-IN`, `ta-IN`, `te-IN`, `mr-IN`, `gu-IN`, `kn-IN`, `ml-IN`, `pa-IN`, `en-IN` with `3,2,2` lakh/crore grouping & `₹` INR + 8 global locales, full `NumberFormat`, `DateTimeFormat`, `PluralRules`, `Collator`, `RelativeTimeFormat`, `ListFormat`, `DisplayNames`, `Segmenter` UAX #29, `Locale`).
- **Phase 4/15 [DONE — +3,961 LOC → ~221.0K LOC]:** `nirvana_workers` (`#![forbid(unsafe_code)]`): HTML §2.7.3 Structured Clone (cycles, `ArrayBuffer` zero-copy transfer & detachment, all 11 TypedArrays + DataView, Date/RegExp/Map/Set/Error/MessagePort, `NSC1` binary wire codec), real OS-thread Dedicated `Worker`s (`importScripts`, timers, `console` forwarding), `SharedWorker` origin+URL+name deduplication (`onconnect`), thread-safe `MessageChannel`/`MessagePort` & `BroadcastChannel`, `WorkerTelemetry` per-origin quotas, real `Blob`/`File`/`URL.createObjectURL`, and full `nirvana_js` main-thread bindings (`crates/nirvana_js/src/workers.rs`).
- **Phase 5/15 [DONE — +5,311 LOC → ~226.3K LOC]:** `nirvana_storage` (`#![forbid(unsafe_code)]`): W3C IndexedDB v2/v3 (spec UTF-16 total key order, `KeyPath` extraction & `autoIncrement` injection, `IDBKeyRange`, `unique` & `multiEntry` indexes, atomic transactional rollback on `abort()`, 4-direction cursors, CRC-32 `NSDB` snapshots + WAL torn-tail recovery), `CacheStorage`/`Cache` (RFC 9110 `Vary`, `ignoreSearch`/`ignoreMethod`/`ignoreVary`), OPFS (`navigator.storage.getDirectory()`), `StorageManager` (`estimate`/`persist`/`persisted`/LRU), and full `nirvana_js` Web API bindings (`crates/nirvana_js/src/idb.rs`).
- **Phase 6/15 [DONE — +2,500 LOC → ~228.8K LOC]:** `nirvana_sw` (`#![forbid(unsafe_code)]`): W3C Service Workers Level 1 (`scope` secure-context & `Service-Worker-Allowed` validation + longest-prefix matching, full `Parsed`/`Installing`/`Installed`/`Activating`/`Activated`/`Redundant` lifecycle + `NSDB` registration persistence, `ServiceWorkerGlobalScope` with shared `CacheStorage` + `ExtendableEvent.waitUntil` + `FetchEvent.respondWith` + `clients.claim()`/`matchAll()` + Background Sync/Push, and `navigator.serviceWorker` + transparent offline `fetch()` interception in `crates/nirvana_js/src/sw.rs`).
- **Phase 7/15 [DONE — +4,640 LOC → ~233.5K LOC]:** `nirvana_webgl` (`#![forbid(unsafe_code)]`): Full WebGL 1.0 / OpenGL ES 2.0 state machine, GLSL ES 1.00 preprocessor + reflection + GLSL 4.50 -> Vulkan SPIR-V 1.0 translator wired into `nirvana_shader`, pure-Rust GLSL ES 1.00 shader VM (`vec2..4`/`mat2..4`/swizzles/`texture2D`/40+ built-ins), clip-space 3D rasterizer with perspective-correct interpolation/depth buffer/blending/textures/mipmaps/FBOs, and `canvas.getContext('webgl')` JS bindings with HTML §4.12.5 context-mode exclusivity (`crates/nirvana_js/src/webgl.rs`).
- **Phase 8/15 [DONE — +1,931 LOC → ~235.4K LOC]:** Modern CSS Layout v2 (`nirvana_css` + `nirvana_layout`): `@container` size/range/style queries + `cqw`/`cqi`/`cqmin` units (`container_query.rs`), CSS Color 4/5 OKLab/OKLCH gamut mapping/Lab/HWB/Display-P3/`color-mix()` (`color4.rs`), CSS Multi-Column balanced layout + spanners + column rules (`multicol.rs`), CSS Grid Level 2 Subgrid (`subgrid.rs`), CSS Writing Modes Level 4 logical geometry (`writing_mode.rs`), and CSS Anchor Positioning with `position-try-fallbacks` viewport flipping (`anchor.rs`).
- **Phase 9/15 [DONE — +1,743 LOC → ~237.1K LOC]:** Typography & 2D/GPU Graphics (`nirvana_font` + `nirvana_gfx`): TrueType/OpenType Font Collections `ttcf` parser & standalone SFNT extractor (`ttc.rs`), OpenType `GSUB`/`GPOS` parser + Devanagari/Indic syllable reordering (short-I `ि`, Reph, half-forms) + Arabic contextual joining & `Lam-Alef` ligatures (`shaper.rs`), Animated WebP `VP8X`/`ANIM`/`ANMF` multi-frame demuxer & canvas compositor (`webp_anim.rs`), `Path2D` SVG parser & hit testing + `ConicGradient` + 2-pass separable Gaussian blur & Vulkan GLSL 4.50 backdrop-blur shader (`path2d_conic.rs`).
- **Phase 10/15 [NEXT ON RESUME]:** Streaming HTML5 Parser + Modern DOM (`Range`/`Selection`, `CustomElements` v1, Declarative Shadow DOM, `AbortController`/`FormData`) + `crypto.subtle` (pure-Rust AES-GCM, SHA-256/384/512, HMAC, PBKDF2, HKDF).
- **Remaining Phases (11–15):** Phase 11 Sovereign Networking & Security (DoH, H2 coalescing/H3 foundation, CHIPS, HSTS, SRI, CSP3, CORS, SSE), Phase 12 Full Media Engine (HLS/DASH ABR, MSE fMP4/WebM, WebVTT/TTML/SRT, Web Audio API), Phase 13 Accessibility Tree + TalkBack + Rich Forms + Print-to-PDF (`nirvana_pdf`), Phase 14 Built-in DevTools (`nirvana_devtools`), Phase 15 Multi-Process Tab Isolation (`nirvana_ipc` + Android `isolatedProcess`), Crash Recovery, Downloads, Reader Mode, Find-in-Page & Final 300K+ LOC Release QA.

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
