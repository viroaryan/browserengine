# Phase 2: Spec-Grade CSS, Layout Precision, WOFF2 Webfonts & Stacking Contexts

**Date:** 2026-12-06  
**Scope:** Elevate Nirvana Browser Engine from Phase 1 fast baseline to Chrome-grade visual & web-platform fidelity across typography, modern CSS cascade/selectors, intrinsic table & inline layout, and true CSS stacking contexts.

## Pillars

### 1. WOFF 1.0 & WOFF 2.0 Webfont Decoding (`nirvana_font`, `nirvana_android`)
- Add pure-Rust `wuff` (`0.2.10`, MIT, zero C deps) to `crates/nirvana_font/Cargo.toml` while keeping `#![forbid(unsafe_code)]` across all 12 core crates.
- Decode `wOF2` (WOFF2) and `wOFF` (WOFF1) payloads to OpenType/TrueType inside `crates/nirvana_font/src/webfont.rs` with a strict decompressed size cap (8 MiB).
- Enable `.woff2` / `.woff` / `data:font/...;base64,...` in `fetch_web_fonts_from_sheets` (`crates/nirvana_android/src/engine.rs`), preferring `.woff2` first.

### 2. Modern CSS Engine (`nirvana_css`, `nirvana_style`, `nirvana_android`)
- **CSS Cascade Layers (`@layer`):** Track explicit layer declaration order (`@layer reset, base, theme;`), nested dotted layers (`@layer a { @layer b {} }`), anonymous layers, and full Cascade Level 5 ordering (unlayered normal beats layered normal; layered `!important` beats unlayered `!important`; earlier layer `!important` beats later layer `!important`).
- **Live Viewport `@media` & `vw`/`vh`:** Replace hardcoded `392.0px` with `parse_css_for_viewport(css, vp_w, vp_h)` and `compute_styles_with_viewport(..., vp_w, vp_h)`. Support `min-width`, `max-width`, `width`, `min-height`, `max-height`, `height`, `orientation`, and `not (...)`. Re-evaluate raw stylesheets on viewport resize / desktop-mode toggle.
- **CSS Nesting Module 1 (`&`):** Support nested style rules and nested `@media`/`@supports`/`@layer` inside rule blocks, desugaring `&` and implicit descendant selectors into flattened `RuleSet`s.
- **Selectors Level 4 (`:has()`, `:is()`, `:where()`, `:not()`):** Full AST-based matching for `:is()`, `:where()`, `:not()`, and `:has()` (descendant, `>`, `+`, `~` relative selectors) with spec-compliant specificity (`:where()` = `0,0,0`).

### 3. Table Intrinsic Sizing & Zero Horizontal Overflow (`nirvana_layout`)
- Replace naive `estimate_subtree_width` in `crates/nirvana_layout/src/table.rs` with true `IntrinsicSize { min_content, max_content }` computation that respects block vs inline formatting, actual computed font/font-size, padding/border, and `colspan` distribution.
- Enforce column width clamping in table cells and prevent overlong unbreakable runs / `nowrap` inline spans from overflowing narrow mobile viewports (`block_flow_text.rs`, `inline.rs`, `flex.rs`).

### 4. Full CSS Stacking Contexts (`nirvana_style`, `nirvana_gfx`)
- Distinguish `z-index: auto` (`None`) from explicit `z-index: 0` (`Some(0)`) and add `isolation: isolate` to `ComputedValues`.
- Implement true recursive CSS 2.1 Appendix E / Positioned Layout 3 Stacking Context collection and painting in `crates/nirvana_gfx/src/builder.rs` so descendant `z-index` contexts hoist across non-stacking wrappers and stay isolated inside parent stacking contexts.

## Verification Criteria
- Dedicated integration tests covering WOFF2 decoding, `@layer` cascade (normal + `!important`), live `@media` viewport re-evaluation, CSS Nesting `&`, `:has()`/`:where()`, intrinsic table sizing, and nested stacking context paint order.
- Full `cargo test --workspace --no-fail-fast` green (0 failures).
- Live `render_probe` comparison on Wikipedia, GitHub, Hacker News, Arivna confirming reduced `overflow_x_boxes`, active web fonts, and fast render times.
- ARM64 `libnirvana_engine.so` + Android JVM unit tests + `app-debug.apk` built cleanly.
