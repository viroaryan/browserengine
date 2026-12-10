# Progress Ledger: Phase 8 - Interactive Touch, Hit-Testing & Scrolling

## Task Status
- [x] Task 1: Viewport Scroll State & Offset Display List Rasterization (`canvas.rs` & `engine.rs`)
- [x] Task 2: Front-to-Back Layout Tree Hit-Testing (`hit_test.rs` in `nirvana_layout`)
- [x] Task 3: Hit-Test Target Information & JNI Bridge (`nirvana_android`)
- [x] Task 4: Android Touch Gesture & Kinetic Fling Integration (`NirvanaView.kt`)
- [x] Task 5: End-to-End Interactive Pipeline Test & Full Workspace Verification
- [x] Whole-Branch Review & Verification (Approved by Senior Systems & Android Reviewer Subagent)

---
**Phase 8 Status:** COMPLETED & SIGNED OFF. All tests passing (10/10 crates), 0 clippy warnings.

# Progress Ledger: Phase 9 - Network Stack & Resource Loader (`nirvana_net`)

## Task Status
- [x] Task 1: WHATWG URL Resolution & String Serialization (`nirvana_url`)
- [x] Task 2: `nirvana_net` Core Abstractions, Error, File & Data URI Handlers (`crates/nirvana_net`)
- [x] Task 3: HTTP/HTTPS Handler & Resource Loader with In-Memory Cache (`crates/nirvana_net`)
- [x] Task 4: Engine Document Navigation & External Stylesheet Discovery (`nirvana_android`)
- [x] Task 5: Android Asynchronous Navigation & Auto Link Loading (`NirvanaView.kt`)
- [x] Task 6: End-to-End Navigation Pipeline Test & Full Workspace Verification
- [x] Whole-Branch Review & Verification (Approved by Senior Browser Engine, Network Systems & Android Reviewer Subagent)

---
**Phase 9 Status:** COMPLETED & SIGNED OFF. All tests passing (10/10 crates), 0 clippy warnings.

# Progress Ledger: Phase 10 - Image Pipeline & Embedded Media (`<img>` Tag Support)

## Task Status
- [x] Task 1: Image Representation & Pure-Rust Image Decoder (`crates/nirvana_gfx`)
- [x] Task 2: Replaced Element Box Model & Intrinsic Sizing (`crates/nirvana_layout`)
- [x] Task 3: Display List Image Item & tiny-skia Bitmap Rasterization (`crates/nirvana_gfx`)
- [x] Task 4: DOM Image Discovery & Resource Fetching (`crates/nirvana_android`)
- [x] Task 5: Broken Image Fallback & Alt Text Support
- [x] Task 6: End-to-End Image Pipeline Test & Full Workspace Verification
- [x] Whole-Branch Review & Verification (Approved by Senior Graphics & Media Reviewer Subagent)

---
**Phase 10 Status:** COMPLETED & SIGNED OFF. All tests passing (11/11 crates), 0 clippy warnings.

# Progress Ledger: Phase 11 - Form Controls, User Input & Soft Keyboard (IME) Integration

## Task Status
- [x] Task 1: Form Controls UA Styling & Layout Sizing (`nirvana_style`, `nirvana_layout`)
- [x] Task 2: Caret & Selection Display Commands (`nirvana_gfx`)
- [x] Task 3: Input State Management & Engine Editing APIs (`nirvana_android`)
- [x] Task 4: JNI Bridge for Input & IME (`crates/nirvana_android`)
- [x] Task 5: Android `NirvanaView.kt` Soft Keyboard Integration
- [x] Task 6: End-to-End User Input Test & Full Workspace Verification
- [x] Whole-Branch Review & Verification (Approved by Senior Systems & Interactive Input Reviewer Subagent)

---
**Phase 11 Status:** COMPLETED & SIGNED OFF. All tests passing (11/11 crates), 0 clippy warnings.

# Progress Ledger: Phase 12 - JavaScript Runtime Integration & Sovereign DOM Bindings

## Task Status
- [x] Task 1: `crates/nirvana_js` Scaffolding & Pure-Rust JS Runtime Core (`boa_engine`)
- [x] Task 2: Sovereign DOM Element Object & Document Bindings
- [x] Task 3: DOM Events & Event Listeners (`addEventListener`, `dispatchEvent`)
- [x] Task 4: Timers & Event Loop (`setTimeout`, `clearTimeout`, `setInterval`, `clearInterval`)
- [x] Task 5: Engine `<script>` Lifecycle, DOM Events & JNI Integration (`nirvana_android`)
- [x] Task 6: End-to-End Dynamic Web App Test & Full Workspace Verification
- [x] Whole-Branch Review & Verification (Approved by Senior JavaScript Engine & Browser Systems Reviewer Subagent)

---
**Phase 12 Status:** COMPLETED & SIGNED OFF. All tests passing (12/12 crates), 0 clippy warnings.

# Progress Ledger: Phase 13 - Web Security, Cookie Management, Storage & HTTPS TLS Hardening

## Task Status
- [x] Task 1: RFC 6265 Cookie Model, Parser & Sovereign CookieJar (`nirvana_net`)
- [x] Task 2: Origin Representation, Same-Origin Policy & Mixed Content Detection (`nirvana_net`)
- [x] Task 3: Web Storage API (`localStorage` & `sessionStorage` in `nirvana_js`)
- [x] Task 4: `document.cookie` DOM Bindings with `HttpOnly` Isolation (`nirvana_js`)
- [x] Task 5: Engine Pipeline Integration, CookieJar Wiring & JNI Android Bindings (`nirvana_android`)
- [x] Task 6: End-to-End Security Integration Tests & Full Workspace Verification
- [x] Whole-Branch Review & Verification (Approved by Senior Browser Security & Network Code Reviewer Subagent)

---
**Phase 13 Status:** COMPLETED & SIGNED OFF. All tests passing (12/12 crates), 0 clippy warnings. Strict `#![forbid(unsafe_code)]` enforced across all 11 core crates.

# Progress Ledger: Phase 14 - Engine Hardening, Performance Profiling, Memory Audit & Final Android Production Release

## Task Status
- [x] Task 1: Engine Hardening, Malformed Input Recovery & Recursion Depth Guards (`nirvana_html`, `nirvana_gfx`, `nirvana_android`)
- [x] Task 2: Frame Timing Telemetry & Performance Profiling Harness (`nirvana_android`, Kotlin)
- [x] Task 3: Memory Audit, Lifecycle Stress Testing & Resource Clean-up (`nirvana_android`)
- [x] Task 4: Complete Production Documentation & Architecture Manual (`README.md`, `docs/`)
- [x] Task 5: End-to-End Final Production Verification & Workspace Cleanliness
- [x] Whole-Branch Review & Verification (Approved by Senior Browser Systems & Release Reviewer Subagent)

---
**Phase 14 Status:** COMPLETED & SIGNED OFF. All tests passing (12/12 crates), 0 clippy warnings. Strict `#![forbid(unsafe_code)]` enforced across all 11 core crates.

---

# ALL 14 CORE PHASES COMPLETED & SIGNED OFF
The sovereign, pure-Rust Nirvana Browser Engine is fully implemented, verified, hardened, profiled, documented, and production-ready for Android!

---

## Latest Verification Pass (2026-12-09)
- `cargo test --release --workspace --no-fail-fast`: **697 passed, 0 failed** (118 active suites, 2 ignored live-network tests).
- `android/gradlew.bat :app:compileDebugKotlin --no-daemon`: **BUILD SUCCESSFUL**.
- `nirvana-harness run` (412×915 vs fresh Chrome references): **52.35 overall** (`74.0%` blocks, `90.7%` pixels across 27 scored sites, 0 failed loads).
- Added ES2025 `Promise.try`/`Error.isError`/`RegExp.escape`, Proxy `for..in` trap support, RegExp ASCII-bitmask speedup (`09_regex.js` `41.4 ms`), WHATWG Streams + CSPRNG `crypto` + `blob:` URLs + `window.onload` handler dispatch, RFC 8305 Happy Eyeballs, CSS `::placeholder`, Grid `justify-self`/`place-self`, `position: absolute` pseudo-elements, and Grid percentage-height SVG scaling.

---

# Progress Ledger: Phase 15 - Sovereign uBlock Origin Ad-Block & Content Filter Engine (`nirvana_adblock`)

## Task Status
- [x] Task 1: Scaffolding `nirvana_adblock` Crate & Core Filter Data Structures
- [x] Task 2: ABP / uBlock Filter List Parser (Network & Cosmetic Rules)
- [x] Task 3: Fast Pattern Matcher & Domain Trie Index
- [x] Task 4: Cosmetic Filtering (CSS Element Hiding) & Scriptlet Defusers
- [x] Task 5: Engine Pipeline Integration, ResourceLoader Interceptor & JNI/Kotlin Bindings
- [x] Task 6: Unit, Integration & E2E Verification Tests
- [x] Whole-Branch Review & Verification (Approved by Senior Browser Security & Systems Reviewer Subagent)

---
**Phase 15 Status:** COMPLETED & SIGNED OFF. All tests passing (13/13 crates), 0 clippy warnings. Strict `#![forbid(unsafe_code)]` enforced across all 12 core crates.

# Progress Ledger: Phase 16 - Android Browser Application UI & Complete ARM64 APK Assembly

## Task Status
- [x] Task 1: Complete Android Browser Application Scaffold (`android/`) with Gradle 8.9 & Android SDK 35
- [x] Task 2: Production Browser UI: Omnibox Toolbar, Navigation Controls (Back/Forward/Refresh), and Progress Bar
- [x] Task 3: Interactive uBlock Origin Shield UI with Live Blocked Counter Badge & Toggle Dialog
- [x] Task 4: NDK Cross-Compilation of Sovereign Pure-Rust Engine for `aarch64-linux-android` (`libnirvana_engine.so`)
- [x] Task 5: Zero-Allocation `NirvanaView` Integration with Direct Byte Buffer Transfer & Touch Scrolling
- [x] Task 6: Successful Debug APK Assembly (`app-debug.apk`, 27.8 MB) with Verified `arm64-v8a` Native Libraries

---
**Phase 16 Status:** COMPLETED & SIGNED OFF. Full Android application assembled and ready for phone testing.












# Progress Ledger: Phase 17 - Layered Sandboxing & Fault Containment

## Task Status
- [x] Task 1: L1 script isolation - realm per document, origin-partitioned storage with quotas, hard per-frame script budget
- [x] Task 2: L2 network isolation - single subresource SecurityGate (scheme list, mixed content, CSP), redirect origin re-check, strict first-party cookie partitioning
- [x] Task 3: L3 resource budgets - DOM/stylesheet/image/layout caps with graceful truncation and `budget_exhausted` reasons, `SandboxProfile` toggle via JNI
- [x] Task 4: L4 fault containment - JNI panic guard with per-tab counter, error page, render watchdog, crash surface
- [x] Task 5: Read-only telemetry (blocked scripts, quota rejections, CSP/mixed-content, truncated budgets, watchdog, panics) via JNI
- [x] Task 6: Tests: `nirvana_js/tests/sandbox_test.rs`, `nirvana_net/tests/isolation_test.rs`, `nirvana_android/tests/sandbox_budget_test.rs`

---
**Phase 17 Status:** sandbox layers implemented and covered; see `docs/sandbox.md` for enforcement and deliberate gaps.

# Progress Ledger: Phase 18 - Rendering Fidelity (Colour, Typography, Layout) & Phase 19 - Multi-Tab + Sandbox Integration

## Task Status
- [x] Font family/weight/style resolution with real face matching, per-glyph fallback and synthetic bold/italic
- [x] Full CSS colour syntax (hsl/hwb/lab/lch/oklab/oklch/color(), 148 named colours, currentColor, alpha)
- [x] Gradients, background images, box-shadow, canvas colour propagation, list markers, closed-style path
- [x] Generated content (`::before` / `::after` with `content` + `attr()`), letter-spacing, white-space, text-transform, opacity
- [x] Viewport-fixed paint region, z-order with positioned boxes, clipped overflow
- [x] Real multi-tab engine (per-tab DOM/JS/cookies, LRU eviction, frozen restore)
- [x] Layered sandboxing (realm isolation, origin storage partitions, CSP/SOP gate, budgets, crash containment)
- [x] Automated pixel-fidelity suite (`render_fidelity_test`) + numeric render probe
- [x] `cargo test --workspace` (288 tests), `cargo clippy -D warnings`, `assembleDebug` all green

---
**Phase 18/19 Status:** COMPLETED. `render_fidelity_test` 13/13, full workspace 288/288, clippy clean, APK builds.

# Progress Ledger: Phase 14 - Real MSE Playback, Media Memory & Animated Images

## Task Status
- [x] Task 1: MSE video actually plays in the Android player: per-track `MseOrHttpDataSource` routing, `MergingMediaSource` for video+audio, `ClippingMediaSource` bounded to the page's duration, quality-switch rebuild from `Read::Switch`, 250 ms `__nirvanaMediaTick` clock report so the page keeps fetching segments, seek/resume via source rebuilds with an error throttle and video-only fallback (`VideoPlayerDialog.kt`, `MseBridge.kt`)
- [x] Task 2: Player robustness: cookies + referrer on media requests, connect/read timeouts, decoder fallback (`DefaultRenderersFactory.setEnableDecoderFallback`), audio focus handling, `<track>` WebVTT side-loading, double-tap ±10 s seek, landscape auto-rotate, close→reopen resume (`lastPositions`)
- [x] Task 3: MSE memory leak fixed: sources are tagged with their creating realm (`__nirvanaRealmId` → `media_source::create_with_owner`), and `close_owner` runs when a navigation destroys the realm and when the engine (tab) drops; `end_of_stream` pins an implicit duration so the store stops holding unbounded `duration: NaN` state (`media_source.rs`, `runtime.rs`, `engine.rs`)
- [x] Task 4: `<audio controls>` taps play: layout gives the control bar a box, paint draws a pill with a play badge, hit-test reports `audio` media with `media_info` extended with `"tag"` (`tree_builder.rs`, `builder.rs`, `hit_test.rs`)
- [x] Task 5: `blob:` videos materialize through the page (`__nirvanaBlobFor` → 2 MiB `__nirvanaMseAppend` chunks → `__nirvanaMseEnd`) and play through the MSE path (`VideoPlayerDialog.materializeBlob`)
- [x] Task 6: Duration no longer NaN until endOfStream: `durationchange` fires as the implicit (buffered-end) duration grows; the store pins duration at EOS; the player clips to it
- [x] Task 7: GIF animations decode every frame (GCE delays, disposal to background/previous, NETSCAPE/ANIMEXTS loop count, 0/1 cs → 100 ms browser convention) with a 48 MiB frame cap (`gif.rs`)
- [x] Task 8: APNG support (acTL/fcTL/fdAT, region sub-decode through the refactored `render_stream`, dispose/blend ops, per-frame delays) and `decode_animated_image` covers GIF + APNG alongside animated WebP (`png.rs`, `image.rs`)
- [x] Task 9: The engine animates them: decode sites keep `AnimatedImage` frames, `advance_animations` swaps due frames into the image map on the render clock, the Android loop keeps its fast tick while animating (`engine.rs`, `NirvanaView.loopTick`, JNI `nativeHasActiveAnimations`/`nativeAdvanceAnimations`)
- [x] Task 10: HDR AVIF tone-maps to the SDR canvas (nclx primaries/transfer parsed; PQ EOTF + HLG inverse OETF, hue-preserving extended Reinhard on luminance, BT.2020→BT.709, sRGB encode) and large AVIF stills decode across 4 rav1d threads (`avif.rs`)
- [x] Tests: MSE owner cleanup + EOS duration pinning (`media_source_test.rs`), hand-built GIF/APNG animation fixtures (`animation_test.rs`); all existing gfx/core suites green

**Known gaps (documented in `docs/ROADMAP-2026-12.md`):** DRM/EME (Widevine via MediaDrm + ExoPlayer's DRM session first), JIT, HTTP/3, Service Worker, WebGL, in-page video punch-through, container queries — each sized and sequenced there.

---
**Phase 14 Status:** COMPLETE (Rust verified by cargo check/test; Kotlin changes reviewed but need an Android build before sign-off).

# Progress Ledger: Phase 15b - Real WebSocket (RFC 6455)

## Task Status
- [x] Task 1: `nirvana_net::ws` — a from-scratch RFC 6455 client on our own transport stack: `ws://`/`wss://` URL parsing (IPv6-aware), the HTTP/1.1 upgrade handshake with `Sec-WebSocket-Key`/`Sec-WebSocket-Accept` (own SHA-1 + base64, spec-vector tested), masked client frames (7/16/64-bit lengths), fragmentation reassembly, inline ping/pong/close answering, close-code rules, and a 16 MiB message cap (`ws.rs`)
- [x] Task 2: Transport reuses `tls.rs`: plain TCP for `ws:`, rustls (HTTP/1.1, no ALPN h2) for `wss:`; DNS with a helper-thread timeout; a `Stream::shutdown` for abort paths
- [x] Task 3: `nirvana_js::ws` bridge — the reader-thread-per-socket design: the thread owns the transport, flushes a shared outbox each pass, answers keepalive pings after 20 s idle, and pushes `open`/`message`/`close`/`error` events into a queue the pump drains on the script thread (`pump_network`, every script wave and timer step), so JS stays single-threaded
- [x] Task 4: Policy — a WebSocket URL is gated by the same `RequestFilter` as `fetch`, presented as its `http:`/`https:` equivalent so mixed content (`ws:` from an `https:` page → refused), CSP `connect-src` and the ad blocker all apply unchanged; a filter-less runtime still enforces mixed content inline; 16 sockets per page; the page's `Origin` header is sent on the handshake
- [x] Task 5: Page surface — a real `WebSocket` class in `ws_prelude.js` (replacing the dead stub via the existing `typeof` guard): SyntaxError on bad schemes, CONNECTING/OPEN/CLOSING/CLOSED states, `send(string | ArrayBuffer | TypedArray | Blob)` (text rides UTF-8, binary rides base64 both ways), `close(code, reason)` with code validation, multi-listener `addEventListener` + `on*` handlers, an accurate `bufferedAmount` getter backed by `__nirvanaWsBuffered`, and async error/close events when policy refuses
- [x] Task 6: Pump wiring — `NetBridge` owns the `WsBridge` (shared filter/page-URL/pump); `pending()` counts handshaking sockets; binary messages arrive as base64 and materialize as `Blob` or `ArrayBuffer` per `binaryType`
- [x] Tests: 7 unit tests (URL parsing, RFC accept-key vector, base64 round-trip, frame masks/lengths, decode round-trips, fragmentation+ping, close payload) + loopback integration tests at both layers: full handshake→echo→clean-close, 404 upgrade refusal, JS-level open/message/close against a live server, mixed-content refusal, SyntaxError paths; `cargo check --workspace` clean, nirvana_net + nirvana_js suites green

---
**Phase 15b Status:** COMPLETE (Rust verified by cargo test; clippy unavailable in this sandbox toolchain — run `cargo clippy -p nirvana_net -p nirvana_js` on a full toolchain).

# Progress Ledger: Phase 20 - priti12 Optimization, Live DOM Collections & Visual Fidelity

## Task Status
- [x] `priti12` VM & collections overhaul: dependency-free `FxHashMap`, open-addressed SplitMix64 `OrderedMap`/`OrderedSet`, bottom-tested `for`/`while` loops, fused superinstructions (`StorePopLocal`, `AddConst`/`SubConst`/`MulConst`/`ModConst`, `AddLocal`/`SubLocal`/`MulLocal`, `GetElemLocal`, `SetElemPop`, `JumpIfLocalLt*`), zero-frame `eval_pure_leaf` for callbacks/sort, ES2023 `Array.prototype.{toReversed,toSorted,toSpliced,with}`. (`bench_engines`: **3.37× Boa**, **0.29× V8 `--jitless`**, **22/22** agree with V8)
- [x] Fixed `fn callee` `MemberProp::Computed` stack order + added `computed_member_call_preserves_this_and_callee_order` test, resolving GitHub (`<react-app>` + GSAP) hydration errors (`0 JS errors`)
- [x] Live version-cached `Proxy`-backed `NodeList`/`HTMLCollection`, `Proxy instanceof` (`get_proto_of_v` walk), and re-entrant `terminating` budget propagation; shared public `ResourceCache` on `fetch`/XHR GETs (un-hung `bing.com` -> 574 nodes)
- [x] CSS & layout parity: `appearance: none` `<select>` UA arrow omission (`duckduckgo.com` `32.9 → 51.6`), flex-column `position: absolute` static center (`flipkart.com`), Flexbox §4.5 intrinsic `min-width: auto` with `nowrap` descendants (`en.m.wikipedia.org` top-right search & user menu icons), and inline CSS parse cache in `engine.rs`
- [x] Verified: `cargo clippy --workspace --all-targets` (`0` errors), `cargo test --release --workspace --no-fail-fast` (**705 passed, 0 failed, 2 ignored**), `.\android\gradlew.bat :app:compileDebugKotlin :app:testDebugUnitTest --no-daemon` (`BUILD SUCCESSFUL`), `nirvana-harness run` (`52.1` overall across 27 scored sites, `0` failed, `3` WAF-blocked).

# Progress Ledger: Phase 21 - priti12 Shape Templates, Web API Timing/Frames & Vulkan GPU Offscreen Layers

## Task Status
- [x] `priti12` object allocation & closure speedups: `Op::NewObjectShape` template object literals (reusing `free_objects` buffers without `Vec<Slot>` allocs), `Op::SetPropPop` superinstruction for property-store statements, `Realm::closure_shape` (`length`, `name`), stacked `[Option<Val>; 16]` spread buffer (`03_object_alloc` `160.6 → 132.7 ms` / `4.50×` Boa, `07_closures` `196.5 → 164.0 ms`, `17_destructuring` `409.6 → 365.7 ms`, `09_regex` `39.2 ms` / `10.08×` Boa; geomean `3.36×` Boa, `0.29×` V8 `--jitless`, `22/22` agree with V8).
- [x] `nirvana_js` Web API & timing fixes: same-origin `about:blank`/`srcdoc` `HTMLIFrameElement` (`srcdoc`/`contentDocument`/`contentWindow` + `open`/`write`/`writeln`/`close`), `PerformanceEntry`/`PerformanceMark`/`PerformanceMeasure`/timing entry classes, and `TimerQueue::virtual_ms` monotonic virtual `performance.now()`/`rAF` clock (`github.com` completes GSAP `h1 .word` hero reveal to `opacity: 1`; `old.reddit.com` executes with `0 JS errors`).
- [x] `nirvana_gpu` & `paint.frag` offscreen compositing layers: Vulkan `LayerTarget` pool (`BeginLayer`, `CompositeLayer`, `EndLayer`), `LAYER` shader kind supporting group `opacity`, chained color-matrix CSS filters (`brightness`, `contrast`, `invert`, `grayscale`, `sepia`, `saturate`, `hue-rotate`, `opacity`), 3×3 projective `layer.matrix` inverse bilinear sampling, and combined filter+transform pass (`8/8` `gpu_vs_cpu` tests pass with max diff `1–2`; live `NIRVANA_GPU_COMPARE=1` on `https://go.dev` renders directly on Intel Iris Xe Vulkan GPU at `1.77 ms` frame vs `3.19 ms` CPU, `diff max=2, >8:0`).
- [x] Verified post-final-edit: `cargo clippy --workspace --all-targets` (`0` errors), `cargo test --release --workspace --no-fail-fast` (**708 passed, 0 failed, 2 ignored** across 145 test suites), `.\android\gradlew.bat :app:compileDebugKotlin :app:testDebugUnitTest --no-daemon` (`BUILD SUCCESSFUL`), `nirvana-harness run --label "v5-gpu-layers-perf-webapi"` (`50.0` overall, `71.1%` blocks, `88.9%` pixels across 28 scored sites, `0` failed, `2` WAF-blocked).

# Progress Ledger: Phase 22 - Universal Video Playback, priti12 Superinstructions & CSS/Layout Parity

## Task Status
- [x] Universal Android video/audio playback (`VideoPlayerDialog.kt`, `NirvanaView.kt`, `hit_test.rs`, `media_prelude.js`): H.264/HEVC/VP9/AV1/Opus/AAC/HLS (`.m3u8`)/DASH (`.mpd`)/SmoothStreaming/MKV/FLV/MSE/`blob:`/`<audio>` support, `ManagedMediaSource` + `navigator.mediaCapabilities.decodingInfo()`, nearby `<video>` hit-testing for custom play-button overlays, `__nirvanaTakePlayedMedia()` JS `.play()` fallback, `Origin`/`Referer` + automatic no-referer 403 retry, multi-`<source>` fallback, relative `.vtt`/`.srt`/`.ttml` subtitles, MSE seek sync (`__nirvanaMediaSeek`), speed (`0.5x–2x`), aspect (`Fit`/`Zoom`/`Fill`), `HD` video quality track picker, immersive fullscreen, and Vulkan surface detach/re-attach + `networkExecutor` cleanup in `NirvanaView.kt`.
- [x] `priti12` superinstructions & sort fast-path: `Op::SetElemLocalConst`, `Op::SetElemLocalLocal`, `Op::BitAndConst` (`20_sieve` `237.9 → 172.5 ms`), plus dense numeric comparator fast-path in `Array.prototype.sort` (`10_sort` `542.4 → 73.8 ms`, **7.35× faster**, beating V8 JIT `80.1 ms`); geomean jumped to **`4.11×` Boa** (**`0.35×` V8 `--jitless`**, `22/22` V8 agree).
- [x] CSS/Layout/DOM parity fixes: CSS `@import` semicolon-in-string parser (`vuejs.org`), `background-clip: text` + `-webkit-text-fill-color`, CSS 2.1 §9.7 `position: absolute`/`float` blockification (`git-scm.com`), `<button>` empty block `::before` sizing (MDN `≡`), out-of-flow inline children (`rfc-editor.org` `46.1`), `min-width: fit-content`, `<center> table` alignment (`news.ycombinator.com` `58.2`), `Response.body` lazy `pull()`, and `slotAssignedNodes` cycle guard (`archive.org`).
- [x] Real ARM64 Android native library (`libnirvana_engine.so`, 18.3 MB) + debug APK (`app-debug.apk`, 32.6 MB) compiled cleanly via NDK r30 + Gradle.
- [x] Verified post-final-edit: `cargo clippy --workspace --all-targets` (`0` errors), `cargo test --release --workspace --no-fail-fast` (**711 passed, 0 failed, 2 ignored** across 145 test suites), `.\android\gradlew.bat :app:compileDebugKotlin :app:testDebugUnitTest :app:assembleDebug --no-daemon` (`BUILD SUCCESSFUL`), `nirvana-harness run --label "v6-video-priti12-fidelity"` (**51.4 overall**, `72.4%` blocks, `89.8%` pixels across 27 scored sites, `0` failed, `3` WAF-blocked), `go.dev` Vulkan GPU `1.38 ms` (`diff max=2, >8:0`).

# Progress Ledger: Phase 23 - priti12 Stackless Pure-Leaf VM, ASCII/JSON Shapes & SVG `stop-color` CSS `var()`

## Task Status
- [x] `priti12` VM, heap & builtins speedups: compile-time leaf frame bounds (`leaf_max_arg`/`leaf_max_stack`) in `bytecode.rs`/`compiler.rs` with stackless `Copy`-only `f64` `eval_pure_leaf_num` and tiny `[4; 8]` frame path in `vm.rs`, stateless chunked dense-array HOF fast paths (`04_array_hof` `270.0 → 81.7 ms`, **3.31× faster**), ASCII byte fast paths (`15_string_ops` `52.5 → 24.3 ms`), single-char `ascii_chars` + `FxHashMap` shape-cursor `JsonParser` + `transition_data_shape`/`alloc_object_from_slice_drain` (`08_json` `62.5 ms`), `get_prop_slot` constructor prototype lookup, and regression test `pure_leaf_stateless_and_ascii_json_fast_paths_preserve_edge_cases`. Geomean reached **`4.63×` Boa** (**`0.40×` V8 `--jitless`**, `22/22` V8 agree, beats V8 JIT on `10_sort` `72.9 ms` vs `80.0 ms` and `16_try_catch` `59.5 ms` vs `63.3 ms`).
- [x] SVG `stop-color` CSS custom-property resolution (`nirvana_style/src/values.rs`, `compute.rs`, `nirvana_gfx/src/svg.rs`, `builder.rs`) + `var(..., fallback)` support for gradient stops, with regression tests `svg_stop_color_resolves_css_var` and `rasterize_svg_dom_styled_applies_resolved_stop_color` — fixing GitHub bottom gradient box (`github.com` **`16.2 → 59.0`**, `blocks 84.7%`; `bbc.com/news` **`18.8 → 57.1`**).
- [x] Verified post-final-edit: `cargo clippy --workspace --all-targets` (`0` errors), `cargo test --release --workspace --no-fail-fast` (**714 passed, 0 failed, 2 ignored** across 145 test suites), `nirvana-harness run --label "v7-svg-vars-priti12-hof"` (**53.2 overall**, `74.3%` blocks, `90.5%` pixels across 27 scored sites, `0` failed, `3` WAF-blocked), `go.dev` Vulkan GPU `1.67 ms` (`diff max=2, >8:0`), and light-theme SVGs/charts/`README.md`/`bench/RESULTS.md` + Android ARM64 APK rebuilt and installed on device.



