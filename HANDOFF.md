# Nirvana Browser Engine — Handoff Report

**Updated:** 2026-12-12 (post-commit `955aae3`, 254 commits)
**Verification status:**
- `cargo clippy --workspace --all-targets`: **exit `0`**
- `cargo test --release --workspace --no-fail-fast`: **`1,398 passed, 0 failed, 3 ignored`** across **207 test suites** (`exit 0`)
- Android Gradle (`:app:compileDebugKotlin :app:testDebugUnitTest --no-daemon`): **`BUILD SUCCESSFUL`** (`exit 0`)

---

## 1. Current Verified State (12 December 2026)

| Metric | Verified Value | Source |
|---|---|---|
| Git history | **254 commits** (`HEAD 955aae3` + local P0 fixes) | `git rev-list --count HEAD` |
| Rust LOC (all `.rs` / `src/` only) | **190,853** total / **160,295** `src/` | direct `crates/` scan |
| Non-test `src/` panic points | **326** (`nirvana_android`: **0**, `nirvana_style`: **0**, `nirvana_net`: **0**, `nirvana_html`: **0**, `nirvana_layout`: **0**, `nirvana_css`: **1**; remaining: `priti12`: 239, `nirvana_shader`: 57, `nirvana_gpu`: 15, `nirvana_gfx`: 5, `nirvana_font`: 4, `nirvana_js`: 2, `nirvana_harness`: 2, `nirvana_core`: 1) | direct `src/` AST/regex scan (excluding `#[cfg(test)]`) |
| `unsafe_code` policy | **14 / 17** crates `#![forbid(unsafe_code)]`; **3** isolated exceptions: `nirvana_android` (JNI + `catch_unwind`), `nirvana_gpu` (Vulkan FFI), `priti12::jit::exec_mem` (`unsafe_code = "deny"` on rest of `priti12`) | `Cargo.toml` + `crates/*/src/` |
| Automated tests | **1,398 passed, 0 failed, 3 ignored** (207 suites) + Android unit tests pass | `cargo test --release --workspace` + Gradle |
| html5lib conformance | **7,028 / 7,028** tokenizer + **1,673 / 1,673** tree construction (**100%**) | `README.md` |
| test262 conformance (`priti12`) | **96.6%** language (`23,011 / 23,832`), **99.0%** built-ins (`23,665 / 23,897`), **100%** `Temporal` (`4,626 / 4,626`), **0** crashes | `README.md` |
| `priti12` speed (21 workloads) | **4.29×** Boa, **0.44×** V8 `--jitless`, Tier-1 x64/AArch64 JIT (`crates/priti12/src/jit/`) | `README.md` / `bench/RESULTS.md` |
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

## 3. Priority Next Steps (Verified Order)

1. **P1 — Wire Speculative Preload Scanner (`nirvana_html::scan_preload_hints` is currently unused in `engine.rs`!) + Pipeline Streaming:** Start fetching `<link rel="stylesheet">`, `<script>`, and hero `<img>` while HTML streams/parses to drive median load time from `4.0 s` toward `< 2.0 s`.
2. **P1 — Fix the 5 Layout Regressions from the Merged Rounds:** `sqlite.org` (`68.9 → 32.2`), `hi.wikipedia.org` (`58.8 → 39.6`), `bbc.com` (`46.6 → 27.0`), `w3schools.com` (`46.9 → 33.6`), `Bing` (`28.3 → 0.1`).
3. **P1 — SPA & Platform Unblockers:** Web Workers (thread-backed `priti12::Vm`), IndexedDB (SQLite-backed), Android `AccessibilityNodeProvider` (TalkBack), and tab crash recovery UI.
4. **P2 — Performance & Conformance:** `priti12` Tier-2 JIT (property ICs, calls, strings) + incremental GC + multi-locale `Intl` (Indian locales priority), WebAssembly MVP, WebGL 1 subset over `nirvana_gpu`, CHIPS/HSTS/SRI enforcement, and public WPT dashboard.
5. **P3 — Multi-Process Isolation & Release Engineering:** `android:isolatedProcess="true"` renderer services, Widevine L3 `MediaDrm`/EME, DevTools v0, and OEM QA matrix.
