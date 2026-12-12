# Nirvana Browser Engine — Handoff Report

**Updated:** 2026-12-08T20:20+05:30  
**Git state:** Working tree has **uncommitted local changes** across Phase 2 and completed Phase 3. Do **not** commit or push unless the user explicitly asks.  
**Build & verification status:** Phase 2 & Phase 3 complete (`cargo clippy --workspace --all-targets` exit `0`; `cargo test --release --workspace --no-fail-fast` `562 passed; 0 failed; 2 ignored`; `nirvana-harness` `47.2`; `bench_engines` `2.96× Boa` / `0.27× V8-jitless`; `test262` `91.9%` language & `59.8%` built-ins with `0` panics).

---

## 1. Architecture & Core Rules

- **Workspace (`crates/`):**
  - `priti12` — Custom pure-Rust JavaScript engine (**`#![forbid(unsafe_code)]`**, bytecode compiler + stack VM + mark-sweep GC + shapes/ICs + RegExp + BigInt + Promises/Generators/AsyncGenerators + TypedArray/ArrayBuffer + Proxy/Reflect + ES Modules + Direct `eval`). **Never replace or recommend V8 / SpiderMonkey / QuickJS / Boa as Nirvana's engine.**
  - `nirvana_js` — DOM/WebAPI bindings (`dom_prelude.js`, `canvas_prelude.js`, `net_prelude.js`, `webapi/`) atop `priti12` + `bench_engines.rs` benchmark suite.
  - Browser pipeline: `nirvana_html`, `nirvana_dom`, `nirvana_css`, `nirvana_style`, `nirvana_layout`, `nirvana_gfx`, `nirvana_font`, `nirvana_net`, `nirvana_adblock`, `nirvana_url`, `nirvana_android` (JNI), `nirvana_harness` (Chrome visual parity & scoring).
- **Hard constraints:**
  - Zero `unsafe` in workspace crates (except `nirvana_android` JNI boundary).
  - Never bypass CAPTCHAs / bot gates; never commit/push unasked; preserve existing rules (light color scheme, DuckDuckGo attribution, BRAVE search engine preference on device).
  - Windows host uses **PowerShell 5.1** (`;` instead of `&&` / `||`).

---

## 2. Where We Stopped

### Phase 2 (Complete & Verified before Phase 3 started)
- `cargo test --release --workspace --no-fail-fast` -> `562 passed; 0 failed; 2 ignored`.
- `cargo clippy --workspace --all-targets` -> exit `0`.
- `.\target\release\nirvana-harness.exe run --label phase2 --reuse-reference` -> `overall 46.6 | content 46.6% | blocks 72.3% | pixels 90.9%`.

### Phase 3 (JS Conformance & Performance — Complete & Verified)

**Test262 corpus location:**  
`T = C:\Users\aryan\AppData\Local\Temp\claude\s\245588305334\scratchpad\test262`

#### Test262 Results (Baseline -> Final Phase 3)
- `test/language`: `19762 / 23832` (**82.9%**) -> **`21898 / 23832` (91.9%)**, `1934` failed, **`0` panicked**, `0` skipped (`--timeout-ms 1500`, `424.76s`).
- `test/built-ins`: `13276 / 23897` (**55.6%**) -> **`14293 / 23897` (59.8%)** (**72.5%** excluding `4180x Temporal`), `9604` failed, **`0` panicked**, `0` skipped (`--timeout-ms 1000`, `296.86s`).

#### Benchmark Results (`bench/RESULTS.md` — `cargo run --release -p nirvana_js --example bench_engines`)
- **Geometric mean over 21 benchmarks:** **`2.96×` Boa** (up from `2.35×`), **`0.27×` V8 jitless** (up from `0.22×`), **`0.083×` full V8** (up from `0.064×`), **`22/22` V8 result match (`✓`)**.
- Headline speedups:
  - `05_string_build`: `270.8 ms` -> **`35.5 ms`** (`32.40×` Boa; faster than V8 jitless `36.9 ms`)
  - `08_json`: `222.8 ms` -> **`76.6 ms`** (`9.49×` Boa)
  - `03_object_alloc`: `264.7 ms` -> **`158.2 ms`** (`4.18×` Boa)
  - `18_generators`: `432.7 ms` -> **`289.4 ms`** (`1.99×` Boa)
  - `10_sort`: `733.3 ms` -> **`507.9 ms`** (`2.00×` Boa)
  - `13_typed_array`: `106.2 ms` -> **`86.1 ms`** (`2.48×` Boa)
  - `16_try_catch`: **`65.9 ms`** (faster than V8 jitless `70.1 ms`; Boa errored)

#### Workspace Tests, Clippy & Visual Parity Harness
- `cargo clippy --workspace --all-targets`: **exit `0`**, zero warnings in modified `priti12` hot paths.
- `cargo test --release --workspace --no-fail-fast`: **`562 passed; 0 failed; 2 ignored`** across `126` test runs (`exit 0`).
- `.\target\release\nirvana-harness.exe run --label phase3 --reuse-reference`: **`overall 47.2 | content 47.2% | blocks 72.2% | pixels 90.6% | 26 sites, 0 failed, 4 not scored`** (up from Phase 2 `46.6`; report: `harness/out/report.html`).

#### Landed & Verified in Phase 3
1. **Block-scope & Declaration Early Errors (`parser.rs`, `compiler.rs`)**
   - `check_block_decls`, `check_block_decls_refs`, `check_top_level_decls`, `collect_stmt_var_names` in `parser.rs`; `strip_paren(e)` cover naming in `compiler.rs` (`expr_named`).
2. **Test262 Runner Host Support (`examples/test262.rs`, `vm.rs`)**
   - `FsModuleHost` on classic scripts + `$262` (`global`, `detachArrayBuffer`, `gc`, `evalScript`) backed by `Vm::detach_array_buffer`.
3. **Generators, AsyncGenerators & Parameter TDZ (`bytecode.rs`, `heap.rs`, `compiler.rs`, `vm.rs`, `builtins.rs`)**
   - `Op::GenInit`, `BindKind::Param` TDZ tracking, `%AsyncFunction%`/`%GeneratorFunction%`/`%AsyncGeneratorFunction%` prototypes (`Realm` + GC roots), lazy generator `.prototype`, `Op::Await` before `Op::Yield` & explicit `Op::Return` in `async function*`, `yield*` async delegation, `PromiseHelperKind::WrapIterResult(bool)`, `async_gen_pump` `.return(val)`, plus prebuilt `Realm::iter_result_shape` (`make_iter_result_v` & `iter_next_v` direct slot access).
4. **Direct `eval` & `EvalDeclarationInstantiation` (`parser.rs`, `heap.rs`, `bytecode.rs`, `compiler.rs`, `vm.rs`)**
   - `parse_eval`, `EvalScopeMeta` on `Context` (GC-traced `dyn_obj`), `Op::{SetCtxMeta, DirectEval, DirectEvalSpread, DeclareEvalVar, LoadEvalDyn, StoreEvalDyn, TypeofEvalDyn, DeleteEvalDyn, CalleeEvalDyn}`, `compile_eval`, `split_param_scope`, and `EvalDeclarationInstantiation` early checks.
5. **Resizable `ArrayBuffer`, `DataView`, `TypedArray` & Built-ins (`heap.rs`, `vm.rs`, `typed_array.rs`, `collections.rs`, `builtins.rs`, `regexp.rs`, `proxy.rs`)**
   - Resizable `ArrayBuffer` (`maxByteLength`, `.resizable`, `.maxByteLength`, `.resize()`, `.transferToFixedLength()`, `.transfer()`), length-tracking + OOB checks (`typed_array_len`, `data_view_len`), `ta_copy_within` shrink/detach bounds guard.
   - `Symbol.{match, matchAll, replace, search, split}`, `RegExp.prototype[Symbol.*]`, `RegExp[Symbol.species]`, generic `.flags`, `\p`/`\P` `u`/`v` gating & Unicode property validation, `Array`/`TypedArray`/`StringBox` descriptor/property invariants, `Op::{IterStepTracked, IterCloseIfNotDone}`, `Proxy` invariants.
6. **Pure Safe-Rust Hot-Path Optimizations (`builtins.rs`, `numconv.rs`, `value.rs`, `bytecode.rs`, `compiler.rs`, `heap.rs`, `typed_array.rs`, `vm.rs`)**
   - `numconv.rs`: `write_number_to_string` allocation-free safe-integer formatter.
   - `builtins.rs`: streaming `JsonWriter` (zero `Vec<String>`/`own_keys` on shape-backed objects & dense arrays, `toJSON` prototype check skip) + `JsonParser` (`scan_unescaped` slice fast path, `keys` intern map, fast `i64` parse); precomputed-key `Array.prototype.sort` & bottom-up double-buffered merge sort; dense `Array` fast paths in `join`/`slice`.
   - `value.rs` / `bytecode.rs` / `compiler.rs` / `vm.rs`: `RopeChild::Buf` in-place amortized O(1) append (`ROPE_FLAT_THRESHOLD = 64`) + `Op::AddToLocalPop`; integer fast path in `js_rem`; inline `GetElem`/`SetElem` & `Val::Number` fast path in `typed_array.rs`; GC `slots` buffer pool reuse + `gc_threshold = (live * 3).max(32_768)`; `own_keys` & `copy_data_props` shape fast paths; `IterCloseIfNotDone` `"return"` skip; `IterState::Array` zero-clone step; `ArrayPushSpread` dense copy.

---

## 3. Suggested Next Milestones (Beyond Phase 3)

- Complete remaining Test262 gaps if desired: `$262.createRealm` in `test262.rs` (`~201` tests across `Proxy` & `built-ins`), Unicode 16 script names / `Script_Extensions` (`regexp.rs`), `SharedArrayBuffer`/`Atomics`, Stage 3 `import.source`/`import.defer`.
- Optional Phase 4+ VM speedups: NaN-boxing / compact `Val` representation (`24B -> 8B` within `#![forbid(unsafe_code)]` via enum/tagged `u64` struct), register/superinstruction lowering for loop arithmetic (`02_loop_math`, `20_sieve`), inline closure call frames (`04_array_hof`, `07_closures`).

---

## 4. Modified Files (`git status --short`)

### Phase 3 (`priti12`)
- `crates/priti12/examples/test262.rs`
- `crates/priti12/src/builtins.rs`
- `crates/priti12/src/bytecode.rs`
- `crates/priti12/src/collections.rs`
- `crates/priti12/src/compiler.rs`
- `crates/priti12/src/heap.rs`
- `crates/priti12/src/numconv.rs`
- `crates/priti12/src/parser.rs`
- `crates/priti12/src/proxy.rs`
- `crates/priti12/src/regexp.rs`
- `crates/priti12/src/typed_array.rs`
- `crates/priti12/src/value.rs`
- `crates/priti12/src/vm.rs`

### Phase 2 (previously verified, still uncommitted in workspace)
- `bench/RESULTS.md`, `bench/results.json`
- `crates/nirvana_android/src/engine.rs`, `crates/nirvana_android/tests/wpt_conformance_test.rs`
- `crates/nirvana_css/src/{parser.rs,shadow.rs,tokenizer.rs}`, `crates/nirvana_css/tests/parser_test.rs`
- `crates/nirvana_dom/src/tree.rs`, `crates/nirvana_dom/tests/dom_tree_test.rs`
- `crates/nirvana_font/src/{font.rs,registry.rs,run.rs}`, `crates/nirvana_font/tests/m3_webfont_test.rs`
- `crates/nirvana_gfx/src/{builder.rs,canvas.rs,svg.rs}`, `crates/nirvana_gfx/tests/m3_effects_test.rs`
- `crates/nirvana_js/src/dom/{dom_prelude.js,element.rs,extras.rs,helpers.rs}`, `crates/nirvana_js/src/webapi/mod.rs`, `crates/nirvana_js/tests/dom_prelude_test.rs`
- `crates/nirvana_layout/Cargo.toml`, `crates/nirvana_layout/src/{grid.rs,lib.rs,table.rs}` (and deleted `taffy_grid.rs`), `crates/nirvana_layout/tests/{block_layout_test.rs,m2_grid_position_test.rs}`
- `crates/nirvana_net/src/{sandbox.rs,security.rs}`, `crates/nirvana_net/tests/isolation_test.rs`
- `crates/nirvana_style/src/{compute.rs,properties.rs,values.rs}`, `crates/nirvana_style/tests/style_tree_test.rs`

## 5. priti12 hardening rounds 9–16 (Dec 11, 2026)

Each round landed on `main` only after the full checks below passed. Commits are titled `priti12 round N: …`.

### Where it stands after round 16 (commit `487e6e0`)
- **test262** (`crates/priti12`, `../../target/release/examples/test262 <test262>/test/<dir> --verbose`): language 22,916 / 23,979, built-ins 23,672 / 23,908, annexB 1,059 / 1,086. No new failures in rounds 13–16.
- **Workspace tests:** `cargo test --release --workspace` 1,239 passed, 0 failed. priti12 alone: 316 passed.
- **Real libraries:** `node tools/realworld/run.mjs <pkgs> ./target/release/examples/realworld` 19/19 match Node.
- **Octane** (`crates/priti12/tools/octane/run.mjs`): priti12 1038, V8 jitless ~5,000, V8 ~57,000 on the same machine.
- **JetStream 3 JS subset** (`crates/priti12/tools/jetstream/run.mjs … --iters=10 --engines=p`): geomean 14.4–14.9 (round 12: 14.08). Wall time on the test machine swings ~15%; use `valgrind --tool=callgrind` instruction counts to judge small changes.
- A Chrome-match score for the JS engine alone was not measured.

### What rounds 13–16 added
- Round 13: Knuth Algorithm D BigInt division (bigint-noble 2.2 → 10.8), direct-eval scope capture only where needed (ML +70%), frameless element-reader calls.
- Round 14: regex inputs keep their cached ASCII check and backtrack buffers (js-tokens +22%), own-keys `for-in` fast path, inline cache for absent properties.
- Round 15: shapes up to 256 properties under a global entry budget, inline cache for property reads on numbers, `toFixed` rounds exact ties up per spec.
- Round 16: string slices record their length and ASCII-ness in the string info cache.

### Suggested next work for priti12
1. **Sliced strings:** `slice`/`substring` of a long string share the parent buffer (like V8's SlicedString). OfflineAssembler spends 22% of its instructions copying in `str = str.slice(n)`.
2. Property reads on dictionary-mode objects (big namespaces like `THREE.*`) and proto accessor getters.
3. Lone surrogates: `Val::String` is `Rc<str>`, so a lone surrogate becomes U+FFFD (`"😀".slice(1).charCodeAt(0)` gives 65533, Node gives 56832).
4. Extend the baseline JIT beyond numeric-only functions.

## 6. Browser engine hardening rounds (Dec 2026, every crate except `priti12`)

Work happens on `browser/round-N` branches cut from `main`; each round is merged to `main`
only after `NIRVANA_TOKENIZER_MIN=0 cargo test --release --workspace --no-fail-fast` shows
0 failures, then both `main` and the round branch are pushed.

### Where it stands after round 36
- Workspace tests: **1390 passed, 0 failed, 3 ignored**.
- WPT reftests (`crates/nirvana_android/examples/wpt_reftest.rs`, 800×600, pixel compare
  against each test's reference), passes before round 17 work began → after round 36:
  - CSS2/tables 56 → 206, css-tables 69 → 92, css-position 103 → 138
  - CSS2/margin-padding-clear 551 → 583, CSS2/floats 60 → 72, CSS2/floats-clear 116 → 129
  - CSS2/normal-flow 562 → 573, css-flexbox 529 → 563, css-backgrounds 241 → 442
  - css-overflow 220 → 364 (line-clamp 79 → 217 of 398), css-ui 852 → 867
  - CSS2/positioning 415 → 417, css-transforms 407 → 604 (measured from round 34), css-images 202 (whole directory; `object-*` was 75 before round 17)
  - css-animations 8 → 23 of 37, css-transitions 6 of 6 (both measured from round 35)
- Known losses vs round 18:
  `css-flexbox/flexbox-baseline-multi-line-vert-001` (216 px, vertical writing mode) and
  `css-tables/paint/col-paint-vrl-rtl` (vertical-rl tables are not supported), and since
  round 33 `css-position/sticky/position-sticky-contained-by-display-table` (it passed by
  accident while inline-blocks next to an absolute box were stacked; sticky inside
  `display: table-row`/`table` boxes is the real gap). Round 35 lost four
  `css-transforms/animation/*-explicit-and-implicit-keyframes` tests that passed by
  accident: their references use static `rotate`/`scale`, which now work; round 36 got
  them back with real `@keyframes` support. Round 36 lost three
  `css-backgrounds/animations/*` tests that passed by accident (they drive the animation
  through `getAnimations()` / `currentTime`, the Web Animations API, which CSS animations
  do not expose yet).

### What rounds 17–36 added
- Round 17: `position: sticky` inside scroll containers, relative offsets on inline boxes,
  no forced 20px minimum on floats, `object-position` and clipping of replaced content.
- Round 18: auto-width tables shrink to their columns; cell widths include padding and
  border; relative offsets on rows and row groups (`table_width_test.rs`).
- Round 19: anonymous tables around loose `table-cell`/`table-row` boxes; HTML `width`,
  `height`, `align` and `cellpadding` table attributes; `display: inline-table`; floated
  inline-blocks now float; `max-width`/`min-width` on inline-blocks; captions widen
  tables; `<style>.disabled`; sub-pixel fit tolerance for text (`table_parts_test.rs`).
- Round 20: `border-spacing` (UA default 2px now applies), `border-collapse` (spacing only;
  shared borders are not merged yet), HTML `cellspacing`, `table[rules]` collapses.
- Round 21: `<col>`/`<colgroup>` widths (with `span`, min/max-width, empty fixed columns).
- Round 22: HTML `border` attribute on tables (outset table border, 1px inset cell borders).
- Round 23: exact text widths for table cells (`EXACT_TEXT_ESTIMATE` in flex.rs).
- Round 24: `thead`/`table-header-group` drawn first and `tfoot`/`table-footer-group` last,
  wherever they sit in the source (`order_table_groups` in tree_builder.rs).
- Round 25: long words no longer break unless `overflow-wrap`/`word-break` allow it (an
  old 18-character rule was removed); `text-overflow: ellipsis` now cuts text inside
  links and spans, a single over-long word in wrapping text, and puts the "…" in the
  block's font at the end edge (left in RTL) (`InlineFlowCursor.ellipsis`, `push_ellipsized`).
- Round 26: `table-layout: fixed` (`fixed_column_widths` in table.rs: `<col>` widths, then
  the first row, the rest share what is left; tables grow to fit their columns); every cell
  now fills its column exactly; `max-width` limits a cell's width.
- Round 27: SVG sizes follow browsers (inline `<svg>` with no size is 300×150, one side
  given gives the other its default; an SVG with no natural width can shrink in a flex
  row, `LayoutBox.no_natural_width`); an SVG used as `<img>` paints its root's CSS
  background; replaced elements honour `box-sizing: border-box` and CSS 2.1 §10.4
  min/max rules (`clamp_keeping_ratio` in inline.rs). Left: images with no natural ratio
  under min/max (box-sizing-012/013/022/023).
- Round 28: `column-gap` no longer leaks into `row-gap` (and the other way) in flex,
  grid and tables; percentage gaps (`row_gap_pct`/`column_gap_pct`); wrapped column flex
  lines now follow `justify-content`, auto margins and `align-content` (lines stretch by
  default, `align_content_start` for `flex-start`) (`wrap_column_lines`, flex_gap_test.rs).
- Round 29: column flex items take a definite `flex-basis` as their height (clamped by
  min/max and the content-based minimum; `column_basis_height`), growing column items are
  laid out again when a child has a percentage height, `max-height: min-content`
  (`max_height_content`), and an abspos box with `top` + `bottom` and `height: auto` is
  laid out at its inset height so percentages inside resolve (position.rs)
  (flex_percent_height_test.rs).
- Round 30: SVG files that start with a comment, `<?xml ?>` or `<!DOCTYPE>` are now
  recognised as SVG (`is_svg_bytes` looks past them; 187 background tests had drawn
  nothing); images keep their natural CSS size apart from their pixel size
  (`DecodedImage.natural`, `natural_size()`), so a 16px SVG icon lays out and tiles at
  16px instead of the 48px it is rasterized at, and `naturalWidth`/`naturalHeight` report
  it (`set_image_natural_sizes`, `__nirvanaImgNatural`); a zero-size `viewBox` paints
  nothing and extreme ratios are kept exact for `contain`/`cover`
  (svg_natural_test.rs, svg_img_natural_test.rs).
- Round 31: SVG images keep their source (`DecodedImage.vector`, `VectorSource` with
  natural width, height and ratio, any of them missing) and are drawn again, sharp, at
  the size they are shown (`svg::vector_raster`, a per-thread cache capped at 48 MB), in
  backgrounds and `<img>`; backgrounds and `object-fit` size images with missing parts by
  the CSS default sizing algorithm (`background::Natural`, `tile_size_natural`); an SVG
  without a viewBox now scales its shapes with the image (it drew them at 1/3 size).
- Round 32: the body's background reaches the canvas only when the body makes a box and
  neither it nor the root has `contain: paint` (`ComputedValues.contain_paint`), in both
  the painted canvas (builder.rs `paint_canvas_background`) and the base colour
  (engine.rs `canvas_base_color`); `el.style = "…"` sets the inline style (accessor from
  `__createStyleProxy`) and `style.cssText` reads and replaces the whole inline style
  (it wrote a junk `css-text` rule); inline declarations split past `;` inside
  `url(…)` and quotes (`split_declarations`) (page_background_test.rs).
- Round 33: line-clamp. `-webkit-line-clamp` works only on `display: -webkit-box` /
  `-webkit-inline-box` with `-webkit-box-orient: vertical` (and then wins over
  `line-clamp`); a horizontal `-webkit-box` is a flex row (`webkit_box`,
  `webkit_box_vertical`, `webkit_line_clamp` in ComputedValues). `line_clamp.rs` counts
  lines through nested blocks but not inside boxes that start their own formatting
  context (`LayoutBox.independent_fc`), hides everything after the clamp point (boxes
  are removed, nested blocks end there) and never grows the block to hold floats;
  `line-clamp: auto` clamps at `max-height` (`ClampLimit::Bottom`). The `lh` unit is the
  element's own line height (`PropertyValue::Lh`, `ACTIVE_LH_PX`; `line-height` is now
  settled before other lengths). Text beside an absolutely positioned child stays one
  inline flow (`LayoutBox::children_flow_inline`; it was laid out as loose blocks in the
  default font with its line breaks lost), and that child's static position is on the
  line when it was inline before blockifying, else below the line
  (`ComputedValues.inline_before_blockify`) (line_clamp_test.rs). Left: `block-ellipsis`
  strings, `line-clamp` in multicol, `fieldset` as its own context, empty `pre` lines.
- Round 34: static position of absolutely positioned boxes (CSS 2.1 §10.3.7). In a block
  container, a box that was inline before blockifying sits where an empty line would put
  it: beside floats (`float_ctx::band`) and moved by `text-align`; in right-to-left
  containers the static position is the right edge (`LayoutBox.static_from_right`, used
  in position.rs). `transform` no longer deletes boxes slid by -100% / 100% / -999…:
  only `position: fixed` drawers are left out (`ComputedValues.transform_offscreen`),
  everything else is drawn moved (it removed right-aligned tooltips such as
  `left: 100%; transform: translateX(-100%)`) (abspos_static_position_test.rs). Left:
  absolute boxes inside inline containers split over lines (position-absolute-in-inline
  005–012), explicit `text-align: left` in RTL (there is no `start` value yet).
- Round 35: CSS Transforms 2 `translate` / `rotate` / `scale` properties (applied before
  `transform`, folded in `fold_individual_transforms`; Tailwind v4 uses them), and the
  page's CSS on inline `<svg>` content: `transform`, `transform-origin`, `transform-box`
  (fill/stroke/view/content box, `object_bbox` in svg.rs) and presentation properties
  such as `stroke-width` (`ComputedValues.svg_decls`, `SvgCssProps`). SVG itself: a strict
  `transform` attribute parser (bad lists are ignored whole), `<style>` transforms beat
  the attribute, `preserveAspectRatio`, `<pattern>` fills (`pattern_tile`), dashed strokes
  (`stroke-dasharray`, `-dashoffset`, `-miterlimit`). `getComputedStyle` reports
  `transform` as `matrix(…)`, plus `transform-origin`, `transform-box`, `translate`,
  `rotate`, `scale`. Also: table cells honour `vertical-align: middle | bottom`
  (`align_cell_contents` in table.rs; static-position absolute boxes move with the
  content); `align-items: flex-start | start | baseline` no longer stretches items
  (`ComputedValues.align_start`); alignment values of two words (`safe center`,
  `place-content: center end`) are read whole and `safe` keeps overflowing boxes at the
  start; the legacy `-webkit-box-align/-pack/-flex/-ordinal-group/-direction` work, and
  `-webkit-box` children ignore `align-self` and the modern `flex-*`
  (individual_transform_test.rs, svg_transform_test.rs, cell_align_flex_start_test.rs).
  Left: CSS animations and transitions, a synchronous style flush for scripts
  (`getComputedStyle` in an inline script sees the last render), percentages in the
  computed `transform`, 3D `preserve-3d`/`perspective`.
- Round 36: CSS Animations and Transitions (`nirvana_style/src/animation.rs`). `@keyframes`
  (also prefixed, inside `@media`), the `animation` and `transition` shorthands and
  longhands (comma lists, `inherit`), easing (`cubic-bezier`, `steps`, `linear()`),
  delay, fill mode, direction, iteration count, play state. The engine's clock
  (`step_timers`) drives a timeline that remembers when each animation started, so
  restyles keep them running; values are sampled after the cascade (below `!important`)
  for opacity, transforms, colours, lengths and more, discrete otherwise (`display`
  stays visible while animating to/from `none`). Transitions start when a covered
  property changes and resume from the on-screen value when interrupted.
  `animationstart`/`iteration`/`end` and `transitionstart`/`end` reach scripts;
  `document.timeline.currentTime` follows the page clock. While animations run, the
  style clock steps at least every 3× the last restyle+layout cost (16–250 ms), so a
  heavy page with a spinner does not restyle every frame. The WPT harness now draws a
  frame while an animation runs and runs one frame after `reftest-wait`, as the app
  and the WPT runner do. Not done: the Web Animations API view of CSS animations
  (`getAnimations()`), `::marker`/shadow-tree keyframe scoping.

### Round 37 (unfinished, on branch `wip/round-37`, not merged to main)

Stopped partway when Aryan asked to stop. Main is still round 36. Round 37 adds the
Web Animations API on top of the engine's CSS animation timeline:

- `nirvana_style/src/web_animations.rs` (new): `Timeline::script_call(op, args)`, the
  string protocol the JS side uses (`clock`, `list`, `get`, `set`, `create`).
- `nirvana_style/src/animation.rs`: a `Clock` per animation (seek, pause, rate,
  start time), `Control` (script overrides, cancel, `updateTiming`), script animations
  from `element.animate()`, `endDelay`, the stacking-context side effect of current
  opacity/transform animations, and `__finish` events for `Animation.finished`.
- `nirvana_js/src/dom/animations_prelude.js` (new): `Animation`, `KeyframeEffect`,
  `CSSAnimation`, `CSSTransition`, `DocumentTimeline`, `element.animate()`,
  `getAnimations()`. Wired in through `__nirvanaAnim` / `__nirvanaNodeById`
  (document.rs) and `JsRuntime::set_animation_host`.
- `nirvana_android/src/engine.rs`: connects the host, restyles when a script changes
  an animation (`anim_epoch`), dispatches finish notifications.

Measured with the build before the last edit (r37c): css-animations 23 to 25,
web-animations 10 to 14 of 18, css-backgrounds 461 to 464, css-transitions 6 of 6.
The other 12 suites and the full workspace tests were not run for this round.

Left to do:
1. The last edit (a style flush so `getAnimations()` sees animations before the first
   frame, `StyleFlush` in engine.rs) does not compile yet: `StyleFlush` needs
   `#[derive(Default, Debug)]`. Fix that first.
2. Then the 3 web-animations `*-delayed-important` tests should pass (they call
   `getAnimations()` before the first frame).
3. Run the full workspace tests and all 17 WPT suites (web-animations is new), add a
   `css_animation_test.rs`-style test file for the Web Animations API, then merge.

### How to run WPT locally
1. Clone WPT sparsely (`git clone --filter=blob:none --sparse https://github.com/web-platform-tests/wpt`,
   then `git sparse-checkout add css/CSS2 css/css-tables css/css-flexbox ...`).
2. Serve it: `python3 -m http.server 8765` from the WPT root.
3. `cargo build --release -p nirvana_android --examples`, then
   `NO_PROXY=127.0.0.1 target/release/examples/wpt_reftest run <wpt-root> http://127.0.0.1:8765 css/<dir> --out out.tsv`
   (`--filter <substr>` to narrow; `shot <url> out.rgba` dumps one page).

### Suggested next work for the browser engine
- Real collapsed-border merging; vertical writing modes in tables.
- Vertical writing modes in flex baseline alignment.
- Real-site checks (heavy sites, video sites) and phone testing could not be done in the
  cloud session: real websites are blocked there and there is no device. Run them on the phone.
