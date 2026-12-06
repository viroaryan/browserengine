# Phase 1 Plan: Sub-Second Loads, 10× Style Engine, 60 FPS Blit-Shift Scroll & Zero-Freeze Android Chrome

## Measured Phase 0 Baseline (`render_probe`, release desktop)
| Site | `load_ms` | `style_ms` | `layout_ms` | `raster_ms` | Issues |
|---|---|---|---|---|---|
| Wikipedia (`Rust`) | 18,403.7 | 787.8 | 200.2 | 72.4 | `crashed=true` (`watchdog_trips=1`), 153 `overflow_x_boxes`, `\a0` literal, missing inline spaces |
| GitHub (`rust-lang/rust`) | 13,062.1 | 798.9 | 13.3 | 78.4 | Hidden menus rendered visible, dark void |
| Hacker News | 9,227.1 | 16.2 | 15.9 | 26.5 | 9.2s load on 30KB static HTML |
| Arivna | 8,442.0 | 5.2 | 5.9 | 7.6 | External CSS timed out (`rules=1`) |

## Execution Tasks
1. **Android Zero-Freeze Scroll (`activity_main.xml`, `ToolbarScrollBehavior.kt`, `NirvanaView.kt`)**
   - Overlay `bottomNavBar` inside the viewport `FrameLayout` (`layout_gravity="bottom"`, GPU `translationY` animation) so scrolling NEVER resizes `NirvanaView` or triggers `surfaceChanged()`.
   - Make `NirvanaView.onFling()` lock-free using `@Volatile` cached scroll bounds.
2. **Adaptive Fast HTTP Transport (`crates/nirvana_net/src/http.rs`, `crates/nirvana_android/src/engine.rs`)**
   - Use IPv4-first with adaptive IPv6 fallback (`AtomicBool`) to eliminate 3–4s IPv6 blackhole timeouts on dual-stack networks while keeping IPv6-only carriers fast after first probe.
   - Skip redundant inline stylesheet re-parsing in `fetch_web_fonts_from_sheets` when no `@font-face` exists and tighten font fetch deadline to `0.8s`.
3. **10× Faster `nirvana_style` + O(1) DOM Siblings (`nirvana_dom`, `nirvana_style`)**
   - O(1) `prev_sibling` / `next_sibling` element traversal in `DomTree` & `matcher.rs`.
   - Separate `before_rules` / `after_rules` indexes inside `RuleIndex`, index `[attr]` by attribute name (`by_attr`), store `Arc<ComputedValues>` in `StyleTree`, share `Arc<HashMap<String, PropertyValue>>` CoW custom properties, and carry a 64-bit Ancestor Bloom Filter during DFS.
4. **60 FPS Dirty-Band Blit-Shift Scroll & Fast Raster (`nirvana_gfx`, `nirvana_android`)**
   - Cache `cached_doc_extent` in `NirvanaEngine` (O(1) `max_scroll()`).
   - Add vertical dirty-band blit-shift scrolling (`copy_within` + narrow strip clip repaint + fixed/sticky overlay repaint).
   - 256-entry gradient LUT, fast translucent `fill_rect` scanline blend, reusable blur scratch buffers, zero-fold transform fast path.
5. **High-Impact Visual Fixes (`nirvana_css`, `nirvana_layout`, `nirvana_style`)**
   - Fix CSS quoted-string `\HHHHHH` hex escapes (`\a0` -> `\u{00A0}`).
   - Fix inter-element inline space preservation (`First appeared`, `January 20`, `GitHub Repository`).
   - Fix GitHub hidden dropdown menus & responsive `@media`/selector matching gaps.
6. **Re-Benchmark, Full Test Suite, ARM64 APK Build & Live Phone Install + Screenshots**
