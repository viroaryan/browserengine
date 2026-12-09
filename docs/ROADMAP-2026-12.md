# Roadmap 2026-12: media, engine speed and the big gaps

Written after the media sprint that wired MSE playback into the Android player, fixed the
MSE memory leak, and animated GIF / APNG / animated WebP. This file is the honest plan for
the items that are still open, ordered by user impact, with the architecture each one
needs. Nothing here is a promise of a date; each item is sized so it can land on its own
branch without destabilising the others.

---

## 1. DRM / EME: Widevine L1/L3 through MediaDrm (the Netflix-class item)

**Why it is hard.** EME is not just "call MediaDrm": a real pipeline needs a license server
request the *page's JS* builds (often with custom headers, keysessions keyed to the CDM
certificate), a decrypt path for every frame the player reads, and the site's own
challenge/response custom checks (Netflix's `nwl` heartbeat, Prime's `drmSession` pings).
Sites additionally fingerprint the CDM (security level, HDCP) and refuse to serve when
the answers look unusual. Shipping a fake `navigator.requestMediaKeySystemAccess` that
always succeeds gets past the API check but plays nothing.

**Plan (Rust + Kotlin, roughly in this order):**

1. **JS surface.** Implement `navigator.requestMediaKeySystemAccess` (with
   `getConfiguration` and the exact `MediaKeySystemConfiguration` negotiation algorithm
   the spec demands: robustness levels `HW_SECURE_ALL` for Widevine L1), `MediaKeys`,
   `MediaKeySession` (all session types: `temporary`, `persistent-license`), the
   `encrypted`/`waitingforkey` events on `<video>`, and `MediaKeyStatusMap`. This part is
   engine-side and testable with the EME conformance parts of test262's `video`
   extensions plus w3c/web-platform-tests EME suites.
2. **CDM bridge.** A new `nirvana_android` JNI module (`drm_jni.rs`) wrapping Android's
   `MediaDrm` (AIDL in Rust via the NDK's `IMediaDrm` binder, or a thin Kotlin
   `DrmBridge.kt` on the app side, whichever keeps the `#![allow(unsafe_code)]` surface
   smaller). MediaDrm gives `getPropertyByteArray("algorithms")` /
   `provideKeyResponse`, and `MediaCrypto`-level decrypt of the init segments. Because
   the platform player (ExoPlayer) already speaks Widevine, the first working version
   should NOT decrypt in the engine: pass the license session to ExoPlayer's
   `DefaultDrmSessionManager` and let it own the crypto. The engine's job is then only
   the JS API surface + the license round-trip, and sites that use standard DASH+Widevine
   (most direct-to-consumer apps' web players) start working.
3. **Frame-level decrypt (for MSE playback in our own pipeline).** When video frames must
   be decrypted by us (ClearKey always; Widevine when ExoPlayer cannot be involved),
   `nirvana_core::media_source` needs a `decrypt` stage between `read` and the player:
   CENC `encv`/`enca` track boxes become clear samples via `MediaDrm.decrypt`. This is
   the largest single piece; budget it as its own phase with the MSE store tests extended
   to encrypted fixtures (Shaka Packager can generate them).
4. **Client checks.** Expect to chase per-site failures for months. Keep a
   `harness/drm-sites.txt` and record what breaks: certificate provisioning, service
   certificates (Netflix), HDCP level queries, `mediaCapabilities`/`requestMediaKeySystemAccess`
   ordering races.

**Realistic outcome:** most DRM sites will still block (custom checks), but spec-compliant
widevine DASH players (e.g. plain shaka-player deployments) should play. Say so in the
README rather than implying Netflix works.

## 2. priti12: speed and the missing Web APIs

The engine is currently a bytecode interpreter with no JIT (`unsafe` is banned, and a
baseline JIT without `unsafe` is not realistic; a `#![allow(unsafe_code)]` opt-in tier is
possible but is a multi-month project on its own). Highest value per effort:

1. **GC pause work (weeks, pure win):** the stop-the-world sweep already runs from
   allocation counting on backedges; add (a) *incremental sweeping* (sweep one heap stripe
   per N ticks), (b) a *separate large-object area* so big strings/buffers stop inflating
   the main arena walk, and (c) *IC-independent finalizers* so `WeakRef` cleanup stops being
   part of the mark loop. Measure with `bench/RESULTS.md` runs before/after; target: 99th
   percentile GC pause under 4 ms on the YouTube homepage timer loop.
2. **Interpreter micro-tiers (weeks):** superinstruction fusion for the top-20 opcodes seen
   on real sites (property-get chains, `for..of` iteration, `+` string concat already
   fused), plus making `GetProp` ICs handle the `element`-heavy patterns (YouTube's
   polymer accessors) with keyed dictionary ICs.
3. **Web APIs (each item days, unblocks specific sites):**
   - `IntersectionObserver`/`ResizeObserver`: the layout rect plumbing already exists
     (`set_layout_rects`); implement the callback queue with the spec's intersection
     ratio math and double-rAF delivery.
   - `ReadableStream`/`WritableStream`/`TransformStream`: needed for `fetch().body`,
     YouTube's segment pipelines and XHR-based MSE feeders. Write them in the JS prelude
     (like `Intl`) over a small Rust counter/timer native; the WHATWG spec is implementable
     in JS, and this avoids growing the VM surface.
   - `WebSocket`: DONE (2026-12). `nirvana_net::ws` is a from-scratch RFC 6455 client
     (own SHA-1/base64 for the handshake, masked frames, fragmentation, close rules) over
     the same rustls/TCP transport as HTTP; `nirvana_js::ws` runs one reader thread per
     socket that pushes events through the pump onto the script thread; the page gets a
     real `WebSocket` class (send/close/addEventListener, accurate bufferedAmount, async
     error+close when policy refuses) gated by the same filter as `fetch` with
     `ws:`/`wss:` presented as `http:`/`https:` so mixed content and CSP apply unchanged.
   - Web Workers + `MessageChannel`: the engine's JS is not thread-shared; workers mean
   one extra `priti12` realm per worker on its own thread with a message queue. The VM
   already forbids data races by construction (no shared heap), so the worker boundary
   is a structured-clone only; ship `DedicatedWorkerGlobalScope` with
   `postMessage`/`onmessage` and `fetch` first.
   - `IndexedDB`: on-disk storage already exists (`StorageBackend`); add an object-store
   layer with async transactions (microtask-ordered) and the spec's cursor semantics.
   Days-to-weeks, mostly in the prelude + a small native B-tree.
4. **test262 ladder:** hold the language suite at 91.9%+ and drive built-ins past 60% by
   finishing Temporal's core types (the single largest remaining block, ~4,180 tests).

## 3. Network: HTTP/3, Service Worker, uploads, cache

1. **HTTP/3 (QUIC):** a from-scratch QUIC is a 6-12 month project (TLS 1.3 with
   certificates, loss recovery, congestion control). Recommended path: implement QUIC on
   top of `rustls`' new `quic` provider interface (quinn does this) behind a
   `nirvana_net::h3` module that mirrors `h2.rs`'s `H2Conn` shape, so the loader switch is
   one `ALPN` entry away. If "no big third-party transport" stays a hard rule, keep h2
   excellent and document h3 as not supported — YouTube works fine over h2.
2. **Binary request bodies (uploads):** `fetch`/`XHR` with `ArrayBuffer`/`Blob` bodies need
   the loader to accept `Vec<u8>` (it already does internally); the work is the JS→Rust
   argument plumbing in `net.rs` (a borrowed `TypedArray` path instead of string
   round-trips) and correct `Content-Length`/chunked handling. Days. Do this with the
   ReadableStream work so `fetch(url, {body: stream})` lands together.
3. **Cache:** `CacheStorage`/`Cache` (prelude-level, over the existing loader cache +
   `StorageBackend` on disk) is what offline-capable sites need; it also unblocks most
   Service Worker use without implementing SW itself.
4. **Service Worker:** the hard part is not the SW API, it's the interception model —
   every subresource fetch must consult a JS callback owned by ANOTHER realm that runs on
   the event loop thread. In our engine that means `nirvana_net::loader` gains a
   "consult the page first" hook that must stay synchronous or fetches become async
   everywhere. Treat as a large phase of its own; land CacheStorage first.

## 4. Layout & forms

- **Container queries** (`@container`): needs a containment pass in `compute.rs`
  (`container-type` → `inline-size` tracking during layout, then re-entrant style
  resolution when a container's inline size changes an ancestor's query result). ~2-3
  weeks; high payoff (modern sites increasingly assume it).
- **CSS Grid remainder:** subgrid (`grid-template-columns: subgrid`) and masonry are the
  spec's missing corners; subgrid is the one pages actually use.
- **`position: sticky`** is implemented for the common cases; the known gap is
  sticky inside `overflow: auto` scroll containers other than the viewport.
- **Forms:** `input[type=file]` (needs a Kotlin file picker bridge),
  `input[type=date/time/color]` native pickers, full `select` keyboard semantics,
  `<form>` constraint validation API in the JS prelude.

## 5. Paint/GPU: 60 fps, WebGL, video-in-page

1. **Compositor animations:** today every animation rebuilds the display list. The
   transform/opacity-only path can skip layout and paint: tag those
   `DisplayCommands` with the animation's timing, and have the GPU renderer
   (already an instanced uber-shader) interpolate the transform on its own clock. This is
   the single biggest battery/perf win in the list.
2. **WebGL:** two options: (a) ANGLE-style translation to the existing Vulkan renderer —
   enormous; (b) a Java `SurfaceView`-shared-context bridge to the platform GLES driver —
   breaks the no-WebView-family spirit less than it breaks the perf budget. If taken,
   start with WebGL1 readPixels+texture-upload conformance subset for ads/canvas
   shims, not gaming.
3. **Video frames in-page** (instead of poster → fullscreen): once MSE playback is
   stable, route the ExoPlayer surface into an `ANativeWindow` the engine owns by making
   the `<video>` box a `SurfaceView`-backed hole in the page (punch-through) and mapping
   the engine's display list rect to the Kotlin view layer. Then `object-fit` and
   page-internal controls work with the platform doing the decode.

## 6. Testing: nightly scoring, crash and hang reporting

1. Extend `nirvana_harness` with `--record` mode writing a JSON line per site to
   `bench/score-history.json` (date, site, content/block/pixel score, ms, crash reason)
   and a small script to render the trend chart `docs/assets/chart-progress.svg` from it.
2. A GitHub Actions nightly (`.github/workflows/` already exists for CI) that runs the
   harness against a pinned Chrome build on a hosted runner with `--reuse-reference`
   disabled for the reference half; post the regression table as the run summary.
3. Crash/hang telemetry: `nirvana_harness` already isolates per-site child processes;
   add `panic=abort`-independent exit-status capture, a 60 s wall clock kill, and a
   `--anr` watcher on the Android side (`ANRWatchdog`-style timer thread in the app that
   dumps `nativeGetFrameMetrics` state to logcat the harness scrapes).
4. Keep the MSE fixture suite growing: one encrypted fixture (DRM work), one
   `changeType` mid-stream fixture, one live-style fixture whose ranges start > 0.
