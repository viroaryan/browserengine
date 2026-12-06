# Milestone 1 — Real Interactivity, Events & Modular Web APIs Plan

**Goal:** Make real-world buttons, links (`#anchor` scroll), HTML `<form>` submissions, inline `onclick` handlers, and JS/React delegated event handlers work reliably by splitting the monolithic `nirvana_js` DOM binding and `engine.rs` interaction paths into clean, focused modules.

**Architecture:** Decompose `crates/nirvana_js/src/dom_binding.rs` (1,204 lines) into `dom/` (`mod.rs`, `document.rs`, `element.rs`, `selector.rs`) and `webapi/mod.rs`; add a per-realm `NodeId -> JsObject` wrapper cache so JS frameworks keep their expandos across lookups and event dispatches; implement capture+bubble+document+window `EventTarget` with `removeEventListener` and inline `on*` handlers; drain Boa's microtask queue (`run_jobs()`) after script eval, timers, and event dispatch; and split click/form/anchor/JS-nav handling into `crates/nirvana_android/src/interaction.rs`.

**Tech Stack:** Rust (`#![forbid(unsafe_code)]` in all 12 core crates), `boa_engine 0.22`, `nirvana_dom`, `nirvana_layout`, `nirvana_android`, Kotlin/Android.

**Spec:** `docs/architecture/production-scale-spec.md`

## Global Constraints
- `#![forbid(unsafe_code)]` must remain intact in `nirvana_js` and all other 11 core crates.
- All existing tests in `cargo test --workspace` must continue passing with zero regressions.
- New modules should stay focused and readable (`< 450` lines per module where practical).

## Review Focus
1. **Object identity across lookups & events:** `document.getElementById('btn') === document.getElementById('btn')` and `e.target.__reactFiber` set during hydration must still be present when `click` fires.
2. **Capture + bubble + document/window delegation:** React 18 attaches click listeners to the root container/document; clicking a `<svg>` or text node inside `<button>` must bubble through `<button>`, container, `document`, and `window` in spec order (capture down, target, bubble up).
3. **Inline `onclick` & `href="javascript:..."` / `href="#section"`:** Clicking `<a href="#how">` must smoothly jump `scroll_y` to `<section id="how">` without triggering a full network reload; clicking `<button onclick="...">` must execute the handler and re-render on DOM mutation.
4. **HTML `<form>` submit:** Clicking `<button type="submit">` or `<input type="submit">` inside `<form action="..." method="get">` (or pressing Enter in an `<input>`) must serialize named inputs and return a navigation URL (unless `submit` event calls `preventDefault()`).
5. **Microtask & `DOMContentLoaded` flush:** `Promise.resolve().then(...)` and `queueMicrotask(...)` inside scripts or click handlers must execute before layout/paint re-renders, and `DOMContentLoaded` must fire after document scripts run.

---

### Task 1: Upgrade `events.rs` to Full Capture/Bubble/Document/Window `EventRegistry`
- **Files:** `crates/nirvana_js/src/events.rs`
- Add `EventTargetId` enum (`Node(NodeId)`, `Document`, `Window`), `EventListenerEntry { callback, capture, once }`, `add_listener`, `remove_listener`, and phase-aware lookup.

### Task 2: Split `dom_binding.rs` into Modular `dom/` + `webapi/` with Wrapper Identity Cache
- **Files:**
  - Create: `crates/nirvana_js/src/dom/mod.rs`, `crates/nirvana_js/src/dom/selector.rs`, `crates/nirvana_js/src/dom/document.rs`, `crates/nirvana_js/src/dom/element.rs`, `crates/nirvana_js/src/webapi/mod.rs`
  - Modify: `crates/nirvana_js/src/lib.rs`, `crates/nirvana_js/src/runtime.rs`
  - Remove monolithic `dom_binding.rs` (re-export public items from `dom` so external callers keep working).
- Add `node_wrappers: Rc<RefCell<HashMap<NodeId, JsObject>>>` on `DomHandle` so every `NodeId` maps to one persistent JS object per realm.
- Add `pending_navigation: Rc<RefCell<Option<String>>>` and `pending_scroll_target: Rc<RefCell<Option<ScrollIntent>>>` on `DomHandle` for `window.location.href = ...`, `window.scrollTo(x, y)`, and `element.scrollIntoView()`.
- Complete core DOM/Node properties (`nodeType`, `firstChild`, `lastChild`, `nextSibling`, `previousSibling`, `ownerDocument`, `insertBefore`, `replaceChild`, `cloneNode`, `contains`, `matches`, `closest`, `classList`, `dataset`, `scrollIntoView`, `getBoundingClientRect`, `click()`, `focus()`, `blur()`).
- Add `URL`, `queueMicrotask`, `EventTarget`, `Node`, `Element`, `HTMLElement`, `MouseEvent`, `KeyboardEvent`, `DOMParser` shims in `webapi/mod.rs`.

### Task 3: Full Event Dispatch, Inline `onclick`, `DOMContentLoaded`, and Microtask Flushing in `runtime.rs`
- **Files:** `crates/nirvana_js/src/runtime.rs`
- Implement spec 3-phase dispatch (`Window -> Document -> ancestors` capture, `target`, `ancestors -> Document -> Window` bubble), inline `onclick` attribute execution, `stopImmediatePropagation`, `once` listener removal, and `context.run_jobs()` after `eval`, `eval_budgeted`, `step_timers`, and `dispatch_event`.
- Add `dispatch_document_ready(&mut self)` (sets `readyState = "interactive"`, fires `DOMContentLoaded` on `document` & `window`, drains microtasks & 0ms timers, sets `readyState = "complete"`, fires `load` on `window`).

### Task 4: Split `interaction.rs` Out of `engine.rs` — Wire `#anchor` Scroll, `<form>` Submit, `<label>` Focus, and JS Navigation
- **Files:**
  - Create: `crates/nirvana_android/src/interaction.rs`
  - Modify: `crates/nirvana_android/src/lib.rs`, `crates/nirvana_android/src/engine.rs`
- Handle clicking `<a href="#id">` (same-document fragment): find target element by `id`/`name`, scroll directly to its layout box `y` (accounting for fixed/sticky top header), re-render, and do NOT emit an external network URL!
- Handle clicking `<button>` / `<input type="submit">` inside `<form>`: fire JS `submit` event; if not prevented, build GET query URL (with current `input_buffers` values!) and return it in `HitTestResult.href` so Android navigates immediately!
- Handle clicking `<label for="id">`: focus the referenced input control!
- Consume JS `pending_navigation` (`window.location.href = ...`) and `pending_scroll_target` (`scrollTo` / `scrollIntoView`) inside `handle_click` and after script execution!
- Also wire `Enter` key in focused `<input>` to submit its parent `<form>`!

### Task 5: Comprehensive M1 Tests + ARM64 Cross-Compile + Live Phone Verification
- **Files:**
  - Create: `crates/nirvana_js/tests/webapi_events_test.rs`
  - Create: `crates/nirvana_android/tests/m1_interactivity_test.rs`
- Test: wrapper identity + React expando persistence, capture+bubble+document/window event order, inline `onclick`, microtask flush, `#anchor` scroll without reload, `<form>` submit URL serialization, JS `location.href` click navigation.
- Run `cargo test --workspace --no-fail-fast`, cross-compile ARM64 `libnirvana_engine.so`, run Gradle `testDebugUnitTest assembleDebug`, install on phone `10BD7A1MFJ0003F`, and verify tapping `"See how it works →"` (`#how`) & buttons LIVE on the phone!
