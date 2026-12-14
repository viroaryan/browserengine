# Threat model: Nirvana browser engine
<!-- threat-model-format: 1 -->

Draft written with the `security-audit` skill (`.claude/skills/security-audit`, "Threat model draft").
Statements marked `(assumed)` are not stated anywhere in the repository: the owners confirm or correct them.

## System
Nirvana is a web browser: a Rust engine (HTML, CSS, layout, paint, the in-house JS engine `priti12`,
an own HTTP/1.1 + HTTP/2 client) shipped as `libnirvana_engine.so` inside an Android app (Kotlin, `android/`).
It loads arbitrary web pages from the internet for one local user, on that user's phone.
Tests, `examples/`, `docs/`, benches and `.github/` do not ship. The desktop examples are developer tools.

## Principals
- P1 Remote web content: any site the user visits, its sub-resources, ads and iframes, and any network
  attacker on plain HTTP. Controls: every byte of HTML, CSS, JS, images, fonts, media, HTTP headers,
  redirects, cookies it sets. Trusted for: nothing beyond its own origin.
- P2 Another site the user visits in the same app (other tab or earlier page). Controls: same as P1.
  Trusted for: its own origin's storage and cookies only.
- P3 Other Android apps on the device. Controls: intents sent to the app (`VIEW` URLs), files they share.
  Trusted for: nothing (assumed).
- P4 The user. Controls: typed URLs, settings, downloads. Trusted for: everything in their own profile.

## Assets
- A1 The user's cookies, `localStorage`, IndexedDB, Cache Storage and saved profile, per site.
- A2 Process integrity: memory safety of the engine (Rust, plus `unsafe` FFI in `nirvana_gpu`,
  the JNI layer and the `priti12` JIT executable memory).
- A3 Availability of the app: one page must not hang or crash the whole browser.
- A4 Privacy of browsing: which hosts the user visited (diagnostics log, history).
- A5 Local files of the app and of the device.

## Wanted
- W1 A page reads or writes another site's cookies or storage (SOP / cookie scoping break). Where: S2, S5. Why: A1.
- W2 Memory corruption or out-of-bounds access reachable from page content, especially through `unsafe`
  code. Where: S4, S6. Why: A2.
- W3 A page escapes the request sandbox: loads `file:` or other blocked schemes, bypasses CSP, or a
  redirect lands on a scheme or origin the gate refused. Where: S1, S2. Why: A1, A5.
- W4 One page hangs or crashes the engine (unbounded loop, allocation, recursion) past the budgets.
  Where: S3, S4, S6. Why: A3.
- W5 Script runs where the page did not allow it (CSP nonce, sandboxed iframe, `javascript:` URL from
  another origin). Where: S2, S4. Why: A1.
- W6 Personal data (full URLs, page text) written to logs or files readable by other apps. Where: S7. Why: A4.

## Not wanted
(empty in this first version: the owners add closed classes here)

## Validation
- V1 A finding names the page input (HTML/CSS/JS/HTTP bytes) a remote site sends, and the code path
  from the parser or loader entry to the effect, with file and symbol for each step.
- V2 A memory-safety finding shows the input bytes and the size or bounds check they pass.
- V3 A denial-of-service finding counts only when one page, within the default `BudgetLimits`,
  hangs or crashes the engine (not just a slow page).
- V4 Check engine behaviour with a test under `crates/*/tests` (the stress pages in
  `crates/nirvana_android/tests` are the pattern); run `cargo test --release -p <crate>`. Pages are
  local strings or a loopback server, never a live site.

## Surfaces
### S1 Network loader and HTTP client
- paths: `crates/nirvana_net/src/**`
- reached by: P1
- input: HTTP status, headers, bodies (gzip/deflate/br), redirects, TLS server, chunked framing, HTTP/2 frames and HPACK.
- invariants:
  - I1 A navigation lands only on a navigable scheme. Enforced: `crates/nirvana_net/src/sandbox.rs` `is_navigable_scheme`.
  - I2 Every sub-resource request and every redirect hop is checked against scheme, mixed-content and CSP rules. Enforced: `crates/nirvana_net/src/sandbox.rs` `SecurityGate::check`, `SecurityGate::check_redirect`, `SecurityGate::check_script_redirect`.
  - I3 Response bodies are capped. Enforced: `crates/nirvana_net/src/client.rs` `Options::body_limit`.
  - I4 DNS and connect have timeouts. Enforced: `crates/nirvana_net/src/client.rs` `resolve`, `connect`.
- sinks: decompression, frame and header parsing, cookie storage.

### S2 Cookies, origins and storage
- paths: `crates/nirvana_net/src/cookie.rs`, `crates/nirvana_net/src/web_security.rs`, `crates/nirvana_storage/src/**`
- reached by: P1, P2
- input: `Set-Cookie` headers, `document.cookie`, storage API calls with keys and values.
- invariants:
  - I5 `HttpOnly` cookies are never returned to or overwritten by script. Enforced: `crates/nirvana_net/src/cookie.rs` `get_cookie_header_value`, `put`.
  - I6 Cookies from a redirect hop are stored against the URL that answered, not the final URL. Enforced: `crates/nirvana_android/src/engine.rs` `fetch_navigation_offline_safe` (`raw_set_cookies`).
  - I7 Storage is keyed by origin. Enforced: `crates/nirvana_storage/src/cache.rs` `open`, `crates/nirvana_storage/src/idb.rs` `databases`.

### S3 HTML, CSS, layout and paint
- paths: `crates/nirvana_html/src/**`, `crates/nirvana_css/src/**`, `crates/nirvana_style/src/**`, `crates/nirvana_layout/src/**`, `crates/nirvana_gfx/src/**`, `crates/nirvana_font/src/**`
- reached by: P1
- input: markup, stylesheets, fonts, images.
- invariants:
  - I8 DOM size, stylesheet count, layout boxes and images are capped. Enforced: `crates/nirvana_android/src/sandbox.rs` `BudgetLimits`.
  - I9 Decoded image buffers are capped. Enforced: `crates/nirvana_gfx/src/image.rs` `MAX_IMAGE_BUFFER_BYTES`.
- sinks: allocation sized by page values, recursion depth, the CPU rasterizer.

### S4 JavaScript (`priti12`) and the DOM bindings
- paths: `crates/priti12/src/**`, `crates/nirvana_js/src/**`, `crates/nirvana_wasm/src/**`, `crates/nirvana_workers/src/**`
- reached by: P1
- input: script source, module graphs, WebAssembly binaries, calls into DOM and web APIs.
- invariants:
  - I10 Page scripts run under a time and iteration budget. Enforced: `crates/nirvana_android/src/engine.rs` `ScriptBudget`, `eval_budgeted`.
  - I11 JIT code pages are never writable and executable at once (assumed). Enforced: `crates/priti12/src/**/exec_mem.rs`.
- sinks: JIT executable memory, typed arrays and `ArrayBuffer` bounds, WebAssembly linear memory.

### S5 Engine, tabs and the JNI boundary
- paths: `crates/nirvana_android/src/**`, `android/app/src/main/**`
- reached by: P1 (through page effects), P3 (intents), P4
- input: navigation results, engine handles passed from Kotlin, `Surface` objects, intent URLs.
- invariants:
  - I12 Engine handles from Kotlin are resolved through the tab manager, never dereferenced raw. Enforced: `crates/nirvana_android/src/tabs.rs` `resolve_mut`, `crates/nirvana_android/src/jni_api.rs` `with_engine_mut`.
  - I13 A Rust panic never unwinds into Java. Enforced: `crates/nirvana_android/src/jni_api.rs` `catch_unwind` in every exported function.

### S6 GPU and media
- paths: `crates/nirvana_gpu/src/**`, `crates/nirvana_media/src/**`, `crates/nirvana_webgl/src/**`, `crates/nirvana_shader/src/**`
- reached by: P1
- input: WebGL calls and shaders, media containers and codecs, canvas sizes.
- invariants:
  - I14 Canvas and texture sizes are bounded before allocation (assumed). Enforced: to be named by the owners.

### S7 Diagnostics and history
- paths: `android/app/src/main/kotlin/com/nirvana/browser/engine/DiagLog.kt`, `android/app/src/main/kotlin/com/nirvana/browser/**`
- reached by: P1 (URLs), P4
- input: visited URLs and timings.
- invariants:
  - I15 The diagnostics log records host names only, never full URLs. Enforced: `DiagLog.kt` `hostOf`.

## Global invariants
- G1 `unsafe` appears only for FFI: `nirvana_gpu`, the Android JNI and NDK calls in `nirvana_android` (`jni_api.rs`, `gpu_paint.rs`, the NDK log call in `engine.rs`), the `priti12` JIT executable memory (`jit/exec_mem.rs`).
- G2 No live site is contacted by tests or audits; page inputs are local.
