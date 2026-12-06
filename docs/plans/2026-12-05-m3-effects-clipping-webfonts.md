# Milestone 3 — Visual Effects, Rounded Clipping, 2D Transforms & Web Fonts Plan

**Goal:** Add real visual effects and web typography via focused modular subsystems: rounded-rect `overflow: hidden` clipping, fast separable O(W×H) `backdrop-filter: blur()` frosted glass, 2D `transform` (`translate`/`scale`), `background-size`/`background-repeat` tiled gradients & cover/contain images, and `@font-face` TTF/OTF web font registration.

**Spec:** `docs/architecture/production-scale-spec.md`

## Tasks
1. **CSS & Style (`nirvana_css`, `nirvana_style`):**
   - Parse `@font-face` rules into `StyleSheet::font_faces: Vec<FontFaceRule>`.
   - Parse `transform` (`translate`, `translateX`, `translateY`, `scale`), `backdrop-filter` / `-webkit-backdrop-filter` (`blur(...)`), `filter` (`blur(...)`), `background-size` (`cover`, `contain`, `W H`), `background-repeat`.
2. **Modular Graphics Effects (`crates/nirvana_gfx/src/effects.rs`, `display_list.rs`, `builder.rs`, `canvas.rs`):**
   - `effects.rs`: separable O(W×H) 3-pass box blur for `BackdropBlur`, rounded-rect clip stack (`PushRoundedClip`), tiled gradient rasterizer (`TiledGradient`), and 2D transform offset/scale stack (`PushTransform`/`PopTransform`).
3. **Web Fonts (`crates/nirvana_font/src/webfont.rs`, `registry.rs`):**
   - `register_web_font(family, weight, italic, bytes)` loading TTF/OTF bytes into `FontRegistry` so `resolve_font` immediately serves author web fonts.
4. **Tests & Verification:**
   - Add `crates/nirvana_gfx/tests/m3_effects_test.rs` & `crates/nirvana_font/tests/m3_webfont_test.rs`.
   - Run full workspace tests, cross-compile ARM64 `libnirvana_engine.so`, rebuild APK.
