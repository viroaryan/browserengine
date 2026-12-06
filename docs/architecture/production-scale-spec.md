# Nirvana Browser Engine — Production Modular Architecture Spec

## Vision & Engineering Standards
Nirvana Browser Engine is a sovereign, pure-Rust Android browser engine (`#![forbid(unsafe_code)]` across all 12 core crates; JNI boundary isolated strictly inside `crates/nirvana_android`).

To scale toward Chrome/Firefox-class web compatibility and flagship Android UX, we eliminate monolithic files (`> 1,000` lines) in favor of focused, spec-aligned modules (target `< 450` lines per new module), each owning one well-defined responsibility and carrying direct unit + integration tests.

### Global Invariants
- `#![forbid(unsafe_code)]` strictly preserved in all 12 core crates (`nirvana_core`, `nirvana_url`, `nirvana_net`, `nirvana_html`, `nirvana_dom`, `nirvana_css`, `nirvana_style`, `nirvana_font`, `nirvana_layout`, `nirvana_gfx`, `nirvana_js`, `nirvana_adblock`).
- No Blink, WebKit, Gecko, or Skia C++ dependencies.
- Every milestone ships working, verified software tested by `cargo test --workspace`, real-world mobile renders (`1080x2400 @ 2.75x`), Gradle unit tests, and live Android device verification.

---

## Target Modular Architecture (4 Production Milestones)

### Milestone 1 — Real Interactivity, Events & Modular Web APIs (`nirvana_js`, `nirvana_android`, `nirvana_dom`)
**Problem today:** Buttons (`#how`/`#founder` links, `<form>` submits, inline `onclick`, and React/Next.js delegated buttons like `[Admin]` and `[≡]`) fail because `dom_binding.rs` (1,204 lines) creates a fresh JS object on every access (destroying framework fiber/state expandos), `events.rs` lacks capture/bubble/document/window dispatch and `removeEventListener`, Boa microtasks (`run_jobs()`) are never drained, and `engine.rs` lacks `#fragment` scrolling, `<form>` submission, and `window.location` JS navigation.

**Target module decomposition (`crates/nirvana_js/src/`):**
- `runtime.rs` — Realm lifecycle, script budgeting, microtask flushing (`run_jobs()`), `DOMContentLoaded`/`load` dispatch, navigation intent queue.
- `events.rs` — Full DOM EventTarget registry (capture + bubble phases, `once`, `removeEventListener`, `stopImmediatePropagation`, `window` + `document` + node targets, inline `on*` attribute evaluation).
- `dom/mod.rs` — Shared `DomHandle`, `NodeId -> JsObject` wrapper identity cache (`Weak`/realm-scoped `HashMap<NodeId, JsObject>`), `init_dom`.
- `dom/document.rs` — `document` bindings (`getElementById`, `querySelector`/`All`, `createElement`/`NS`, `createTextNode`, `createComment`, `createDocumentFragment`, `body`, `head`, `documentElement`, `location`, `cookie`, `readyState`, `addEventListener`/`removeEventListener`).
- `dom/element.rs` — Identity-cached `Element` / `Node` wrapper (tree traversal `parentNode`, `parentElement`, `childNodes`, `children`, `firstChild`, `lastChild`, `nextSibling`, `previousSibling`, `nodeType`, `ownerDocument`, mutations `appendChild`, `insertBefore`, `removeChild`, `replaceChild`, `remove`, `cloneNode`, `contains`, `matches`, `closest`, `classList`, `dataset`, `style`, `innerHTML`, `outerHTML`, `textContent`, `value`, `checked`, `scrollIntoView`, `getBoundingClientRect`).
- `dom/selector.rs` — CSS selector matching for `querySelector` / `querySelectorAll` / `matches` / `closest`.
- `webapi/mod.rs` — Modular browser Web APIs (`URL`, `URLSearchParams`, `Event`, `CustomEvent`, `MouseEvent`, `KeyboardEvent`, `EventTarget`, `Node`/`Element`/`HTMLElement` constructors, `queueMicrotask`, `structuredClone`, `performance`, `navigator`, `history`, `matchMedia`, `requestAnimationFrame`, `MutationObserver`, `ResizeObserver`, `IntersectionObserver`, `fetch`).

**Engine interactivity (`crates/nirvana_android/src/`):**
- `interaction.rs` (split out from `engine.rs`) — Click handling, `#fragment` anchor lookup & scroll-to-element, `<form>` ancestor discovery + control serialization + GET/POST navigation, JS-initiated `location.href` / `scrollTo` / `scrollIntoView` consumption, and `<label for="...">` focus forwarding.

---

### Milestone 2 — Spec-Grade Modular Layout & Positioning (`nirvana_layout`, `nirvana_css`, `nirvana_style`)
**Problem today:** `block.rs` (1,707 lines), `parser.rs` (1,991 lines), and `compute.rs` (1,170 lines) combine every formatting context into single files; CSS Grid lacks `fr`/`minmax`/explicit row-col placement; `position: absolute` lacks nearest positioned ancestor containing-block resolution; `position: sticky` does not pin on scroll; stacking contexts are flattened.

**Target module decomposition:**
- `nirvana_layout/src/`:
  - `block/` — Block formatting context, margin collapsing, intrinsic sizing.
  - `inline/` — Line-box builder, per-line alignment, inline-block/inline-flex atomic flow.
  - `flex/` — CSS Flexbox §9 multi-line wrapping, `flex-grow`/`shrink`/`basis`, `align-self`, `order`, `gap`.
  - `grid/` — CSS Grid track sizing (`px`, `%`, `fr`, `minmax()`, `repeat(auto-fit/auto-fill)`), row/column gaps, item spanning.
  - `table/` — Table column sizing, `colspan`/`rowspan`, baseline alignment.
  - `position/` — Nearest positioned containing-block resolution for `absolute`, viewport-pinned `fixed`, scroll-clamped `sticky`, and CSS 2.1 Appendix E stacking context tree.
- `nirvana_css/src/`: split `parser.rs` into `selector_parser.rs`, `declaration_parser.rs`, `color_parser.rs`, `media_parser.rs`, `calc_parser.rs`, `at_rules.rs` (`@font-face`, `@layer`, `@supports`, `@media`).

---

### Milestone 3 — Real Visual Effects, Clipping & Web Fonts (`nirvana_gfx`, `nirvana_font`)
**Problem today:** `canvas.rs` (1,114 lines) lacks rounded-rect clipping masks (`overflow: hidden` + `border-radius`), 2D `transform` matrices, `filter`/`backdrop-filter` blur, multi-layer `box-shadow` with spread/inset, `background-size`/`repeat`/`position` (e.g. radial dot grids), and `@font-face` WOFF2/TTF web font loading.

**Target module decomposition:**
- `nirvana_gfx/src/`:
  - `paint/clip.rs` — Rectangular & SDF rounded-rect clip stack (`PushRoundedClip` / `PopClip`).
  - `paint/transform.rs` — 2D affine transform stack (`translate`, `scale`, `rotate`, `transform-origin`).
  - `paint/effects.rs` — Multi-layer & inset `box-shadow`, separable Gaussian/stack blur for `filter: blur()` and `backdrop-filter: blur()`.
  - `paint/background.rs` — `background-size` (`cover`, `contain`, lengths), `background-repeat` (`repeat`, `repeat-x`, `repeat-y`, `no-repeat`), `background-position`, tiled gradient patterns (enabling dot-grid backgrounds like `arivna.com`).
  - `paint/raster.rs` — Core pixel blending, rounded rect SDF, bilinear image blit.
- `nirvana_font/src/`:
  - `webfont.rs` — `@font-face` URL resolution, WOFF2/WOFF/TTF/OTF decoding, per-origin face cache.

---

### Milestone 4 — Production Modular Android Browser UI (`android/app/src/main/kotlin/com/nirvana/browser/`)
**Problem today:** `MainActivity.kt` is 2,189 lines combining toolbar, home screen, tab switcher, bookmarks, history, settings, find-in-page, downloads, and omnibox suggestions.

**Target package decomposition:**
- `ui/chrome/ToolbarController.kt` — Chrome-grade adaptive dark/light top bar, scroll-collapsing behavior, security indicator, clean host/full-URL omnibox, animated loading progress.
- `ui/chrome/BottomBarController.kt` — Compact navigation bar with smooth state transitions.
- `ui/tabs/TabSwitcherSheet.kt` — Visual 2-column Tab Grid with live rendered page thumbnails, swipe-to-close, private/regular tab toggle.
- `ui/home/HomeController.kt` — Flagship New Tab page (clean search pill, editable speed-dial grid, minimal privacy shield strip, zero cartoon aesthetics).
- `ui/sheets/OverflowMenuSheet.kt`, `BookmarksSheet.kt`, `HistorySheet.kt`, `FindInPageController.kt`.
- `ui/theme/BrowserTheme.kt` — System-synced Light/Dark/AMOLED/Private token system.
- `navigation/NavigationController.kt` — Unified navigation, history stacks, `#fragment` handling, search failover, tab lifecycle.
