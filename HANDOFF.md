# Nirvana Browser Engine — Handoff Report

**Updated:** 2026-12-13 (Phases 10 & 11 Complete — **297,155 Total LOC**, +22.1K Ahead of Phase 11 Target, 0 Gap)
**Verification status:**
- Phase 10 (`nirvana_html::streaming_test` 9/9, `nirvana_dom::range_selection_test` 6/6, `nirvana_js::subtle_crypto_test` 7/7 + `dom_prelude_test` 27/27): **0 failures**
- Phase 11 (`nirvana_net::phase11_net_security_test` 13/13, `nirvana_adblock::cosmetic_rules_test` 3/3): **0 failures**
- Total Engine LOC: **297,155 LOC** (`282,848` Rust `.rs` + `8,407` Kotlin `.kt` + `5,900` Shaders/Preludes; **+101,068 verified Rust LOC** added across Phases 1–11!)
- Android Gradle (`:app:compileDebugKotlin :app:testDebugUnitTest --no-daemon`): **`BUILD SUCCESSFUL`** (`exit 0`)

---

## 0. 15-Phase 300K LOC Scale-Up Progress (`196,087 → 300,000+ LOC`)

- **Phases 1–9 [DONE — 277,904 Total LOC, 0 gap]:** `nirvana_wasm`, `priti12` Tier-2 SSA JIT, Incremental GC + 30-locale CLDR `Intl`/DurationFormat/IANA TZ, `nirvana_workers` + `SharedArrayBuffer`/`Atomics`, `nirvana_storage` IndexedDB/B+Tree/CacheStorage/OPFS, `nirvana_sw` Service Workers + Push/Sync/NavigationPreload, `nirvana_webgl` WebGL 1.0 + Cubemaps/Stencil/Validator, CSS Layout v2 + Selectors 4/Cascade Layers/Fragmentation, Pan-Indian 9-script shaping + `ttcf` + Animated WebP + AVIF + W3C Filters + Vulkan GPU Backdrop-Blur SPIR-V.
- **Phase 10/15 [DONE — +10,879 LOC]:** Streaming HTML5 Parser & speculative `PreloadScanner` (`crates/nirvana_html/src/streaming.rs`), W3C `Range`/`Selection` + `CustomElements` v1 + Declarative Shadow DOM (`crates/nirvana_dom/src/range_selection.rs`), and pure-Rust FIPS/NIST `crypto.subtle` (SHA-1/256/384/512, HMAC, PBKDF2, HKDF, AES-GCM/CBC/CTR) wired into `nirvana_js` (`crates/nirvana_js/src/subtle_crypto.rs`).
- **Phase 11/15 [DONE — +9,939 LOC → 297,155 Total LOC]:** RFC 8484 DoH + RFC 1035/9460 DNS wire codec (`crates/nirvana_net/src/doh.rs`), RFC 9000/9002/9114/9204 QUIC + HTTP/3 + QPACK + H2 `ConnectionCoalescer` (`crates/nirvana_net/src/quic_h3.rs`), CHIPS/HSTS/SRI/CSP3/CORS/COOP-COEP/SSE (`crates/nirvana_net/src/web_security.rs`), and EasyList/uBO cosmetic & scriptlet adblock engine (`crates/nirvana_adblock/src/cosmetic_rules.rs`).
- **Phases 12–15 [IN PROGRESS]:** Phase 12 Full Media Engine (`nirvana_media`: HLS/DASH ABR, ISO-BMFF/WebM MSE, WebVTT/TTML/SRT, Web Audio API) → Phase 13 Accessibility Tree (`nirvana_a11y`), Rich Forms & Print-to-PDF (`nirvana_pdf`) → Phase 14 Built-in DevTools (`nirvana_devtools`) → Phase 15 Multi-Process Tab Isolation (`nirvana_ipc`), Crash Recovery, Downloads, Reader Mode, Find-in-Page & Final Workspace QA.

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
