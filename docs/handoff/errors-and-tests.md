# Errors, warnings and tests: handoff notes

Owner: the "errors and tests" work stream. Scope: every build error, compiler and clippy
warning and failing test across the Rust workspace and the Android app, plus CI that
keeps them at zero. Other streams own rendering, the JS engine, dead code and speed.

## Baseline (main fbeb804, CI run 50475372317, 19 Dec 2026, Rust 1.100)

| Check | Result |
|---|---|
| `cargo clippy --workspace --all-targets` | 0 errors, 0 warnings |
| `cargo test --release --workspace` | 3,556 pass, 0 fail, 3 ignored |
| Kotlin compile (`:app:compileDebugKotlin`) | 0 errors, 9 warnings |
| CI annotations | 2 (Node 20 actions) |
| Android Rust target (`aarch64-linux-android`) | not compiled in CI at all |

The 3 ignored tests are deliberate: two live-network site runs
(`top_100_sites_test`, `performance_bench_test`) and the JIT encoding dump.

## Round 1

- Kotlin: `ClippingMediaSource` constructor (deprecated in media3 1.6) replaced by its
  `Builder`; `VideoPlayerDialog` used Kotlin's `@OptIn`, which ignores media3's
  `@UnstableApi` marker, now uses `androidx.annotation.OptIn`; window bar colours go
  through `Ui.setSystemBarColors`, which only sets them below Android 15 (on 15+ the
  app is edge to edge and the setters do nothing).
- CI: checkout v5 and setup-gradle v5 (Node 24); new job that runs clippy on
  `nirvana_android` for `aarch64-linux-android`, the target that ships.
- Rust 1.101 (stable since 22 Dec, what CI installs) adds 6 clippy warnings, which CI
  printed but did not fail on: `unnecessary_lazy_evaluations` in `nirvana_gfx/background.rs`
  (3) and `nirvana_layout` `flex.rs`/`tree_builder.rs` (3). Fixed; the image size
  fallback in `tree_builder.rs` is now a plain match.
- CI now fails on any warning: clippy runs with `-D warnings` (host and Android jobs) and
  Kotlin has `allWarningsAsErrors = true`.
- `Cargo.lock` is now committed (it was gitignored), so CI and every machine build the
  same dependency versions. Only `fuzz/Cargo.lock` stays ignored.
- Local runs need `fonts-noto-core` (as CI installs) or `print_to_pdf_test` fails on Hindi.

| After round 1 | Result |
|---|---|
| clippy (Rust 1.101) | 6 → 0 warnings |
| Kotlin | 9 → 0 warnings |
| release tests | 3,556 pass, 0 fail, 3 ignored |
