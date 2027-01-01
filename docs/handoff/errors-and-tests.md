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

## Round 2: the debug build

CI only ran tests in release, where integer overflow wraps silently and `debug_assert!`
is off. The first debug run: 3,522 pass, 1 fail, 4 test files aborted.

- `nirvana_gfx::canvas::overlay_bands`: a fixed layer with a huge transform projects
  past `i32`, and `y0 as i32 - 2` overflowed (debug panicked inside `scroll_by`, release
  wrapped to an inverted redraw band). Now saturating. Found by
  `brutal_pipeline_stress_test` seed 3294; regression test in
  `nirvana_gfx/tests/scroll_rendering_test.rs`.
- Stack overflows in `deep_pages_test`, `hardening_resilience_test`, `wgsl_compiler_test`
  and `control_memory_test`: debug frames at opt-level 0 are several times release size.
  `[profile.dev] opt-level = 1` (overflow checks stay on) fixes all four.
- `nirvana_wasm`: calls recurse on the host stack and only the 1,024-call depth limit
  stopped runaway recursion, so a small thread stack could still abort the browser.
  `Store::max_stack_bytes` (default 1 MiB, counted from the outermost call, host
  re-entry included) now traps `CallStackExhausted` first. Test on a 256 KiB thread.
- CI: new job runs the whole workspace suite in the debug build.

| After round 2 | Debug build | Release build |
|---|---|---|
| tests | 3,566 pass, 0 fail (was 3,522 / 1 fail / 4 aborts) | unchanged, all pass |

## Round 3: docs, fuzz targets, Android lint

- Rustdoc: 35 warnings → 0 (links to private or renamed items, `<textarea>`-style HTML
  in doc comments, bare URLs, an ambiguous `format` link). CI builds the docs with
  `RUSTDOCFLAGS=-D warnings` in the debug job.
- Fuzz targets (`fuzz/`, owned by the fuzzing stream): `url_parse` had a clippy error,
  now clean; all five targets pass `cargo clippy -- -D warnings`.
- Android lint (first run ever, in CI): 0 errors, 117 warnings. Fixed the real ones: the
  start-page backdrop built a new gradient shader on every frame; taps on the page never
  sent the accessibility click event; the URL and find fields offered autofill; a
  decorative icon was read out by TalkBack; font attributes flagged per API level.
  Three lint findings are false positives and carry a reasoned `@SuppressLint`
  (`InlineVideoLayer` is built only in code; two touch handlers that pass clicks on).
- Lint left for round 4: 52 hard-coded or concatenated UI strings (not translatable), 26
  unused resources (for the dead-code stream), 10 outdated AndroidX/media3 versions,
  target SDK 35 (Play needs 36 for updates from 31 Aug 2026), and small layout ones.

## Round 4: Android toolchain, target SDK, libraries

- Google Play requires target API 36 for new apps and updates since 31 Aug 2026; the
  app targeted 35. Now `targetSdk = 36`, `compileSdk = 37` (AndroidX core 1.20 needs it).
- AGP 8.5.1 → 9.5.3 with built-in Kotlin: the `org.jetbrains.kotlin.android` plugin and
  `kotlinOptions` are gone (`kotlin { compilerOptions { allWarningsAsErrors } }`), the
  custom source sets were the defaults and are removed, and
  `android.suppressUnsupportedCompileSdk` is no longer needed. Gradle wrapper 9.9.4.
- Libraries: core-ktx 1.20.0, appcompat 1.8.0, material 1.14.0, constraintlayout 2.2.2,
  media3 1.6.1 → 1.11.2. Compiles with 0 warnings; on-device playback not tested here.
- `SHOW_IMPLICIT` (deprecated in API 37) → explicit keyboard requests (user-initiated).
- Lint: 48 newer KTX hints applied (`toUri`, `prefs.edit {}` (still `apply()`),
  `isVisible`, `createBitmap`, `scale`, `toDrawable`); layout and on-screen text now
  come from `strings.xml` (translatable); design-time placeholders use `tools:text`.
  The lint step is now blocking for lint errors.

| Android lint | Round 3 start | After round 4 |
|---|---|---|
| errors | 0 | 0 |
| warnings | 117 | 36 (26 unused resources for the dead-code stream, 6 layout-structure, `sheet_list.xml` text, target 37 not adopted) |

## Round 5: CI on main

Every push to main cancelled the run in progress (`cancel-in-progress: true`), and with
six streams pushing, 25 commits in an hour went in with no finished CI run. Runs on main
now always finish; pending runs collapse to the newest commit.

## Round 6: hostile-page stress at 20x

`NIRVANA_STRESS_CASES=2500` (5,000 pages over both tests) in the debug build: 10 pages
failed, all in `nirvana_gfx::layer::composite_in`: a layer transform that maps corners
beyond `i32` saturated the casts and the one-pixel margin overflowed. Now saturating;
regression test in `nirvana_gfx/tests/layer_region_test.rs`. Rerun: 5,000 pass, slowest
page 3.2 s. `NIRVANA_STRESS_VERBOSE=1` now keeps the panic message and location.

## Round 7: optional features, storage stress

- `cargo clippy --all-features` failed: 3 clippy errors in `priti12/src/op_stats.rs`
  (feature `op-stats`, never built in CI). Fixed; CI now runs clippy with all features
  (also covers the `mimalloc` allocator feature).
- `NIRVANA_BTREE_CASES=150` with overflow checks and debug assertions on in release:
  all pass (storage B-tree against a model map, in memory and on disk, plus corrupted
  files). Nothing to fix.

## Rounds 8-10: app address bar, search links, page navigations (Kotlin, with JVM tests)

- `OmniboxRouter.looksLikeUrl`: `3.14`, `e.g.`, `v1.2` loaded as https:// addresses;
  `mailto:`/`ftp://`/`javascript:` input became `https://mailto:...`. Now searches; a
  host needs a 2+ letter TLD, an IPv4 address or `[IPv6]`.
- `SmartSearchService.unwrapSearchUrl`: followed `uddg=` from any URL containing
  `duckduckgo.com/l/`, to any scheme. Now only real DuckDuckGo hosts, only http(s).
- `NavigationPolicy.pageMayNavigate` (new): taps and script navigations opened any
  scheme as a top-level load, so a web page could open `file:` addresses (the app's
  private files). Pages may now open only http(s); `file:` pages may open `file:`.
  `window.open` already had the http(s) rule in `nirvana_js`.

## Round 11: redirects to local files (engine)

A web page's HTTP redirect or `<meta http-equiv="refresh">` to a `file:` address was
followed (the redirect check allowed every navigable scheme), so a site could load the
phone's files, the browser's own data included, as the page. New
`nirvana_net::sandbox::may_redirect(from, to)`: web pages reach only http(s); `file:`
pages may reach `file:`. Used for both redirect paths in `engine.rs`. End-to-end tests
with a local server in `nirvana_android/tests/redirect_scheme_test.rs` (both failed
before: the private marker loaded), unit test in `nirvana_net/tests/isolation_test.rs`.

## Rounds 12-13: local-file reads, dependency advisories

- Round 12: `fetch`, `XMLHttpRequest` and `<iframe>` from a web page to `file:` are
  already blocked by the sandbox; a guard test now keeps it that way
  (`redirect_scheme_test.rs`).
- Round 13: `cargo audit` over the 333 locked crates: 0 vulnerabilities. 3
  "unmaintained" notices: `rustybuzz` 0.20 and `ttf-parser` 0.25 (text shaping and font
  parsing in `nirvana_font`/`nirvana_glyph`; the maintained successors are HarfRust and
  skrifa/read-fonts, a font-stream decision) and `paste` (a build-time macro inside the
  AVIF decoder `sqzer-rav1d`, no runtime code). CI now runs `cargo audit` on every push.

## Round 14: site isolation, end to end

New `nirvana_android/tests/site_isolation_test.rs` with real loopback servers:
localStorage and IndexedDB stay with their origin (another port reads nothing),
cookies (Set-Cookie and `document.cookie`) go only to the host that set them, and
private tabs share no cookies or storage with normal tabs in either direction. All
held; the tests keep it that way.

## Round 15: full run on main (c. 10:50 UTC)

clippy (all targets, all features) 0 warnings; rustdoc 0; release tests 3,742 pass,
0 fail; debug tests 3,742 pass, 0 fail. JNI exports: 115 checked, all catch panics
except `MseBridge.nativeSwitchTime`, now wrapped like the others (a panic unwinding into
Java aborts the app).

## Round 16: 8,000-case stress run (debug build)

`NIRVANA_STRESS_CASES=8000` on `brutal_pipeline_stress_test` (with ~30 more CSS
properties in its generator: 3D transforms, backdrop-filter, blend modes, columns,
container queries, counters, scroll snap and others) found 35 crashing seeds, from 5 bugs:

- **Tile margin overflow** (`nirvana_gfx/src/canvas.rs`, most of the seeds): a huge
  `backdrop-filter` box made `2 * reach + 2` overflow u32 (panic in debug, wrapped to a
  0 margin in release, so backdrop pixels near tile edges came out wrong). Now
  saturating. Test in `scroll_rendering_test.rs`.
- **`transform` / `filter` parser cut inside a character** (`nirvana_style/src/effects.rs`):
  `(byte as char).is_whitespace()` read UTF-8 continuation bytes such as 0xA0 (from
  U+0838 and others) as whitespace and sliced mid-character. A panic in release too, so
  any page could crash the tab. Now `is_ascii_whitespace()`. `transform_parse_test.rs`.
- **Case-insensitive prefix checks sliced by bytes**, same panic in release, in 5
  parsers: `@container` (nirvana_css), `@supports` keywords (selectors_v4), the style
  crate's container-query parser, `matchMedia` keywords (nirvana_js) and `clip-path`
  fill rules (nirvana_gfx). Now `str::get(..n)`. One test each; all 5 failed before.
- **Inline bounds disagreed far down a page** (`nirvana_layout/src/inline.rs`): at
  y ~ 1e9 an 18px run ends where it starts in f32. The full walk counted it, the O(1)
  path for a nested wrapper did not. Both now count a rect only if it covers ground
  (`has_extent`). Test in `far_down_inline_test.rs`.
- **The same debug check was too strict** for tall wrappers: origin + height rounds one
  f32 step (1/32 px at y = 322,547) away from the children's edge. The check now allows a
  few f32 steps at that magnitude. Test in `nirvana_android/tests/stress_regressions_test.rs`.
- **A huge `backdrop-filter: blur()` made its box transparent and slow**
  (`nirvana_gfx/src/effects.rs`): `blur(100000px)` blurred a 1024x1024 mirrored buffer
  for every such box, and with a kernel wider than the buffer the box came out with
  alpha 0. The release stress run caught it as 11 s for one document (300 small boxes).
  The blur is now capped at 1.5 box sizes, where only the box's average is left anyway:
  the reduced document went from 3.0 s to 0.15 s, the box keeps its colour. Test in
  `scroll_rendering_test.rs` (it failed before: alpha 0).

Results on the branch: clippy (all targets, all features) 0; debug tests 3,763 pass,
0 fail; release default stress run passes, slowest document 3.2 s (limit 8 s).

## Round 17: interaction stress, panics the engine hides

- `brutal_pipeline_stress_test` now fails on a panic that the engine catches itself
  (`resize` renders under `render_guarded`, which swaps a panic for an error page; the
  harness never saw those). It checks `panic_count()` after every document.
- New suite `hostile_documents_survive_taps_typing_and_find_in_page`: on generated and
  corrupted pages, 12 to 23 random actions each: taps, typing (RTL, emoji, NUL, markup),
  delete, selection, find in page, drags, timers, animations, zoom (0.25x to 4x), dark
  mode, desktop mode, script calls, scroll gestures, select pickers, TalkBack tree.
  `NIRVANA_STRESS_VERBOSE=1` also prints any action over 200 ms.
- 8,000 pages per suite in release (24,000): 0 panics, caught or not. One page took 17 s
  with interaction: 200 nested spans, each with `backdrop-filter: blur(1e5px)`. A leading
  backdrop blur wider than 1.5 box sizes now paints the box's average directly (the
  filters after it still run on it) instead of blurring a 1024-pixel buffer. A close
  variant went from 26 s to 0.55 s per frame, the stress page from 0.79 s to 0.10 s.
  Test in `nirvana_gfx/tests/scroll_rendering_test.rs`.

## Round 18: thin-tested crates (service workers, web workers)

Ranked crates by code lines per test: `nirvana_workers` (580), `nirvana_sw` (549) and
`nirvana_a11y` (456) had the fewest tests.

- **URL parser and `%2e`** (`nirvana_url/src/parser.rs`): URL Standard §4.1 counts
  `%2e` as a dot in a path segment (`%2e%2e`, `.%2e`, `%2e.` are `..`, any case). The
  parser left them alone, so `/app/%2e%2e/` passed a service worker's max-scope check as
  inside `/app/` while a server that decodes it sees `/`. Fixed for every URL. Test in
  `url_join_test.rs`.
- **Service workers on loopback** (`nirvana_sw/src/scope.rs`): only `127.0.0.1` counted,
  but Secure Contexts §3.2 makes all of 127.0.0.0/8 (and `::1` in any spelling) local.
  New `nirvana_sw/tests/scope_rules_test.rs`, 8 tests on scope, origin, max scope,
  `Service-Worker-Allowed`, encoded slashes, fragments and longest-prefix matching.
- **Structured clone of `Error`** (`nirvana_workers/src/clone.rs`): the receiver rebuilt
  an error by calling `globalThis[name](message)` with the sender's `name`, so an error
  named "Function" arrived as a function made from the sender's text, and "Worker",
  "WebSocket" or "EventSource" would have been built from it in the receiver's origin.
  HTML §2.7.3 keeps only the seven built-in names; both sides now do that (records also
  come from disk and IPC). `clone_error_names_test.rs`.

## Round 19: accessibility crate and form values

- **Form value microsyntaxes** (`nirvana_a11y/src/forms.rs`): date, month, week, time
  and datetime-local fields read their numbers with Rust's `parse`, which takes a `+`,
  so `2024-+1-01` and `+1:00` were valid. Now ASCII digits only (HTML §2.3.4.1).
  Number and range fields took `+5`, `1.`, `inf` and `NaN` as numbers; they now need a
  valid floating-point number (§2.3.4.3) or report bad input.
  New `form_value_formats_test.rs` (6 tests, 2 failed before).
- **Accessible names of deep content** (`nirvana_a11y/src/aria.rs`): name-from-content
  recursed once per nested element, so a button over 20,000 nested elements overflowed
  the stack (a crash on any page that script nests that deep, as TalkBack asks for
  names). Names now stop gathering 128 levels down. The AX tree builder and the TalkBack
  export already handled 20,000 levels; a test keeps it so. `accname_edge_test.rs`
  (6 tests: labelledby cycles, several ids, hidden references, blank aria-label,
  wrapping labels, title fallback, depth).

## Round 20: WebGL limits (nirvana_webgl)

New `nirvana_webgl/tests/webgl_limits_test.rs` (7 tests). Before the fixes the test
binary died with "memory allocation of 4000000000000000000 bytes failed".

- **Drawing buffer size**: `WebGlContext::new`/`resize` allocated width x height x 4 for
  whatever the page's canvas asked (`canvas.width = 1e9` kills the app). Now capped at
  `MAX_SIZE` (4096, the advertised `MAX_TEXTURE_SIZE`); WebGL 1.0 §2.2 allows a smaller
  drawing buffer, and `drawingBufferWidth/Height` in JS now report the real size
  (`webgl_js_api_test.rs`).
- **Out-of-range draws** (§6.6): `drawArrays` overflowed `first + count` and collected
  `count` indices (8 GB at `i32::MAX`); `drawElements` reserved `count` up front and
  overflowed `offset + i * size`. Both now check the vertex and index buffers and give
  `INVALID_OPERATION`, including indices past the vertex data and unaligned offsets.
- **Sizes and offsets**: `bufferSubData` overflowed `offset + len`; `texImage2D` and
  `renderbufferStorage` over 4096 are `INVALID_VALUE`; `readPixels` with a rectangle over
  the limit returns nothing instead of allocating it; vertex fetch uses checked math.
- **Minified shaders** (`glsl_es.rs`): declarations were read a line at a time, so a
  one-line shader lost every attribute, uniform and varying after the first statement.
  Top-level statements are now split first; a one-line shader renders (test).

## Round 21: downloads and cookies

- **Download names** (`nirvana_ipc/src/downloads.rs`): `sanitize_filename` kept
  direction overrides and zero-width marks, so `invoice\u{202E}fdp.apk` was listed as
  "invoiceapk.pdf". They are dropped now (U+200B..200F, U+202A..202E, U+2060..2069,
  U+FEFF). A name with a 400-byte "extension" came out 402 bytes, over
  `MAX_FILENAME_BYTES` (180); an extension over 32 bytes now counts as part of the stem.
  `download_filename_test.rs` (6 tests, 2 failed before).
- **Cookies for a whole public suffix** (`nirvana_net/src/cookie.rs`): the jar checked
  only that `Domain` was a suffix of the host, so `evil.com` could set
  `Domain=com` and the cookie went to every .com site (also `co.uk`, `github.io`,
  `vercel.app`). RFC 6265 §5.3 step 5 is applied now with the `PublicSuffixTable` from
  `chrome_net_zstd.rs` (ICANN and private sections, implicit `*` rule): refused, or kept
  host-only when the domain is the request's own host. `cookie_public_suffix_test.rs`.
- **For the cleanup thread**: there are six separate `registrable_domain` functions
  (`nirvana_net` web_security and chrome_net_zstd's `etld_plus_one`, `nirvana_ipc`
  isolation and extensions, `nirvana_adblock` cosmetic rules and privacy shield,
  `nirvana_storage` history), each with its own short suffix list, so cookies, process
  isolation, adblock and storage can disagree about what one site is. `web_security`'s
  list lacks `github.io`, so its SameSite and CHIPS keys treat alice.github.io and
  bob.github.io as one site (its `ChipsCookieJar` has no callers today).

## Round 22: deep shaders

A page's WebGL shader is parsed by `nirvana_shader` (to SPIR-V) and again by
`nirvana_webgl::shader_eval` (the software interpreter), and both, plus the SPIR-V code
generator, recurse once per nesting level. On a 1 MiB stack (release) 300 nested
parentheses overflowed it, as did a 1,000-term sum, 1,000 nested blocks and 1,000
chained `if`s: a stack overflow aborts the process, so any page could close the browser.

- `nirvana_webgl/src/glsl_es.rs` `check_complexity` runs after preprocessing, before any
  parser: more than 64 nested brackets (`MAX_SHADER_NESTING`), 256 operators in one
  statement (`MAX_STATEMENT_OPERATORS`) or 64 brace-less `if`/`for`/`while`/`else` in one
  statement (`MAX_STATEMENT_CONTROL`) fail compilation with an info log. Tests in
  `webgl_limits_test.rs` compile and draw at the limits on a 1 MiB debug stack, and fail
  past them.
- `nirvana_shader` GLSL parser: `MAX_NESTING` (256) counts nested expressions and
  statements and the length of operator chains (`a + b + c` nests one level per
  operator). The WGSL parser already had `MAX_PARSE_DEPTH` (128) but its binary-operator
  loops did not count, so a long sum overflowed the validator's `infer_expr`; each
  operator in a chain now enters a level. `nirvana_shader/tests/nesting_limit_test.rs`.
- IndexedDB keys (`nirvana_storage/src/key.rs`) were read against IndexedDB 3.0 §2.4 and
  §2.5 (type order, array comparison, NaN, key path identifiers): nothing to fix.

## Round 23: visible layout breaks on common mobile pages

Live sites can't be fetched from this machine, so the round rebuilt the patterns popular
mobile sites use (a sign-in form, a news front page, a shopping grid with a fixed
"Add to cart / Buy now" bar, an article with tabs and a story carousel) and rendered them
with `nirvana-harness shot <file> <png> 412 <h>`. Screenshots, before and after, are in
`/mnt/project-files/screenshots/errors-round-23/`.

- Form controls had no "no natural ratio" notion: `button`, `input`, `select`,
  `textarea`, `iframe`, `embed`, `object` and `<audio controls>` kept the ratio of their
  default size when only the width was set, so a `width:100%` button was about 200px
  tall. `LayoutBox::no_natural_ratio` (set in `tree_builder.rs`) and
  `LayoutBox::natural_ratio()`; block, inline, flex and the mobile viewport clamp use it.
  `control_width_ratio_test.rs`.
- UA sheet: `button`, the input button types and `select` get `box-sizing: border-box`,
  as in Chromium's html.css, so a `width:100%` button no longer sticks out by its chrome.
- Grid items never stretched (`grid.rs` only moved them within their cell): a short card
  left the grid's background showing under it and buttons in a `1fr 1fr` bar shrank to
  their labels. Items with an auto size, no auto margins and no natural ratio now get
  `forced_width`/`forced_height` for their final layout (CSS Grid §6.2); `max-height`
  caps the stretch. `grid_stretch_test.rs`.
- Flex and grid children were not blockified (`compute.rs`): a link or span in a nav bar
  kept `display: inline`, so when its text wrapped it was painted line by line with a
  broken border and no box background, and the row's height ignored its padding.
  Children of a flex or grid container now compute inline to block, inline-flex to flex
  and inline-grid to grid (CSS Display 3 §2.7). `flex_item_blockify_test.rs`.
- `aspect-ratio` on non-replaced boxes: a flex container sized by its ratio aligned its
  items inside its content height only (flex.rs now folds the ratio height into the
  same "min height" path, so content can still grow it), and block and flex layout took
  the ratio from the content box even with `box-sizing: border-box` (a padded 9:16 card
  came out 14px short). `LayoutBox::aspect_ratio_content_height`. A grid item with its
  own `aspect-ratio` is not stretched. `aspect_ratio_box_test.rs`.
- `min-height` under `box-sizing: border-box` was taken as the content height in block
  and flex layout, so padding was added on top (a 52px settings row was 76px, a
  `min-height: 100vh` hero with padding was taller than the screen). Both now subtract
  padding and border, as `height` and `max-height` already did.
  `border_box_min_height_test.rs`.
- `background-color: Canvas` (and `ButtonFace`, `Field`, the other colour-scheme system
  colours) was dropped, so every `<dialog>` (UA sheet) had no background.
  `compute.rs` `scheme_system_color`; `parser.rs` passes them through the `background`
  shorthand. `nirvana_style/tests/system_color_background_test.rs`.
- Bare text directly in a grid container is now wrapped in an anonymous grid item that
  inherits from the container (CSS Grid §6.1, `tree_builder.rs`); laid out bare it took
  default sizes, so the "+" of a `place-items: center` floating button sat low and to
  the right. `grid_text_item_test.rs`.
- Paint (`nirvana_gfx/src/builder.rs`) read a `::before`/`::after` box's style through
  its node, which is the host element, so the box never got its own transform or
  position (a rotated chevron drawn with `h2::after` was painted as an unrotated
  corner), and a transformed host's transform was applied to its pseudo box a second
  time. `render_stacking_context`, `walk_in_stacking_context` and
  `subtree_has_backdrop` now use `pseudo_style()` first, as `paint_box` already did.
  `nirvana_gfx/tests/pseudo_element_layer_test.rs`.
- Outside list markers were drawn from the top of the item's first line, so with any
  `line-height` above normal the bullet or number sat above its text. They now sit on
  the first line's baseline (`first_text_baseline`), or a half-leading down when the
  item has no text. Two tests in `list_marker_paint_test.rs`.
- Seen, not fixed (round 24 candidates): a table `caption` is left-aligned and drawn
  inside the table's border (Chromium draws it above the border box, centred; needs a
  table wrapper box); a hard-stop `linear-gradient` paints a 1px line of its last colour
  at the top edge; the "•" bullet glyph is small in the fallback font.
- A horizontal carousel without `overflow` set is pulled back inside the screen by the
  mobile viewport pass (`mobile_viewport.rs` shifts boxes that pass the right edge), so
  its items stack; with `overflow-x: auto`, as real carousels use, it lays out right.
- Seen, not fixed: in-flow table-internal displays inside a flex container
  are not blockified; a `display: contents` wrapper inside a flex container doesn't pass
  blockification to its children.

## Round 24

- Tables: the UA sheet now gives `caption` `display: table-caption` (it was an inline box
  inside the table) and `table` `box-sizing: border-box`, as Chromium's html.css does, so
  a bordered `width: 100%` table fits the screen instead of scrolling sideways by 2px.
  `table.rs` `hoist_leading_captions` runs after the table's height is final: captions
  before the rows are laid out again at the border box's width and placed above it, and
  the border box moves down under them; the space goes into the table's top margin so
  nothing around the table moves (CSS 2.1 §17.4). `table_caption_test.rs`.
- Gradient "line" at the top of the Wikipedia flag: the gradient repeats into the 1px
  border strip and the border is painted 1px lower than the box edge (sub-pixel
  rounding). Minor; not fixed.
- `align-items: baseline` in a flex row did nothing (it parsed to `start`): a price's
  "/month" sat level with the top of the big number. `flex.rs` now moves each item whose
  own `align-self` is auto so its first text baseline (`inline::line_baseline`, now
  `pub(crate)`) lines up with the line's lowest one; an item with no text uses its bottom
  margin edge. `flex_baseline_test.rs`.
- A replaced box (input, image) with a percentage `width` or `max-width` now adds nothing
  to the min-content width around it (CSS Sizing 3 §5.2.2), both as a grid item
  (`grid.rs`) and nested in one (`flex.rs` `estimate_min_word_width_inner`): a `1fr 1fr`
  checkout row with `width: 100%` inputs no longer overflows its card.
  `compressible_replaced_test.rs`.
- A `display: grid` `::before`/`::after` wraps its text in an anonymous grid item
  (`tree_builder.rs` `build_pseudo_box`); before, the text was never laid out, so the ✓
  in a feature list's circle was missing. Test in `grid_text_item_test.rs`.
- Known: `estimate_flex_item_natural_width` gives text runs 2px of slack, so centred
  short text in a shrink-to-fit grid or flex item sits about 1px off-centre.

## Round 25

- Default form controls stayed white with black text on a `color-scheme: dark` page.
  The UA sheet now uses `Field`, `FieldText`, `ButtonFace` and `ButtonBorder`, which
  follow the colour scheme (light values unchanged); `border-color` accepts those system
  colours, and dark `Field` is Chromium's #3b3b3b. Test in
  `nirvana_style/tests/system_color_background_test.rs`.
- Checked with no bugs found: a side drawer with a scrim, a dropdown menu and a sticky top
  bar; scrolling news, article, shop and Wikipedia pages in `NirvanaEngine` (sticky and
  fixed bars hold, 0 panics); Hindi, Arabic and emoji text; images with `object-fit`,
  `object-position`, round avatars, `background: center/cover` and `srcset`.
- SVG `<text>` drew nothing (inline SVG and SVG images alike), so chart labels and words
  in SVG logos were missing. `svg.rs` `render_text` now shapes each run with rustybuzz
  (`nirvana_font` `Font::text_outline`, new) and fills/strokes the glyph outlines like
  any path: `x`/`y`/`dx`/`dy` (first value of a list), `text-anchor` per chunk,
  `<tspan>` in source order (character data inside `<text>`/`<tspan>` is kept as
  ordered `#text` children, `push_char_data`), whitespace collapsing, and inherited
  `font-size`/`font-family`/`font-weight`/`font-style`. Not done: per-glyph `x`/`y`
  lists, `textPath`, `dominant-baseline`, `letter-spacing`. `svg_text_test.rs`.

## Round 26

- A `<textarea>` painted its value as one line that ran off the right edge, with the
  caret on the first line. `builder.rs` now wraps it (`wrap_textarea_text`: breaks at
  `\n`, after the last space that fits, or inside a word too long for a line), places the
  caret on its line, draws the selection per line, and, when focused, scrolls the text
  up so the caret's line is in view (the first lines go out of view above, like Chrome).
  `nirvana_android/tests/textarea_wrap_test.rs`. Not done: the placeholder still draws on
  one line; the scroll position is recomputed per paint, not kept as a scroll offset.
- The slowest stress page of round 25 (corrupted seed 89598, 5.7s under load, 2.3s alone)
  puts `filter: drop-shadow` on every element and 1,000 columns; the harness renders it
  in 262ms. Not a freeze a real site causes.
- Checked with no bugs: tapping into email, password, search and message boxes focuses
  them, typing fills them, a password is masked.
- Four WPT reftests the rendering thread saw failing on main (checkbox and radio stretch,
  contain-layout-baseline-002, contain-size-064). Causes and fixes:
  - Round 23 took the 1:1 ratio away from check boxes (correct), which had been the only
    reason a `height:100%` check box grew to full width in a column flex box. Column
    flex never stretched a form control's width (`flex.rs`, before laying out a stretched
    column item: a `no_natural_ratio` box with `width:auto` gets `forced_width` of the
    line, capped by min/max-width). This also makes text fields and buttons in a stacked
    sign-in form fill the card, as in Chrome.
  - Round 24's flex baseline alignment ignored `contain: layout`; such an item now gets
    a baseline synthesized from its border box (`baseline_off` in `flex.rs`).
  - `grid-area: 2 / 2` was parsed as the number 2 and dropped, so the item was
    auto-placed. `nirvana_css::parser` now expands numeric `grid-area` into `grid-row`
    and `grid-column` (`grid_area_side_placement`; `auto / auto` stays auto).
  - Rust's `trim()` and `split_whitespace()` treat U+00A0 as white space, CSS does not.
    A cell holding only `&nbsp;` measured 0 wide and `10&nbsp;km` could break between
    number and unit. `block_flow_text::{is_css_space, is_css_blank}` now decide this in
    `block_flow_text.rs`, `flex.rs` and `grid.rs`. Other layout files still use `trim()`
    on text in about 50 places; not audited.
  - Grid laid out every item in an area at least 1px wide, so an empty item in a
    0-wide track painted a 1px strip (`grid.rs`, two `.max(1.0)` → `.max(0.0)`).
  - contain-size-064 still differs by 2px: grid caps a `max-content` track at the
    container's width (the size-contained inner grid is 0 wide), where Chrome lets it
    overflow. Changing that touches how every grid fits a phone screen; left for the
    rendering thread.
  - Tests: `nirvana_layout/tests/wpt_regression_fixes_test.rs` (7, 6 fail without the
    fixes). Reftests on grid, flexbox, contain and align (partial local checkout):
    966 → 975 pass, none lost.
- The missing-image `error` event test the languages thread reported does not fail on
  main 53a8fa9: `image_lifecycle_test`, `image_navigation_test` and every image or
  error test in the app, DOM and JS crates pass in debug and release.

## Round 27

- Tapping a `<label>` only worked through `for=`. `interaction::resolve_label_target`
  now also finds the first labelable element inside the label (HTML §4.10.4), so tapping
  "Remember me" in `<label><input type=checkbox> Remember me</label>`, or a radio
  option's text, ticks or selects it. A tap on a link or another control inside the label
  stays with that element. The control also gets `click` before `input` and `change`
  (`via_label` in `engine.rs`), as when it is tapped itself.
  `nirvana_android/tests/label_tap_test.rs` (3, 2 fail without the fix).
- `images_report_load_error_and_preloads` failed once on CI (b8c1800): the missing
  image never got `error`. `drain_background_images_capped` reported only decoded
  images, so a 404 that arrived in a tick of its own did not make the tick run
  `notify_observers_and_image_loads`; `error` waited until something else changed the
  page. It now reports any arrival. `a_late_404_alone_still_fires_error` in
  `image_lifecycle_test.rs` answers the 404 300 ms late on its own thread and fails
  without the fix with the CI message.
- Checked with no bugs: `&nbsp;` in table cells, `Home&nbsp;|&nbsp;About` footers,
  flex rows and inline-blocks; `<details>` accordions; check-box-hack menus; toggle
  switches; button tabs; `hidden` drop-downs.

## Round 28 (live GitHub against Chrome)

Live pages load here through the proxy support from 9f741d8 (set `SSL_CERT_FILE` to this
machine's CA bundle for the harness). Chrome references come from the cloud browser at
500px. Google answers 429 and Amazon.in 503 to this cloud machine; camo.githubusercontent.com,
collector.github.com, GitHub's `latest-commit` endpoint and thumb.wikimedia.org are refused
by its network, so "Cannot retrieve latest commit" and missing Wikipedia images there are
not engine bugs.

- `font: var(--x)` (Primer's `font: var(--text-title-shorthand-small, …)` on every
  heading) was split at parse time, so the variable's name became the family and the size
  stayed 2rem. `nirvana_css::parser` keeps a `font` holding `var()` whole, as for
  `font-family`; the cascade substitutes and then splits it.
- A shorthand fallback (`var(--x, italic 700 20px/2 serif)`, `var(--m, 1px 2px)`) kept
  only its first longhand: `resolve_var_value` now hands multi-longhand fallbacks back as
  text. One `var()` in `margin`/`padding` was copied to all four sides before it was
  resolved (`--pad: 0 12px` gave 0 everywhere); the parser keeps it whole and the cascade
  splits it after substitution.
- `width: 100%` on a box nested in the one being measured resolved against the available
  width in `estimate_flex_item_natural_width` (the branch button filled the row and
  pushed "..." off screen). Nested percentages now act as `auto` (CSS Sizing 3 §5.2.1,
  `NATURAL_WIDTH_DEPTH`); the measured item itself still resolves against its container.
- `minmax(x, max-content|min-content|auto)` became `minmax(x, 1fr)`: GitHub's empty
  `minmax(0, max-content)` actions column took half of every commit row. It maps to the
  keyword track now (the minimum is dropped, noted in the parser); `repeat(auto-fill,
  minmax(Npx, auto))` still reads N.
- Tests: `nirvana_style/tests/var_shorthand_test.rs` (2), `nirvana_layout/tests/
  github_layout_test.rs` (4; 4 of the 6 fail without the fixes). `parser_test`'s
  `font_shorthand_with_var_family…` now checks the shorthand stays whole.
- Seen, not fixed: Wikipedia's India article (33,000 elements) takes about 14s in the
  harness, GitHub's repo page 8–9s (page-load thread); GitHub's "Verified" badges and
  commit times are filled by scripts that use endpoints this machine blocks.

## Round 29: github.com home blank on a phone (Jan 1)

Aryan's phone showed only GitHub's header bar; the rest of the home page stayed white.

- The DOM was complete (the landing page's `main` is about 9,800px tall). Its opening
  sections sit at `opacity: 0` until GitHub's React components run their fade-in
  (`Intro__content`, `Product__media data-can-animate-in`). No script threw.
- React had stopped for good: a state update made `root.pendingLanes` 2 with no
  callback scheduled, and nothing ever committed it. `NIRVANA_DEBUG_JS=1` showed why:
  priti12 stopped React's commit half way (`script terminated ... out_of_time=true` inside
  `react-dom-client` passive effects) because a wall-clock limit ran out: 500ms per
  microtask drain, 1s per host call, 1.2s per timer. React's module flags stayed set,
  so no later update ran.
- Round 59 (rendering thread) raised the drain limit to 5s and moved a timer's
  microtask checkpoint out of its small slice, which made the page work here; on a phone
  3-5x slower the same commit still crosses 1-1.2s.
- Fix (`nirvana_js/src/runtime.rs`): `arm` never sets a wall-clock deadline sooner than
  `MIN_SCRIPT_RUN_MS` (10s) after a script starts. The shorter limits still decide
  whether work starts. Endless loops are still stopped by the tick allowance, which
  counts work, not time. `flush_microtasks` now ends a long drain between two jobs at
  `MICROTASK_DRAIN_MS` (`priti12::Vm::run_jobs_toplevel_for`) and leaves the rest
  queued; `step_timers` runs jobs left queued before the next timers
  (`Vm::has_pending_jobs`).
- Tests: `nirvana_js/tests/slow_script_test.rs` (3; the 1.6s timer callback and the 5.6s
  job after a timer fail without the fix).
- Seen, not fixed: on this machine the home page takes about 6s of wall time before
  the headline fades in (page-load thread); Mona's head artwork above the product video
  doesn't show (the decorative squares do); GitHub's cookie banner's close icon overlaps
  its first line. Side findings: an error thrown in a timer, MessageChannel or promise
  callback never reaches the page's `error` / `unhandledrejection` listeners, and
  `reportError` is missing (JS engine thread).
