# JS engine (`priti12`) handoff

Owner: the JS engine thread. `HANDOFF.md` at the repo root belongs to the browser thread;
this file holds the JS engine's status.

## How to test a round

- test262 (all four dirs), built from `crates/priti12/examples/test262.rs`:
  `target/release/examples/test262 -v <test262>/test/{language,built-ins,intl402,annexB}`.
  Compare the `FAIL` list with the previous round's; a new failure blocks the push.
  Also run `language` with `PRITI12_JIT=0` (interpreter-only paths).
- Real libraries against Node:
  `node tools/realworld/run.mjs <realjs>/pkg target/release/examples/realworld`
  (19 cases; every one must print the same output as Node).
- Speed: wall-clock times on a shared machine move by 10% or more between runs, so
  compare instruction counts: `valgrind --tool=callgrind target/release/examples/realworld <bundle>.js`.
- `cargo clippy --release -p priti12 --all-targets` must be clean (CI fails on warnings).
- Never run `cargo fmt -p priti12` (the crate is not rustfmt-formatted; it would rewrite every file).

## Round 62 (Jan 1 2027): stopped at Aryan's request, no code changed

Investigation only, nothing to merge. Next step for whoever picks this up:
- YouTube watch page logs "Class extends value undefined" from module `m=ERsVff`
  (line 1085: `class extends _.JU`). Logged script insertions show YouTube's loader
  inserts `ERsVff` (async=false) right after `OtKSJe,FHiRVe`, and our engine fired
  `load` for `ERsVff` before `OtKSJe,FHiRVe`, which defines `_.JU`. Chrome runs
  async=false scripts in insertion order. A local two-script test (slow first, fast
  second) kept the order, so the break is likely across insertions that land in
  different tasks, or between a script still being fetched and one answered from the
  cache. The loader later loads `ERsVff` again and that run works, so the page mostly
  recovers. Look at how the ordered-script list handles this.
- Checked and working, live: the YouTube watch page's like and comments entries are
  present. Taps on them were not tried yet.

## Round 61 (Jan 1 2027): a real `performance`, `hidden` as a UA rule

- New `nirvana_js/src/dom/performance_prelude.js` (after the SVG prelude): `performance`
  is a Performance (EventTarget) with User Timing 3 (`mark` options, `measure` between
  marks / navigation timing names / an options object, the spec's errors), sorted
  `getEntries*`, `clearResourceTimings`, `setResourceTimingBufferSize`, `toJSON`,
  `eventCounts`, and a working PerformanceObserver (`entryTypes` or `type` + `buffered`,
  delivered in a later task, `supportedEntryTypes`). Engine hooks
  `__nirvanaPerfResource(url, start, end, initiator, status)` and
  `__nirvanaPerfPaint(name, t)` add resource and paint entries; nothing calls them yet
  (for the page-load side: call them from the loader and the first paint). Before,
  `measure(n, a, b)` was always 0 ms, observers never fired and GitHub's route change
  threw on the missing `clearResourceTimings`.
- dom_prelude.js: `el.hidden` returns / sets "until-found" (HTML §6.1).
- nirvana_style: `[hidden]` is now the UA rule `[hidden]:not([hidden="until-found"])
  :not(embed) { display: none }` (was `!important`, and compute.rs also forced
  `display: none` after the cascade), so author CSS overrides it as in Chrome;
  `[hidden="until-found"]` gets `content-visibility: hidden` and keeps its box.
- Checked live: GitHub's Code button opens the Clone panel; Wikipedia mobile sections are
  collapsed and a tap on a heading opens one. A GitHub folder tap now routes in place,
  but this workspace's proxy refuses GitHub's `_file_tree_layout` / `latest-commit` data
  (403 "sessions are bound to their configured repositories"), so the folder shows
  "Unable to load page" here only.

Tests: `nirvana_js/tests/performance_timeline_test.rs`,
`nirvana_android/tests/hidden_attribute_style_test.rs`.

## Round 60 (Jan 1 2027): YouTube search works by tap and typing

- nirvana_style compute.rs / incremental.rs: `pointer-events: auto` was ignored (the
  value does not arrive as a `Keyword`, and only keywords were read), so anything that
  turns taps back on under `pointer-events: none` stayed dead: YouTube's whole top bar
  (search, logo, menu), and overlay patterns on many sites. Every value but `none` now
  clears the flag. The JS `getComputedStyle` said `auto` all along, so it looked right to
  scripts.
- The tap-handler focus fix (YouTube's search button focuses its box, and the engine
  used to blur it after the tap) landed from another agent at the same time; I kept
  theirs (`script_focused` / `adopt_script_focus`) and dropped mine at the rebase. My
  test for it stays in the test file below.
- site_steps example: `type:`, `enter:`, `save:`, `dl:<x>,<y>` (display-list structure
  around hit boxes at a point) and `boxes:<tag>` (layout boxes) steps.
- Checked live: YouTube search end to end (tap search, type, 12 suggestions, Enter opens
  the results); the results feed loads more as it scrolls (17 -> 36 -> 54 videos).
- For the rendering side: YouTube's search suggestion list has no background, so the
  page shows through it.

Tests: `nirvana_android/tests/tap_pointer_events_focus_test.rs`.

## Round 59 (Jan 1 2027): real taps are real events

- runtime.rs `dispatch_event_impl`: events the engine delivers were plain objects, so
  `e instanceof MouseEvent` was false and `composedPath` / `getModifierState` were
  missing. Turbo (GitHub's link handling) ignores a click that is not a MouseEvent, so a
  tap on a GitHub tab did a full page load from the app instead of the site's own
  navigation. The new prelude hook `__nirvanaAdoptEvent` gives each native event its
  interface by type (click / auxclick / contextmenu and pointer* PointerEvent, mouse*
  MouseEvent, key* KeyboardEvent, focus/blur FocusEvent, input InputEvent, touch*
  TouchEvent, wheel WheelEvent, else Event), `view = window` and `_path` for
  composedPath. MouseEvent has `which` (button + 1) and MouseEvent / KeyboardEvent have
  getModifierState.
- runtime.rs `step_timers_inner`: the microtask checkpoint after a timer callback ran
  inside the callback's small slice (1.2 s / TIMER_LOOP_LIMIT), so promise jobs a timer
  started (an `import()` evaluating a big chunk) were cut off half way: GitHub's random
  "u.l is not a function". It now runs with `flush_microtasks`' allowance.
- New example `nirvana_android/examples/site_steps.rs`: load a URL, then `js:`, `wait:`,
  `tap:` (follows a link the page let through, as the app does), `tapstay:`, `scroll:`,
  `shot:` steps.
- Checked live: YouTube search -> tap a video opens the watch page in place (same window,
  pushState, title updated); GitHub menu opens; GitHub tab tap is handled by the site
  (it then loads the page itself). GitHub code view, search, pull requests, profile,
  trending and YouTube Shorts load with 0 script errors.
- Not engine bugs: GitHub's "Cannot retrieve latest commit" on file pages is this
  workspace's proxy refusing that GitHub path; Wikipedia search answered 429 (too many
  requests from this address).

Tests: `nirvana_js/tests/native_event_interface_test.rs`.

## Round 58 (Jan 1 2027): live GitHub, YouTube, Wikipedia

Tested on the live sites through this workspace's proxy (Aryan allowed YouTube, GitHub,
Google, Wikipedia and Amazon.in on Jan 1).

- The live tests ran through the proxy support that landed in 9f741d8 (crate::proxy,
  HTTPS_PROXY / SSL_CERT_FILE); my own proxy patch from this round was dropped in
  favour of it at the rebase.
- GitHub scroll code read `document.firstElementChild.classList` and threw:
  `document.firstElementChild` / `childElementCount` came from Node.prototype accessors
  (native links have no element children for the document), because `dget` skips a name
  that is already `in` the document. They are now defined on the document itself. The
  doctype now has the document as parentNode and <html> as nextSibling.
- runtime.rs `MICROTASK_DRAIN_MS` 500 -> 5000: a drain of promise jobs (which is where
  `import()` evaluates a chunk) was cut off after 500 ms, leaving modules half run
  ("u.l is not a function" in GitHub's cookie-consent element). Chrome has no such limit;
  5 s still stops a runaway promise loop.
- module_loader.rs: the module cap was raised to 4096 in 0fbd100 (GitHub's Issues page
  needs ~140 chunks; past 96 every `import()` failed).
  Modules now download in parallel: the static imports of each fetched module
  (`static_import_specifiers`, a comment/string-aware scan) start on worker threads, and
  priti12 calls the new `ModuleHost::prefetch` when `import()` queues its job, so a
  webpack `Promise.all(chunks.map(import))` fetches together. GitHub Issues: time spent
  waiting on module downloads 8.9 s -> 0.2 s, repo module evaluation 5.7 s -> 1.3 s.
- customElements callback errors now print their stack.
- Seen, not engine bugs: YouTube's player asks "Sign in to confirm you're not a bot",
  Google answers "unusual traffic" and Amazon.in sends an AWS WAF challenge. All three
  are the sites' bot checks for this data-centre address; left alone. The proxy also
  blocks some image hosts (thumb.wikimedia.org, camo.githubusercontent.com), so those
  pictures are missing in these screenshots only.
- For the rendering side: the YouTube watch page's Subscribe button label is invisible
  (white on white).

Tests: `nirvana_js/tests/module_prefetch_test.rs`,
`nirvana_js/tests/document_children_test.rs`.

## Round 57 (Jan 1 2027): events through shadow trees

- dom_prelude.js `dispatch` builds the DOM §4.9 event path through shadow trees: a
  shadow root goes on to its host, a slotted node goes through its slot, and a
  non-composed event that started in a shadow tree stops at that tree's root. Each
  listener sees `event.target` retargeted to its own tree (a listener on the host sees
  the host, at AT_TARGET). Before, the path ended at the shadow root, so a click on a
  button inside any web component (Shoelace, Lit, YouTube's Polymer) never reached the
  host or the document.
- Shadow roots keep their own listeners (`sr.__srl`, with capture / once / signal);
  they used to be forwarded to the host, so they ran at the wrong time or not at all.
- runtime.rs `dispatch_event_impl`: a tap or key event whose path crosses a shadow
  host or starts in a shadow tree is handed to the prelude's dispatch
  (`__nirvanaDispatchPath`); native events get `composed` (UI events true; change,
  load and the like false), and the native stopPropagation sets the prelude's flags.
- Not done: composedPath() still lists nodes inside closed shadow trees.
- New pages, all pass: Shoelace, Bootstrap 5 (dropdown, modal, collapse, tooltip),
  Floating UI, Socket.IO (websocket transport, acks).

Tests: `nirvana_js/tests/shadow_events_test.rs`.

## Round 56 (Jan 1 2027): SVG geometry, IndexedDB schema, XHR on blob: URLs

- New `nirvana_js/src/dom/svg_prelude.js` (after the XPath prelude): getBBox,
  getCTM/getScreenCTM, getBoundingClientRect/getClientRects for shapes inside an <svg>
  (marked `__nirvanaKeep` so `__nirvanaAdoptNatives` leaves them; that check now looks at
  methods as well as getters), getTotalLength/getPointAtLength/isPointInFill/
  isPointInStroke, getComputedTextLength, createSVGPoint/Matrix/Rect/Number/Length/
  Transform, viewBox, animated lengths (`el.width.baseVal.value`), `transform.baseVal`
  with consolidate(), ownerSVGElement/viewportElement. Geometry comes from attributes:
  paths (all commands, arcs by center conversion) and rounded rects are flattened; text
  uses `__nirvanaMeasureText`. dom_prelude.js now has the SVG element interfaces
  (SVGPathElement, SVGRectElement, ..., SVGGeometryElement) and maps tags to them.
  Leaflet found no `createSVGRect`, so `getRenderer` got null and `L.circle(...)`
  threw; it now draws.
- idb.rs: `objectStoreNames` is a DOMStringList (sorted, `item`, `contains`) on
  databases and transactions (a versionchange transaction reads the database's live
  list); IDBObjectStore `keyPath`, `autoIncrement`, `indexNames`; IDBIndex `keyPath`,
  `unique`, `multiEntry`, from the new `IdbEngine::tx_store_schema` in nirvana_storage
  (read-only). Dexie failed to open any database before.
- net_prelude.js: XMLHttpRequest GET/HEAD on blob: URLs answers from the blob (axios on
  object URLs gave "Network Error").
- New library pages, all pass: Swiper, GSAP, Quill, CodeMirror 6, KaTeX, highlight.js,
  date-fns, jsPDF, PapaParse, qrcode, Fuse, i18next, Leaflet, Dexie, axios.
- Seen in screenshots, for the rendering side: KaTeX's fraction and square-root layout
  is jumbled (inline-block / vertical-align stacking), Leaflet's popup box is laid out
  wrongly, and Devanagari in bold text (the OK line on pdf-csv-qr.html) draws as boxes.

Tests: `nirvana_js/tests/svg_geometry_test.rs`, `nirvana_js/tests/idb_schema_xhr_blob_test.rs`.

## Round 55 (Jan 1 2027): XPath; more framework and network pages

- New `nirvana_js/src/dom/xpath_prelude.js` (evaluated after the range prelude): XPath
  1.0 over the node wrappers: `document.evaluate`, `createExpression`,
  `createNSResolver` (on Document.prototype and `document`), `XPathEvaluator`,
  `XPathExpression`, `XPathResult` (all result types, iterators and snapshots). All
  axes but `namespace`, every node test, predicates, `|`, operators and the core
  function library; HTML names match case-insensitively; no variables or namespace
  resolution (a prefixed name matches its local part). htmx 2 threw
  "XPathEvaluator is not defined" on load and did nothing; now works.
- More pages, all pass: Vue 3 + Vue Router + Pinia, Preact Signals, Chart.js,
  SortableJS, Yup, History API routing (needs an http page URL; file pages are
  about:blank). With a local node server (`round55-pages/server.mjs`, port 8766;
  serve the pages folder): htmx hx-get/hx-post, WebSocket chat, EventSource, API
  infinite feed with IntersectionObserver, JSON POST.
- Found, not fixed (network layer): `fetch()` delivers a streamed body in one piece
  at the end (`nirvana_js/src/net.rs` waits for the whole `nirvana_net::Response`), so
  `res.body.getReader()` gets one read where Chrome gets one per chunk, and sites that
  type out a streamed answer (AI chat) show it only when it is complete. Needs a
  streaming read in nirvana_net like `nirvana_net::sse` has, then chunk messages through
  `pump_network` into the Response's ReadableStream.

Tests: `nirvana_js/tests/xpath_test.rs`.

## Round 54 (Jan 1 2027): framework pages; template contents

- New test pages (built from npm with esbuild in /home/user/realjs/build, copies in
  /mnt/project-files/screenshots/js-engine/round54-pages): Alpine, Lit (shadow DOM,
  slots), Svelte 5 (runes, bind, each, if), React server HTML + hydrateRoot (the
  Next.js pattern), Tailwind v4 in-browser build, IntersectionObserver lazy images and
  infinite scroll, ResizeObserver, fetch/Response streams, blob fetch, Web Worker.
  All pass (`STATUS OK` in js_errors_probe output).
- Fixed: a parsed `<template>`'s children stayed the template's own children until
  `.content` was first read, so Alpine's x-for walked into them and set up the inner
  elements without their loop scope ("Alpine Expression Error: t is not defined").
  `create_element_object` now moves them into the content fragment when the template
  is first wrapped (`helpers::ensure_template_content`, shared with
  `__nirvanaTemplateContent`); templates with a declarative shadow root mode keep
  theirs for the renderer.
- Seen, not changed: Lit falls back to a `<style>` in the shadow root (no
  `adoptedStyleSheets`), which renders the same.

Tests: `nirvana_js/tests/template_content_test.rs`.

## Round 53 (Jan 1 2027): one pass to move the natives onto Node.prototype

- dom_prelude.js `__nirvanaAdoptNatives` (once per realm): the wrapper prototypes' own
  copies of the native method and accessor names are now removed in one pass over each
  prototype's own keys, instead of testing every native name on every one of ~150
  prototypes. Warm realm 83M -> 73M instructions; realm_bench about 14.7 -> 14.1 ms
  (noisy). The remaining cost of that function is the scan of every global for element
  constructors.
- Tried and dropped: sharing shape key lists between a shape and its child in chunks
  of 32 (different from round 46, which moved the key -> slot index map along instead of
  copying it; this was the key list itself). It cut `transition_shape` only from 8.1M to
  7.0M per realm and cost more elsewhere (a 32-cell chunk for every small shape), so the
  realm got slower (81M -> 83M); reverted.

Tests: `nirvana_js/tests/lazy_css_tables_test.rs` (native_node_methods_sit_on_node_prototype).

## Round 52 (Jan 1 2027): less JS set-up per page

- In the app the commit thread is warmed at start-up, so every page pays the warm realm
  set-up (realm_bench, about 20 ms), 14 ms of it running the built-in preludes.
- cssom_prelude.js: the ~1,200 `CSSStyleDeclaration.prototype` IDL accessors are
  defined by `ensureIdl()` on the first declaration (`makeDecl`, `getComputedStyle`)
  instead of at set-up. Element `style` objects are proxies over a raw object and do
  not use these accessors. Reflection on `CSSStyleDeclaration.prototype` before any
  declaration exists shows no per-property accessors yet.
- document.rs PROXY_HELPERS: the CSS property-name set behind `'x' in el.style` is
  built on first use (`__cssProps()`).
- dom_prelude.js: the ~90 `on<event>` handler accessors share one getter/setter pair
  across HTMLElement, SVGElement and Document prototypes.
- realm_bench warm 19.7 -> 14.7 ms; page-load bench warm `realm` column 18.8-20.9 ->
  14.7-16.8 ms.
- Found, not fixed yet: `Heap::transition_shape` copies the whole entry list at each
  new property, about 8M instructions (10%) per warm realm from the big prototypes.
  Sharing the list between a shape and its child (append in place when the parent is
  the list's tip) is the next step; the hot `get_data_at` / `set_data_at_checked`
  paths must not get slower.

Tests: `nirvana_js/tests/lazy_css_tables_test.rs`.

## Round 51 (Jan 1 2027): big page scripts parsed lazily; window.event

- Page scripts of 128 KB or more (`vm::LAZY_PARSE_MIN_BYTES`) go through
  `parse_script_skipping` (round 50) in `vm::compile_page_script`, used by
  `compile_script_cached` (so by `Vm::eval` / `eval_v`): bodies of plain functions not
  called at once are parsed when first called. A failed lazy parse or compile falls back
  to the full parse, so a real error is reported as before. The one visible difference:
  a syntax error inside a body that never runs is not reported, and one in a body that
  runs later is thrown as a SyntaxError at that call (browsers differ here too: V8's
  preparser finds most of them up front). Smaller scripts, so all of test262, are
  parsed in full as before.
- `parse_function_at` (lazy compile of one function) skips the function's nested bodies
  too when the source is that big (`Parser::no_skip_next` keeps the asked-for body
  itself parsed). `no_skip` is now taken at the start of `function_rest`, before the
  parameters, whose default values may hold functions.
- `Compiler::lazy_function`: a skipped body no longer counts its `#` bytes (the skipper
  stops at a real `#name`), so functions with `"#"` in a string stay lazy.
- `skip_function_body`: a `/` after the `)` of `if (...)`, `while (...)`, `for (...)`
  starts a regular expression.
- typescript.js (9 MB) 452 -> 260 ms to load; whole page in the app's probe: TypeScript
  page 650 -> 505 ms, d3 90 -> 69 ms, Babel 710 -> 650 ms, Prettier 135 -> 120 ms.
- `window.event`: set while an event is dispatched, in the DOM prelude's `dispatch`
  (script `dispatchEvent`/`click()`) and in `JsRuntime::dispatch_event_impl` (taps),
  restored after; `'event' in window` and undefined outside a dispatch.
- Test pages for 8 more libraries (Babel JSX + React, marked, Handlebars, RxJS, Lodash,
  Moment, Day.js, Immutable, Zod, TypeScript, Prettier) in
  /mnt/project-files/screenshots/js-engine/round51-pages; all pass.
- robustness_test: 30,000 nested functions (390 KB) now run, as in browsers, instead
  of being a nesting SyntaxError.

Tests: `priti12/tests/round51_lazy_page_script_test.rs`, `nirvana_js/tests/window_event_test.rs`.

## Round 50 (Jan 1 2027): built-in scripts read without their function bodies

- `parser::parse_script_skipping` and `Vm::precompile_builtin_script` (used by
  nirvana_js's `eval_cached_prelude!`, so every prelude): the bodies of plain
  `function`s that are not called at once are not parsed; the parser reads their tokens
  to the closing brace (`Parser::skip_function_body`, which rescans regular expressions
  and template continuations) and keeps the identifiers they mention
  (`FunctionBody::Skipped`). Such functions are compiled lazily from the source anyway,
  which parses them then. The compiler's capture walk counts every mentioned name as
  mentioned and assigned (`Refs::unparsed`), a superset of what the body does. A
  function expression after `(` or `!` (probably called at once), methods, arrows,
  generators and async functions are parsed in full; a body that mentions `eval`, `with`
  or a `#private` name is parsed in full; a skipped function the compiler has to compile
  now after all (in a class, say) is parsed there (`parse_function_at`). If the fast
  parse or its compile fails, the normal full parse runs (set PRITI12_DEBUG_BUILTIN to
  see such a fallback; none of the current preludes falls back).
- Early errors inside a skipped body show only when it is compiled, so this is for
  built-in code only, never page scripts.
- First realm of a process (the app's start-up warm-up) 499M -> 441M instructions,
  about 91 -> 80 ms with process start; later realms unchanged. 589 KB of the 688 KB of
  preludes is skipped, but most of those functions run while the realm is set up, so
  they are parsed then anyway.
- Also in this round: statement lists built through a shared stack (`stmt_scratch`) and
  an FxHash Refs cache (8ae07ef), about 1.5% of parse+compile.

Tests: `tests/round50_builtin_skip_test.rs`.

## Round 49 (Jan 1 2027): element wrappers built in one step

- New `Vm::new_host_object_with(host_id, proto, template, props)` (priti12, exported with
  `HostProp`): makes a host object with its own properties in one step. The first object
  of a template walks the shape transitions once; later ones with the same names and
  property kinds get that shape and their slots directly (`Vm::host_shapes`). A layout
  that no longer matches the template builds its own; one too big for a shape falls back
  to adding the properties one by one.
- `element::create_element_object` uses it for the adopted (normal) case: `__nodeId`,
  `nodeType`, `ownerDocument` and, on elements, the lazy `style`/`classList`/`dataset`
  accessors. Dashboard page script 80.7M -> 76.8M instructions (defining the wrapper's
  properties 11.5M -> 5.7M).

Tests: `tests/round49_host_object_test.rs`.

## Round 48 (Jan 1 2027): cheaper element wrappers

- Wrapping a new DOM node (`element::create_element_object`) called the prelude's
  `__NirvanaProtoFor` for every node (a JS call that lowercased the tag and searched the
  SVG tag list with `indexOf`): 27M of the 103M instructions of the dashboard page's
  script. `extras::assign_prototype` now keeps each (node type, tag) answer in the realm's
  `__NirvanaProtoCache` (a null-prototype object, which also keeps the prototypes
  reachable) and reads it first. `tagProtos` is fixed once the prelude has run, so the
  answer for a pair never changes.
- Dashboard page script (`examples/eval_file`, app.js building about 4k nodes) 13 -> 9 ms;
  page-load benchmark cold `script` spa 53.0 -> 49.1 ms, the others within noise.
- Next: every wrapper still gets about eight own properties (`__nodeId`, `nodeType`,
  `ownerDocument`, the lazy `style`/`classList`/`dataset` accessors, `nodeValue`): 11M of
  the 81M left. They could live on the prototypes. Cold loads spend about 60 ms of the
  first realm compiling the preludes (the app's start-up warm-up hides it).

Tests: `crates/nirvana_js/tests/proto_cache_test.rs`.

## Round 47 (Jan 1 2027): code cache for classic scripts

- `vm.rs` `compile_script_cached` (used by `Vm::eval`, so every page script the browser
  runs): a classic script of 2 KB or more is parsed and compiled once per thread and kept,
  keyed by source and script name (hash, then full compare), least recently used first
  out, at most 48 scripts and 6 MB of source. Each run gets a `fresh_copy` (inline caches,
  templates and lazy-compile slots of its own); lazily compiled function bodies are shared,
  as the preludes already do. Syntax errors are not kept.
- Page-load benchmark (warm = the page loaded once before in the same process, like a
  reload or the next page of the same site; median of 5): `script` news 25.7 -> 7.5 ms,
  wiki 15.7 -> 6.8, shop 27.6 -> 4.5, docs 10.8 -> 4.2, feed 24.3 -> 10.3, spa 52.7 ->
  21.4; total of the six pages 625.9 -> 497.6 ms; peak RSS unchanged (114 to 146 MB).
  A first visit is unchanged.
- The test262 runner also reuses its harness files now (intl402 42 -> 24 s).

Tests: `tests/round47_code_cache_test.rs` (same script in new realms and twice in one realm,
syntax errors, different sources).

## Round 46 (Jan 1 2027): faster page script set-up, framework pages, event names

Real sites cannot be fetched from the build machines (the network allows almost no
hosts), so framework apps were built from the real npm builds of React 18, Vue 3,
Preact 10, jQuery 3 and d3 7 and loaded with `examples/js_errors_probe.rs`: all five
render, update on timers and respond to clicks (screenshot in the project files,
`screenshots/js-engine/round46-frameworks.png`). d3's axis tick labels (SVG `<text>`) do
not paint: that is rendering, not JS.

- **Shape key index handed on, not copied** (heap.rs): every property added to an object
  cloned its shape's whole key -> slot map, so building a prototype with n methods cost
  O(n^2). The index is now built on first lookup and moved to the new shape at a
  transition (the old shape rebuilds its own only if looked up again). Script realm
  set-up (`examples/realm_bench.rs`) 27.3 -> 19.1 ms; page-load benchmark (warm, median
  of 5) realm 24.0 -> 19.9 ms on every page, peak RSS about 155 -> 131 MB.
- **Event types are case-sensitive** (nirvana_js events.rs, runtime.rs): listeners were
  keyed by the lowercased type, so a "Click" listener ran for "click".
- **Document has the GlobalEventHandlers** (`document.onclick` and the rest) in the DOM
  prelude's handler block.
- Tried and dropped: copying a prelude's nested functions per realm only when first used
  (`fresh_copy` is 25M instructions per realm); no gain, since realm set-up creates a
  closure over nearly every function anyway.

Next candidates: the shape `entries` Vec is still cloned per transition (about 18M
instructions per realm); page script parse+compile runs at 20 to 27 MB/s (about half of
the "script" column on the bundle pages), malloc is a fifth of it.

Tests: `tests/round46_shape_index_test.rs` (priti12), `tests/event_names_test.rs`
(nirvana_js).

## Round 45 (Dec 31 2026 - Jan 1 2027): sparse arrays and spec fixes

test262 built-ins 23,840 -> 23,871 (37 failures left); language 23,966, annexB 1,060,
intl402 3,420 unchanged, no new failures.

- **Sparse arrays:** new `ObjectKind::SparseArray(u32)` (heap.rs). Elements are ordinary
  own properties in dictionary mode; only the length is kept. Arrays switch to it
  (`Vm::make_sparse`) when an index or length passes `MAX_DENSE_ELEMENTS`, or a write
  leaves a gap of a million holes that is also most of the array (`should_go_sparse`), so
  `ids[123456789] = x` no longer allocates 2 GB and `a[2 ** 31] = 1` or
  `new Array(4294967295)` no longer throw "too large for this engine".
  Covered: [[Set]], [[DefineOwnProperty]] (ArraySetLength via `sparse_truncate`),
  `define_v`, `own_slot`, own keys, delete, freeze, isFrozen, IsArray, toString tag, JSON,
  `new Array(n)`, the Sink used by slice/splice-like methods. Builtins' dense fast paths
  skip it and fall back to the generic code. Sparse arrays never turn dense again.
- Own keys: frozen dense arrays listed `length` twice; String objects now put index
  properties above the string's indices before `length`.
- for-in on an array element defined non-enumerable listed it anyway.
- toExponential/toPrecision round exact halves up (`sci_half_up`): `(25).toExponential(0)`
  was "2e+1".
- Reflect.set with a receiver other than the target goes through the receiver's own
  descriptor (no setter call); Reflect/Object.defineProperty do ToPropertyKey first.
- %Object.prototype% refuses a new prototype (immutable prototype exotic object).
- Sloppy functions with non-simple parameters get an unmapped `arguments` with the
  %ThrowTypeError% `callee` (`FunctionCode::unmapped_args`).
- `new proxy()` without a construct trap keeps the proxy as newTarget.
- vm_test `huge_sparse_writes_raise_range_error_instead_of_aborting` now expects the spec
  results (Node's) instead of the old RangeErrors.
- New probe `crates/nirvana_android/examples/js_errors_probe.rs`: loads real sites like
  the app and lists the script errors each one hit, plus a PNG.

Tests: `tests/round45_sparse_arrays_test.rs` (15 cases, expected values from Node).

## Round 44 (Dec 31 2026): built-in conformance fixes

test262 built-ins 23,791 -> 23,840 (68 failures left); other directories unchanged.

- **Missing built-ins:** `Symbol.prototype[@@toPrimitive]` (collections.rs);
  `%AsyncIteratorPrototype%[@@asyncDispose]` (iterator_helpers.rs, calls `this.return()`
  and settles a promise, rejecting instead of throwing); `%AbstractModuleSource%` (a realm
  intrinsic, `Realm::abstract_module_source`, not a global; `Vm::abstract_module_source()`
  lets a host expose it, and the test262 runner puts it on `$262`);
  `%StringIteratorPrototype%` (`Realm::string_iterator_proto`, its own `next` that checks
  for a string iterator, tag "String Iterator").
- **Async generator methods** with a `this` that is not an async generator return a
  rejected promise (AsyncGeneratorValidate) instead of throwing or hanging.
- **Object.values/entries** re-read each key's descriptor when they reach it
  (`enumerable_own_values`), so a getter that deletes or hides a later key is honoured;
  proxies see ownKeys, getOwnPropertyDescriptor and get in spec order.
- **Small fixes:** `Math.hypot()` is +0 and scales to avoid overflow; `BigInt` is a
  constructor whose [[Construct]] throws; `BigInt.asIntN/asUintN` use ToIndex;
  `BigInt.prototype.toString` checks `this` before the radix; `Number.parseFloat/parseInt`
  are the global functions; `Object.setPrototypeOf(null)` throws; `Object.groupBy` and
  `Map.groupBy` check the callback before iterating.

Tests: `tests/round44_builtins_test.rs` (8 cases, expected values from Node).

Left in built-ins: arrays with lengths near 2^32 (17, dense arrays only), lone surrogates
(about 25, strings are UTF-8), `Object.defineProperties` key order through proxies,
async-generator return with a broken promise, and a few single tests.

## Round 43 (Dec 31 2026): test262 conformance fixes

test262 language 23,948 -> 23,966 (13 failures left); other directories unchanged.

1. **Text and bytes imports** (import-text and import-bytes proposals):
   `import t from './f' with { type: 'text' }` gives the file as a string, `type:
   'bytes'` a Uint8Array over an immutable ArrayBuffer. `module_graph::ModuleType` comes
   from the `type` attribute (`ModuleInfo::types`, parallel to `requests`), and the
   module map is keyed by `(realm, url, type)`, so one file imported as JavaScript and as
   text gives two modules. `import(x, { with: { type } })` passes the type too, and reads
   the attributes as EnumerableOwnProperties (proxy traps included). `ModuleHost` has a
   new `fetch_bytes` (default: the text's bytes); the test262 host reads raw files. A
   `.json` URL imported without a type is still a JSON module, as before.
2. **`__proto__` in object literals:** a repeated `__proto__: v` is reported by
   `check_no_cover_init` (only when the literal stays an expression), so
   `({ __proto__: x, __proto__: y } = v)` is a valid assignment; `{ __proto__ }` defines an
   own property instead of setting the prototype; `__proto__: function () {}` gives the
   function no name.
3. **`new import.meta`** parses (it throws TypeError when run); `new import(x)` and the
   `import.source`/`import.defer` calls are still SyntaxErrors.
4. **`var arguments`** no longer replaces the arguments object (§10.2.11 steps 16-17: only
   a parameter, function or lexical declaration named `arguments` does).

Tests: `tests/round43_conformance_test.rs` (3 cases, expected values from Node).

Left in language: lone-surrogate string comparisons (strings are UTF-8), source-phase
imports (no WebAssembly), two direct-eval corner cases, completion values of `try`,
assignment through a deleted `with` binding, and async-generator return timing.

## Round 42 (Dec 31 2026): proper tail calls

ES2015 requires proper tail calls in strict mode code: a call whose result the function
returns unchanged must not keep the caller's frame. Without them, 34 test262 `tco-*`
tests (100,000-deep tail recursion) hit "Maximum call stack size exceeded"
(`MAX_FRAMES` is 10,000).

- **Where it happens:** the interpreter's `Op::Call` fast path (plain closures), and
  `exec_direct_eval` when the callee named `eval` is not `%eval%`. No new opcode and no
  compiler change: a call is in tail position when the next op is `Return`, or a `Jump`
  to a `Return` (`Vm::returns_next`). The compiler only emits that shape when the result
  goes straight back: `return` inside a `finally`, an iterator loop or a `using` scope
  emits cleanup first (`needs_exit_cleanup`), and async generators emit `Await`.
- **When:** the calling code is strict and its frame is a function frame with nothing
  left to do on return (`Vm::tail_call_ok`): called from bytecode (not `stop`), not a
  constructor (`construct`, class constructors), not a generator or async body, no active
  `try` handler (a `catch` body of a try without `finally` qualifies, as the spec says),
  no shared derived-constructor `this` cell.
- **How:** `drop_frame_for_tail_call` pops the frame, restores its saved realm, removes
  its locals and operand values below the new call's callee/`this`/arguments, and the new
  frame is pushed where the dropped frame's caller left it. Errors raised after the drop
  return without `tri!` writing the old frame's ip (`tri!` now checks the frame exists).
- **Visible effect:** error stack traces in strict code omit frames that made a tail call
  (as in Safari, the one browser engine that implements this). Sloppy-mode code and
  calls that are not in tail position are unchanged.

Numbers: test262 language 23,914 -> 23,948 (all tail-call tests pass; JIT on and off);
built-ins, intl402, annexB unchanged. Realworld callgrind slightly lower (babel 9.51G ->
9.45G, acorn 5.95G -> 5.92G).

Tests: `tests/round42_tail_calls_test.rs` (12 cases; the `deep_` ones follow the spec,
the rest match Node).

## Round 41 (Dec 31 2026): built-ins that allocated on every use

Allocation counts (callgrind) on babel, acorn and typescript pointed at a few built-ins
and property reads that made garbage on every call.

1. **Iterator `next()`** (`builtins::iterator_next`, the `next` of the built-in array,
   Map, Set and string iterators) made two key strings and grew a fresh object per call;
   it now uses `Vm::make_iter_result_v` (the shared `{ value, done }` shape).
2. **`bind()`** read `length`/`name` through full lookups and added both properties one
   at a time. A target still on the shared closure shape has them in slots 0 and 1, and
   the bound function is built directly on that shape (same keys, order and attributes).
3. **`for (k in o)`** cloned the whole iterator state, key list included, on every step
   (`iter_next_v`), so a loop over n keys copied n^2 keys. Steps now read the list in
   place. Script iterators whose `next()` returns a literal `{ value, done }` (the shared
   result shape) are read from the slots instead of two `[[Get]]`s.
4. **`typeof`** pushes one of eight per-thread strings (`type_string`) instead of a new
   one. **`str[i]`** reads the character directly in `get_elem_v`, and **number keys**
   below 1024 come from a per-thread table (`index_key`); larger ones are written into a
   stack buffer (one allocation, not two).
5. **Bug fixed**: an index past the end of a string (`"ab"[5]`) returned `undefined`
   without looking at `String.prototype`; it now does the normal lookup.

Numbers (callgrind instructions, Round 40 -> Round 41): typescript 3.34G -> 3.15G
(-5.9%); babel 9.88G -> 9.51G (-3.7%); react-ssr 808M -> 775M (-4.1%); acorn 6.09G ->
5.95G (-2.2%); lodash 384M -> 380M (-1.1%); prettier, d3, three-math flat. test262
unchanged in all four directories (JIT on and off).

Tests: `tests/round41_builtin_fast_paths_test.rs` (9 cases, expected values from Node).

Next ideas: acorn (7x Node) spends ~138 instructions per bytecode op; fetching and
dispatching an op is ~15 of them and calls are the rest of the big items (`Frame` is
~160 bytes; moving `home`, `new_target`, `this_cell`, `construct` and `generator` behind
one optional box would shrink every push and pop).

## Round 40 (Dec 31 2026): smaller syntax tree, cheaper tokens

Round 39's profile still had parse+compile spending most of its time moving and
allocating syntax tree nodes and tokens.

1. **Smaller nodes.** `Stmt` was 160 bytes because of `try` (the inline `CatchClause`)
   and `for` heads; `Stmt::Try.handler` is now `Option<Box<CatchClause>>`,
   `ForInit::Var` holds `Box<VarDecl>` and `ForHead` holds `Box<Pattern>`: `Stmt` is
   72 bytes. `Expr` 72 -> 64: `RegExp` keeps `Box<str>`s and the template variants keep
   boxed slices. Every `Vec<Stmt>`/`Vec<Expr>` and every move of a node is smaller.
2. **Smaller tokens.** `TokenKind::Template { text: Box<(cooked, raw)>, tail }` and
   `TokenKind::RegExp(Box<(pattern, flags)>)`: `Token` 80 -> 56 bytes, copied on every
   `advance`, `peek` and checkpoint. The parser takes those payloads out of the current
   token instead of cloning them.
3. **Integers without text.** `scan_number` reads a plain run of up to 15 digits (`0`,
   `42`, `1000`) straight into an f64; separators, fractions, exponents, BigInts and
   longer runs take the old path through a `String`.
4. **Reserved words** are a `match` (`is_reserved_word`, `is_strict_reserved_word`)
   instead of a linear scan of a 36-word list on every identifier.
5. **Lazy placeholders** share one `Rc<str>` name between `LazyFn` and its
   `FunctionCode` and reuse per-thread empty `call_names`/`prop_ic_map` slices (3 fewer
   allocations per lazily compiled function).

Numbers (callgrind instructions, Round 39 -> Round 40): shop bundle parse+compile
146.3M -> 127.6M (-12.8%); typescript 3.58G -> 3.34G; d3 355M -> 331M; three-math
592M -> 560M; prettier 619M -> 591M; lodash 395M -> 384M; babel 9.99G -> 9.88G.
test262 unchanged in all four directories (JIT on and off).

Tests: `tests/round40_small_nodes_test.rs` (10 cases, expected values from Node).

Next ideas: the compiler's own declaration lists still use `String` names
(`collect_names`, `(String, BindKind)`), ~4k allocations on the shop bundle; moving them
to `Name` touches the scope code. The AST is still one allocation per node.

## Round 39 (Dec 31 2026): shared identifier names, byte-wise punctuators

Profiling the page-load bundles after Round 38 showed about 30% of parse+compile time in
malloc/free; the lexer made a fresh `String` for every identifier it read (34.6k of the
305k allocations in the 213 KB shop bundle).

1. **`crate::name::Name`** (`src/name.rs`): an `Rc<str>` newtype. The lexer owns a
   `NameTable` and interns every identifier, so all `length`s in a script share one
   allocation and cloning a name is a reference-count bump. `Name` is used by
   `TokenKind::Ident`, `Expr::Ident`, `Pattern::Ident`, `PropKey::Ident`,
   `MemberProp::Ident`, `ObjectProp::Shorthand`, function and class names, the parser's
   duplicate/redeclaration checks (`collect_pattern_names` and friends) and the
   compiler's `FxSet` name sets (`Refs`, `captured`).
2. **`Name` has no `Display` on purpose.** With `Display`, `name.to_string()` goes
   through the formatter (`Formatter::pad`, 18k calls on the shop bundle); without it,
   method lookup derefs to `str` and uses the fast `str::to_string`. In `format!`, write
   `{}` with `name.as_str()`.
3. **Punctuators** are matched byte by byte (`Lexer::scan_punct`) instead of trying a
   56-entry string table with `starts_with` (3M instructions of `memcmp`).
4. `has_duplicate_params` compares pairs directly for 16 names or fewer (no `HashSet`).

Numbers (callgrind instructions, Round 38 -> Round 39): shop bundle parse+compile
165.2M -> 146.3M (-11.5%); typescript 3.86G -> 3.58G (-7%); d3 391M -> 355M (-9%);
three-math 638M -> 592M (-7%); prettier 658M -> 619M (-6%); lodash 404M -> 395M (-2%);
babel 10.10G -> 9.99G (-1%). test262 unchanged in all four directories (JIT on and off).

Tests: `tests/round39_names_and_punctuators_test.rs` (16 cases, expected values from
Node).

Next ideas: the AST itself is still one `Box`/`Vec` per node (binary, member and call
nodes are the next biggest allocators); an arena or a pre-parser that only finds the
end of a lazy function body (Round 38 parses those bodies twice) would cut further.

## Round 38 (Dec 31 2026): lazy function compilation

The page-load benchmark's bundles (150-270 KB, thousands of module functions, a few
dozen run at load) spent more time compiling than parsing: shop's 213 KB bundle took
18.6 ms to parse and 24.1 ms to compile. Now a plain function's body is compiled on its
first call, as V8 and SpiderMonkey do.

Instruction counts, Round 37 build vs Round 38 build (callgrind):

| Case | Round 37 | Round 38 | Change |
|---|---|---|---|
| shop bundle, parse + compile (`compile_bench`) | 248.6M | 165.2M | -34% |
| shop + spa bundles, compile only (wall) | 54 ms | 12 ms | 4.5x |
| typescript transpile | 4.09G | 3.86G | -6% |
| d3-data | 410M | 391M | -5% |
| three-math | 645M | 638M | -1% |
| babel transform | 9.99G | 10.10G | +1% |
| prettier | 642M | 658M | +2.5% |
| lodash | 392M | 404M | +3% |

The last three call nearly every function they define, so they pay for parsing those
bodies a second time; page scripts, which mostly define code, gain.

How it works (`compiler::lazy_function`, `LazyFn`, `materialize`):
- Taken for plain functions (not arrows, methods, generators, async functions) whose
  source is kept, outside classes, `with` and direct `eval`, whose own body has no
  direct `eval`, `with` or `#name`. A function called where it stands or wrapped in
  parentheses (`(function(){})()`, `!function(){}()`, `(function(){}).call(this)`) is
  compiled at once.
- The placeholder `FunctionCode` has empty `code` and its real `name`, `length`,
  `strict`, `is_constructor` and `source_text`; `lazy` holds the source span and a
  snapshot of the scopes around the definition (`Scope::snapshot`: only context, global
  and import bindings, since capture analysis puts every name a nested function uses in a
  context). Siblings in an unchanged scope share one snapshot (`Scope::stamp`).
- First call: `Vm::ensure_compiled` (in `prepare_call`, `prepare_construct` and the
  `Op::Call` fast path; `push_frame` is the backstop) parses the body again
  (`parser::parse_function_at`) and compiles it with `Compiler::outer_env` set to the
  snapshot, so names resolve exactly as they would have where the function stands; the
  closure's code is replaced. `fresh_copy` (per-realm preludes) shares the compile and
  copies the result.
- Two early errors lived in the compiler: undeclared `#names` (bodies with `#` stay eager)
  and strictness of functions in class heritage (the reparse uses the function's own
  strictness). test262 found both.
- Also: RegExp literals are checked once, in the parser, with a cache of patterns that
  passed (bundles repeat the same literal hundreds of times); the compiler no longer
  compiles them a second time.

Tests: `tests/round38_lazy_compile_test.rs` (18 cases from Node), `compiler::lazy_tests`.

Next: a cheaper first parse of bodies that will be compiled lazily (a pre-parser that
checks early errors without building the tree) would remove the double-parse cost.

## Round 37 (Dec 31 2026): calls into the JIT, parser and compiler copies

Instruction counts under callgrind, Round 35 build vs Round 37 build:

| Case | Round 35 | Round 37 | Change |
|---|---|---|---|
| empty call `f()` x100k (micro) | 113.4M | 95.7M | -16% |
| one-argument call x100k (micro) | 134.6M | 105.3M | -22% |
| lodash | 436M | 392M | -10% |
| d3-data | 430M | 410M | -5% |
| three-math | 679M | 653M | -4% |
| typescript transpile | 4.30G | 4.16G | -3% |
| parse + compile babel's 3 MB bundle (`compile_bench`) | 1.812G | 1.703G | -6% |
| babel transform | 10.16G | 10.07G | -1% |
| acorn parse jQuery | 6.11G | 6.02G | -1.5% |

What changed:
1. `Op::Call` to a script function the JIT may run calls `try_jit_stack`, which hands the
   JIT the arguments where the caller pushed them (`JitArgs::Stack`), so a JIT call no
   longer moves them into a `Vec` and goes through `prepare_call`. If the JIT declines,
   the same block builds the interpreter frame with the arguments in place (Round 35).
2. Parser: `primary`, `identifier_name`, `binding_identifier` and `property_key` match the
   current token by reference and move its text out of the token `advance` returns,
   instead of cloning the whole token; `statement` maps keywords to `'static` strs;
   `o["name"]` moves the string into the member name.
3. Compiler: the per-function string-constant map is keyed by the interned `Rc<str>`,
   so a new constant costs one allocation fewer.
4. `examples/realworld` prints opcode counts with `--features op-stats`.

Tried and dropped: freeing a big script's syntax tree on a helper thread. The work moved
off the main thread, but glibc's allocator then contends on every allocation, and
typescript ran 15% slower (1,050 ms vs 890 ms). Where the time goes in parsing: about
29% of parse+compile is `malloc`/`free` (one `Box` per AST node, a `String` per
identifier). An arena for the AST would be the next big step there.

Tests: `tests/round37_jit_calls_and_parser_test.rs` (12 cases from Node, also run with
`PRITI12_JIT=0`).

## Round 36 (Dec 31 2026): Intl data stored compressed

The library carried 7.1 MB of CLDR text uncompressed (the languages thread measured it).
The biggest tables are now stored LZMA-compressed and unpacked on first use.

| | Round 35 | Round 36 |
|---|---|---|
| `runfile` release binary (whole engine) | 19.34 MB | 14.81 MB |
| packed tables (date/time 2.87 MB, numbers 1.87 MB, display names 0.68 MB, metazones) | 5.45 MB as text | 0.97 MB |
| empty program | 17.14M instructions | 17.14M |
| first `Intl.DateTimeFormat(...).format` | 111.6M | 98.5M |
| first `toLocaleString('de-DE', currency)` | 94.7M | 88.6M |
| first `Intl.DisplayNames('hi')` | 92.9M | 88.9M |
| first Thai / Japanese segmentation | 95.9M / 149.6M | 88.1M / 141.7M |

The first calls got cheaper, not dearer: the date/time and number tables are split per
locale, so the first call unpacks one locale's section (a few KB) instead of indexing the
whole 2-3 MB text.

How it works:
- `intl/lzma.rs`: our own LZMA1 decoder (no outside crate), blob format `PLZ1` with the
  unpacked length and an FNV-1a hash that every unpack checks.
- `intl/packed.rs`: `PackedStr` (one blob, unpacked on first `get`) and
  `PackedSections` (`PLZS`: one blob per `@locale` section with an index of ids, so
  `ids()` costs nothing and `body(i)` unpacks only section `i`).
- `tools/pack_intl_data.py FILE.rs` rewrites a generated data file in place (the
  generators' usage lines say to run it); `--unpack FILE.rs` puts the text back for
  reading or diffing (round-trips byte for byte for `datetime_data.rs`).
- Not packed, on purpose: the word-break dictionaries (3.2 MB; they are used whole on a
  script's first segmentation, and unpacking the Chinese/Japanese one took 80 ms) and
  `LIKELY_SUBTAGS` (read by every first `Intl` call). Collation tables are numeric arrays
  and stay as they are.

Checks: 432 `Intl` outputs across 80 locales (numbers, compact, currencies, full
date/time, Islamic calendar, relative time, lists, display names) are byte-identical to
the Round 35 build; `intl::packed` tests unpack every table and section and check that a
damaged blob is refused; `source_hygiene_test` checks that the invisible marks (ZWNJ,
LRM, ALM) survive packing.

## Round 35 (Dec 31 2026): call overhead and property reads

Instruction counts under callgrind (Round 34 build vs Round 35 build, same machine):

| Case | Round 34 | Round 35 | Change |
|---|---|---|---|
| acorn parsing jQuery | 7.55G | 6.11G | -19% |
| babel transform | 10.63G | 10.16G | -4% |
| typescript transpile | 4.39G | 4.30G | -2% |
| marked | 2.39G | 2.31G | -4% |
| react-ssr | 832M | 809M | -3% |
| d3-data | 448M | 430M | -4% |

What changed:

1. **Methods on big prototypes are cached.** An object with more than 256 properties
   (acorn's `Parser.prototype` has 264) is stored as a dictionary, and the property
   inline cache skipped dictionary holders, so every `this.next()` took the slow lookup
   (about 19% of acorn's time). New cache kind `PROP_IC_PROTO_DICT` (bytecode.rs) keeps
   the holder and the entry's index in its property map. It is valid while
   `heap.proto_epoch` holds: any insert or delete on an object used as a prototype moves
   the epoch, and so does every GC.
2. **String methods are cached** like number methods (`STR_PSEUDO_SHAPE`):
   `s.charCodeAt`, `s.slice`, ... no longer walk `String.prototype` each time.
3. **Call arguments stay on the stack.** `Op::Call` to a plain script function that the
   JIT passed over (not async, generator, class constructor or element-reader) builds a
   frame whose arguments are the values the caller pushed (`Frame::stack_argc`), so
   nothing is moved into a `Vec` and back. `Vm::frame_args` reads them either way;
   returning or throwing truncates to `Vm::frame_pop_to`. Generator and async frames
   always own their arguments (they are saved off the stack when they suspend).
4. **`this` setup skipped when unused.** A sloppy-mode function called with a primitive
   or `undefined` `this` no longer boxes it or looks up the global object unless its code
   reads `this` (`FunctionCode::reads_this`, computed once from the bytecode; arrow
   functions inside count as readers).
5. **`forEach`/`map` callbacks** reuse a pooled buffer instead of a 64-slot array of
   `Option<Val>` per call (~17% fewer instructions per callback).
6. **Bound functions**: `f.bind(obj)` with no bound arguments passes the call's argument
   list through unchanged; chains up to 4 deep walk without a temporary vector.
7. **Case-insensitive RegExp compile**: closing a small character set (a literal letter,
   a short class) over case now follows each character's case orbit by binary search
   instead of scanning the whole 2,800-entry fold table per letter. The languages thread
   measured this at ~6% of a page load (the built-in JS files compile `/i` patterns).
   A test checks the new path gives the same set as the full scan for every code point.

Tests: `tests/round35_calls_and_props_test.rs` (15 cases, expected values from Node),
plus `regexp::charset::close_tests`.

Next ideas, measured but not done:
- `Frame` is ~150 bytes and `push_frame` ~105 instructions; shrinking it (move rare
  fields like `home`, `new_target`, `this_cell`, `construct` behind one box) would help
  every call.
- Parser: `TokenKind` holds `String`s, cloned on every `peek` and checkpoint (~37M
  instructions in babel); `Rc<str>` would remove the copies.
- `Intl.Segmenter` computes all segments up front; making it lazy would help
  `segment(...)[Symbol.iterator]` on long strings.
