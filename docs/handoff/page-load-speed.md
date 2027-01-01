# Page-load speed: benchmark and rounds

Working notes of the page-load speed work (end-to-end load time and memory). The
rendering-correctness and JS-engine work keep their own notes; HANDOFF.md is the
browser thread's.

## The benchmark

- `bench/pageload/make_corpus.py` writes a fixed corpus of six pages to
  `bench/pageload/corpus/` (not committed; `manifest.txt` holds the SHA-256 of every
  file, so a changed corpus shows up). Real sites cannot be fetched from the build
  machines, so the pages are shaped after real ones, near the HTTP Archive mobile
  medians: a news front page (48 images, 125 KB CSS, 160 KB JS bundle), an encyclopedia
  article (6.5k nodes), a shop grid (40 products, 190 KB CSS, 210 KB JS), a docs page with
  highlighted code (5.3k nodes), a social feed (70 posts, 40 images) and a dashboard SPA
  that builds its DOM from script (4k nodes).
- The benchmark serves the corpus itself (`pageload_bench --serve DIR`, round 7): HTTP/1.1
  keep-alive, `TCP_NODELAY`, files held in memory, a thread per connection. The Python
  server it replaced (`serve.py`, rounds 1 to 6) spent about 1 ms per request under its
  interpreter lock, so the 48-image news page's subresource wave measured the server
  (45 ms for the images alone). Python's stock `http.server` was worse still: a
  one-second SYN retry at backlog 5 and a 40 ms Nagle stall per reused connection.
  `PAGELOAD_LATENCY_MS=N` adds a delay per response, like a mobile round trip.
- `crates/nirvana_android/examples/pageload_bench.rs` loads each page the way the app does
  (`create_nav_snapshot` + `fetch_navigation_offline_safe`, then
  `apply_prepared_navigation_progressive` for the first paint, then
  `run_pending_page_scripts`) in a fresh process per run, and prints the median per
  stage: html download, HTML parse, subresources (CSS, images, script downloads), fonts,
  commit (state reset and script-realm set-up), style, layout, display-list build,
  raster, scripts, and peak RSS.
- Modes: default = cold process; `--warm-up` = cold process after the app's start-up
  warm-up (the first page a user opens); `--warm` = the page loaded once before in the
  same process (a later navigation).
- Run: `bench/pageload/run.sh [--runs N] [--warm|--warm-up] [--json FILE] [page ...]`.
  The machine is a 4-core x86 cloud box, about 3 to 5 times faster than a mid-range
  phone; compare numbers from the same machine only.

`FrameMetrics::display_list_time_ms` was added for the split of `raster_time_ms` into
display-list build and rasterization.

## Round 1 (Dec 31): script realm set-up

Finding: every page paid 120 ms (cold) or 50 ms (warm) before its first frame, in the
commit, which was the slowest fixed stage on every page.

- 75 ms of the cold cost was compiling the 550 KB of DOM and Web API preludes
  (`eval_cached_prelude!`, cached per thread after the first realm). Plus about 80 ms of
  first-time style work (system font list, default faces, user-agent sheet, glyph and
  per-thread style caches) in the first page's first style pass.
  Fix: `NirvanaEngine::warm_up_script_environment()` (JNI
  `nativeWarmUpScriptEnvironment`, Kotlin `NirvanaEngine.warmUpScriptEnvironment()`)
  loads and paints a tiny page with scripts off on the calling thread and initialises the
  process-wide UA sheet and font registry on a helper thread. `NirvanaView` runs it on
  its network executor at start-up, the thread that commits pages. It takes about 195 ms
  here, once, off the UI thread.
- 18 ms of the warm cost was tearing down the previous page's script realm
  (`self.js_runtime = None` in the commit). Fix: `retire_js_runtime` stops the old
  realm's workers at once and keeps its heap; `step_timers` frees one per non-tight tick
  once the new page's scripts have run; `navigate()` frees them after a blocking load. At
  most two wait (rapid navigation).

Results (6 pages, sum of medians, 7 runs):

| | before | after |
|---|---|---|
| first paint, first page after app start | 1,658 ms | 668 ms |
| fully loaded, first page after app start | 2,255 ms | 1,247 ms |
| first paint, later navigation (warm) | 721 ms | 624 ms |
| fully loaded, later navigation (warm) | 1,338 ms | 1,187 ms |

Peak RSS: about +12 MB while the old realm waits for an idle tick.

## Round 2 (Dec 31): painting inside rounded corners

Finding (callgrind, news page): half of all instructions of a load went to rasterizing,
and most of that to `Radii::inside_distance` through `put_pixel`: inside a rounded clip
(`overflow: hidden` + `border-radius`, the usual card) every filled and every image
pixel was tested against the corner arcs. The frame after scripts also rasterized the
whole viewport a second time when image `load` events had changed nothing.

- `Canvas::rounded_clip_row_interior`: per row, the run of pixels inside every rounded
  clip, by binary search from each clip's middle with the exact test (a rounded
  rectangle is convex, so the inside pixels of a row are one run). `fill_rect` and
  `draw_image` fill the run directly and test only the pixels off it; `put_pixel`
  caches the run per row and clip generation (`rounded_gen`, bumped on every clip and
  layer change).
- `draw_rounded_borders`: the straight middle of each row (clear of every corner arc
  of both edges) has one coverage per row, filled as a run.
- `notify_observers_and_image_loads` renders again only when the handlers changed the
  tree or scrolled.
- Differential tests in `canvas.rs` (`rounded_run_tests`) compare each path with the
  per-pixel one on random clips (unequal and oversized radii, translucent targets).

Results: news raster per frame 32.5 -> 12.6 ms, feed first-paint raster 20.8 -> 9.5 ms;
benchmark warm total 1,187 -> 1,078 ms (news 254 -> 180 ms), first paint 624 -> 612 ms.

## Round 3 (Dec 31): script realm set-up and web fonts

The corpus gained web fonts (news, shop and docs load two or three Geist faces through
`@font-face`, news preloads one), as most real pages do. New baseline on main before
the round (warm): first paint 656 ms, fully loaded 1,120 ms.

- Four built-in scripts of every realm (IndexedDB and storage, WebGL, workers, service
  worker client) went through `vm.eval`, so they were parsed and compiled again for
  every page. They now use `eval_cached_prelude!` like the rest: realm set-up 34 -> 29 ms
  (`examples/realm_bench.rs` times it).
- fontdue builds every glyph outline when it parses a face, and every navigation
  registered its web fonts again. `Font` now shares the fontdue parse (`Arc`) through a
  process-wide LRU keyed by a hash of the sfnt bytes (budget 24 MB, counted as six times
  the file size), and the font download threads parse each face as it lands
  (`warm_web_font`), in parallel and off the commit. Same-site navigations reuse the
  parse.

Results (warm): first paint 656 -> 582 ms, fully loaded 1,120 -> 1,044 ms; commit on the
web-font pages 44-54 -> 34-37 ms.

## Round 4 (Dec 31): style lookups and inline boxes

Wall-clock numbers on the shared build machine got noisy (load average above 2 with
nothing of ours running), so this round was measured in instructions (callgrind, warm
load of the encyclopedia page, two loads per run).

- `StyleTree` kept its per-element styles in `HashMap`s with SipHash; layout and paint
  look styles up hundreds of thousands of times per page (398k lookups, 45M
  instructions in hashing alone). New `nirvana_core::IdHasher` / `IdMap` (the FxHash mix,
  one multiply per word) for maps keyed by arena ids; `StyleTree` uses it.
- `flow_inline_box` copied the whole computed style (1.7 KB) for every inline box; it now
  borrows it from the style tree (`Cow`), copying only a pseudo element's own style.
- The web-font parse cache key uses the same word-at-a-time hash instead of SipHash.

Results: `layout_document_with_context` 310M -> 241M instructions (-22%),
`build_display_list_full_with_viewport` 68M -> 51M (-25%), whole run -3%.

## Round 5 (Dec 31): the script realm waits until the first frame is on screen

A paint-first commit (`apply_prepared_navigation_progressive`) built the page's script
realm before it painted: about 29 ms of a 32 to 38 ms commit on every page, however small.
The scripts do not run until `FIRST_PAINT_SHOW_TIME` (60 ms) after that frame anyway.

- The commit now paints without a realm (`PendingPageScripts.js` is an `Option`) and keeps
  what the realm needs (`PendingRealm`). `prepare_pending_realm` builds it; the app calls
  it on the network thread (the one the start-up warm-up compiled the preludes on) from
  the UI thread's blit callback, so the frame is on screen first
  (`NirvanaEngine.prepareDeferredRealm`, `nativePrepareDeferredRealm`).
  `run_pending_page_scripts` builds it itself if that never happened.
- Not built on the loop thread on purpose: the prelude cache is per thread, and warming a
  second thread costs about 36 MB of RSS (measured).
- Pages with document-start scripts still get the realm before the frame, since those
  scripts shape it. The blocking commit (`apply_prepared_navigation`) is unchanged.
- The benchmark has a new `realm` column (timed on its own between the two stages, as the
  app does it in the wait); `total` still includes it.

Results: first paint (sum of the six pages) warm 588 -> 412 ms, cold after the start-up
warm-up 704 -> 491 ms (both -30%); commit 32 to 38 -> 3 to 10 ms. Time until the
scripts finish is unchanged in the app (the realm fits in the 60 ms wait).

## Round 6 (Dec 31): a frame that is already on the canvas is not painted again

The frame after a page's scripts (and every observer or `load` pass) rasterized the whole
viewport again even when the scripts changed nothing: style and layout were reused, the
display list came out the same, and 5 to 7 ms went to repainting identical pixels.

- `render_frame` now skips the raster when the canvas already holds exactly this frame:
  same display list (`DisplayList: PartialEq`, fonts compare by face pointer), same scroll
  pixels (`last_blit_scroll_px`), same render scale, canvas colour and font generation
  (`canvas_paint_params`, set wherever the canvas is painted and cleared wherever it is
  dropped), no fresh or dirty canvas, no GPU surface. `unchanged_frames()` counts them.
- Tests: `tests/unchanged_frame_test.rs` (identical frame, script change, invisible
  attribute change, scroll, scale, resize, released framebuffer, dark mode, canvas colour).

Results (warm, frame after scripts): wiki raster 5.3 -> 0.6 ms, shop 7.0 -> 1.7 ms, docs
7.5 -> 0.4 ms (the rest is the list comparison): about 17 ms less per load of those three
pages. The six-page fully-loaded sum read 1,011 -> 960 ms, part of which is run-to-run noise.
The display list is still built (3 to 4 ms on those pages); skipping that needs a key for
everything the list reads (images, form state, selection, element scroll).

## Round 7 (Dec 31): a page's images decode in parallel

- The subresource wave fetches with up to 12 workers, but every image decode ran under
  the tab's image memory governor lock (`decode_image_safely_with_governor` held it for
  the whole `safe_decode_with_animation_bounded`), so the news page's 48 images decoded
  one after another (20 ms of the wave). New `safe_decode_with_animation_shared` takes the
  governor's `Mutex` and locks it only to plan and evict (one hold, as before), to record
  an error and to commit; the decode, orientation and downscale run outside it. The three
  public functions share one body through a small `GovernorAccess` trait. All six engine
  call sites (wave, late and background images) go through it.
- Benchmark server: now in Rust inside `pageload_bench` (see the benchmark notes); the
  Python one was a third of the measured subresource time on image pages.
- Tests: `shared_governor_decodes_in_parallel_with_the_same_results` (49 images on six
  threads, pixels and governor counts equal to the one-thread path) and
  `shared_governor_still_rejects_bombs`.

Results (warm, median of 7, Rust server for both): subresources news 29 -> 13 ms, shop
35 -> 20 ms, feed 21 -> 10 ms; first paint of those three pages 192 -> 156 ms (-19%).

## Round 8 (Dec 31): painting

Measured with the new `examples/raster_bench.rs` (one loaded page, the whole 1080 x 2400
viewport at 2.75x painted 40 times from a dropped framebuffer, `RAYON_NUM_THREADS=1`), and
with callgrind on a debug-line build of `nirvana_gfx` to find the hot lines.

- `draw_image`: the bilinear loop indexed bytes with bounds checks per channel and tested
  rounded clips per pixel. It now runs over `[u8; 4]` slices, handles the pixels beside a
  rounded clip's inside run separately, and blends each source row pair vertically once
  per output row (the four-tap sum regrouped, so the same integers). 59% fewer
  instructions. Test: `draw_image_matches_the_per_pixel_reference` (300 random cases
  against the old code: scales, clips, rounded clips, translucent images and canvases).
- `fill_row_span`: opaque spans are one `fill` of `[u8; 4]` (vectorised), not a copy per
  pixel: fills went from 1.6B to 0.33B instructions on news.
- `shadow::paint_rows`: rows of an outer shadow beside a box accumulated and tested every
  column of the box although the covered middle is skipped; only the columns left and
  right of it are worked out now (box-shadow 2.9B -> 1.4B instructions on news).
- `draw_rounded_borders`: on rows clear of every corner arc the pixels inside the inner
  box are skipped whatever the inner radii; before, the inner radius columns of every row
  of a tall rounded card were tested pixel by pixel (feed: 59M coverage tests over 40
  frames). Pinned by `rounded_borders_match_per_pixel_coverage`, which fails if the band
  ignores the inner radii or the skipped columns reach past the inner edge.
- Layer compositing and backdrop filters test rounded clips through `RoundedClipRows`
  (each row's inside run, exact test only beside it) instead of per pixel.

Results (one core, best of 40 frames): feed 56.8 -> 19.8 ms, news 29.9 -> 18.4 ms, shop
9.2 -> 6.8 ms, docs 9.1 -> 7.2 ms, wiki 8.6 -> 5.5 ms.

Measuring note: under callgrind a page load is slow enough that the 2.5 s subresource
budget cuts images off, so compare whole-load callgrind runs only when the image count
matches; `raster_bench` instruction counts are also only comparable at equal loads.

## Round 9 (Dec 31): the inherited font list is shared

- `ComputedValues::font_family` was a `Vec<String>` that `inherit_from_parent` cloned for
  every element (on the encyclopedia page about 17k element styles a load, each cloning a
  four-to-six family list: over 100k string allocations). It is an `Arc<[String]>` now;
  declarations that set it build one list per matching element, inheritance shares it.
- Found with callgrind's caller tree on `String::clone` (434k calls in two warm loads of
  the encyclopedia page). Note: this machine's `malloc` goes through an `LD_PRELOAD` shim
  (`stops-python-without-memory.so`), so look at `__rdl_alloc` callers, not `malloc`'s.

Results (warm, median of 9): first-paint style wiki 13.1 -> 11.0 ms, docs 11.3 -> 9.7 ms;
layout wiki 25.8 -> 23.0 ms; spa style after scripts 25.9 -> 24.0 ms; the three pages
fully loaded 376 -> 340 ms.

Findings for other areas (not changed here):
- JS engine: a page realm costs about 100M instructions after the per-thread prelude
  compile: `install_dom_extras` preludes (`eval_code`, 12 per realm), `webapi::cssom::install`
  (35M per realm) and `dom::element::natives` (22M per realm).
- `MobileViewportGuard::enforce_and_measure` moves every `LayoutBox` out of and back into
  its parent's `Vec` (65k memcpys on the encyclopedia page, about 3 ms a frame); an
  in-place walk would avoid it.

## Round 10 (Dec 31): no up-front text wrap while building the layout tree

- `tree_builder::build_box` wrapped every text node into lines at the viewport width
  (`wrap_text_into_lines`, which measures the whole line again for each added word) and
  measured each line once more, only to set the text box's `content.size` before layout.
  Inline layout sets the real size; nothing reads the guess. On the encyclopedia page that
  was 31M instructions a load, a quarter of building the tree.
- Checked before removing: with the guess switched off, the whole viewport at three
  scroll positions of all six corpus pages rendered byte-identical pixels, and the whole
  workspace test suite passed. `wrap_text_into_lines` stays for the mobile overflow guard.

Results (warm, median of 9): first-paint layout wiki 23.5 -> 19.5 ms, docs 12.9 -> 11.0
ms, feed 9.7 -> 7.8 ms; feed layout after scripts 11.5 -> 9.5 ms.

## Round 11 (Dec 31): JPEG chroma upsampling

- In the in-house JPEG decoder, `convert_rows` (chroma upsampling and YCbCr to RGB) was
  63% of decoding the corpus JPEGs, more than entropy decoding and the IDCT together. The
  exact-2x horizontal upsampling tested both edges for every sample; it is now
  `upsample_2x_row`, which handles the two edge samples apart and runs the middle over
  `windows(3)` without checks. Pinned by `upsample_tests` (every width 1 to 69, even and
  odd outputs, against the old loop); all 118 corpus JPEGs decode to the same bytes.
- Tried and dropped: YCbCr to RGB as three per-channel passes plus an interleave (same
  bytes, no gain on x86-64's baseline SSE2, which has no 32-bit vector multiply).

Result: decoding the 118 corpus JPEGs (best of 15) about 102 -> 90 ms (-12%). The images
decode on the subresource workers, so a page's first paint gains about a millisecond.

## Round 12 (Dec 31): CSS text produced by var() is parsed once per thread

On the app-style page (spa, Tailwind-like custom properties), style recalculation after
scripts spent most of `apply_decl_with_vars_inner` in `parse_inline_declarations`: every
`var()` value was substituted to text and that text tokenized and parsed again, for each
of 4.5k elements (3.5k parses for one pass). The same few texts repeat on thousands of
elements. `parse_substituted_declarations` (compute.rs) keeps the parsed declarations
per thread, keyed by the exact text, in an `Rc<[Declaration]>`, cleared at 4,096 texts.
The parse is a pure function of the text, so results are the same.

Result (spa, warm): style pass instructions 333M -> 241M (-28%, callgrind); post-script
style 39.4 -> 29.9 ms (median of 4 interleaved A/B runs), page total about 195 -> 186 ms.
Pages without var()-heavy CSS are unchanged. Pixel hashes on 6 pages x 3 scroll
positions are identical. Test: `substituted_declaration_cache_tests`.

Also tried and dropped: borrowing each box's style in layout (`prepare_frame`,
`block.rs` child styles) instead of cloning it. Wall time looked 5-10% better, but
callgrind showed the same instruction count (175.6M both), so it was noise.

## Round 13 (Jan 1): scrolling, rounded corners tested once per pixel

New measurement: `scroll_bench` (crates/nirvana_android/examples/scroll_bench.rs) drags a
loaded corpus page the way `NirvanaView` does: one `scroll_by` per display frame (the
app copies the framebuffer out after it and does not render again). `scroll_by` shifts
the framebuffer and paints the newly exposed strip plus the sticky or fixed overlays.
Run: `pageload_bench --serve bench/pageload/corpus --hold` for the base URL, then
`SCROLL_X=900 scroll_bench BASE [pages]`. (Drag from x=900: on docs the middle of the
screen is the sidebar, which is its own scroll container and latches the gesture.)

Profile (callgrind, feed): a third of each frame was `Radii::inside_distance`, called
for every pixel of a rounded box whose corners leave no straight middle, mostly the
rings round circular avatars (`draw_rounded_borders`), where the per-row fast paths
(straight rows, corner-free middle) never apply.
- `rounded_rect_coverage_radii` (shadow.rs) returns the box coverage at once for pixels
  at least the largest radius in from both sides, or from top and bottom: no corner
  curve applies there, and the edge distance cannot cut below the box coverage.
- `full_coverage_span_circular` (shadow.rs) gives, per row, the span where a box with
  circular corners surely covers the whole pixel (with a 0.01 px margin for rounding).
  `draw_rounded_borders` jumps over that span of the inner edge: those pixels get no
  border paint. Only the pixels on the ring are tested one by one.

Results, pixels byte-identical (6 pages x 3 scroll positions plus a 60-frame drag):
- Scroll frame, median of 3 interleaved runs (desktop CPU; a phone is about 3-5x
  slower): feed 3.45 -> 1.89 ms, shop 3.02 -> 1.35, docs 4.59 -> 2.96, news 5.54 -> 3.95.
  wiki and spa unchanged (no such boxes). Feed scroll instructions 4.0G -> 1.9G.
- Full-screen paint, one core (`raster_bench`, best of 40): feed 16.2 -> 7.1 ms,
  shop 5.9 -> 4.4, docs 6.3 -> 4.9, news 15.4 -> 14.5.
Tests: `coverage_shortcut_tests` (both functions against the full formula).

What is left in a news scroll frame: box-shadow rows (`paint_rows` plus `expf` in its
error function, about 25%), scaled images (`draw_image`, 20%), fills and text. The
sticky header is repainted in full every frame (`overlay_bands`), as large as the
newly exposed strip at a fast drag and larger at a slow one.

## Round 14 (Jan 1): shadow tables kept between strips; round fills as runs

On news, box-shadow rows were a third of each scroll frame (2.2G of 5.4G instructions
for 120 frames). `paint_rows` rebuilt its per-column blur tables (the error function,
terms x columns) on every call, and a scroll calls it for every strip. The tables depend
only on the shape's left and right edges, radius, blur and the columns painted, so
`column_tables` keeps the last 16 per thread (shadow.rs). Cards in a list share them too.
`fill_rounded_rect` also jumps over the per-row span a circular-cornered box surely
covers (`full_coverage_span_circular`, round 13) and fills it as a run. `max_radius` is
inlined (it ran once per shadow pixel).

Results, pixels byte-identical (6 pages x 3 positions plus a drag):
- news scroll: instructions 5.44G -> 3.96G; frame median 4.64 -> 3.58 ms, 95th
  percentile 6.7 -> 5.1 ms. spa 1.67 -> 1.45 ms (p95 4.8 -> 3.7). Others within 5%.
- news full-screen paint, one core: 19.3 -> 17.0 ms.
Tests: `kept_column_tables_paint_exactly_what_fresh_ones_do` (catches a table shared by
shadows with other columns). Full suite 3,987 pass.

Left in a news scroll frame: scaled images (`draw_image`, about 25%), fills, text, the
shadow pixels themselves, and the sticky header repainted every frame.

## Round 15 (Jan 1): a tap no longer restyles the page when no :hover rule can change

New measurement: `tap_bench` (crates/nirvana_android/examples/tap_bench.rs) times
`handle_click`, which is what `NirvanaView.onSingleTapUp` waits for before it shows the
frame, on a 4 x 10 grid over the first screen of each corpus page.

Finding: a tap leaves the tapped element hovered (touch-browser behaviour), and
`DomTree::set_element_state` bumps the DOM version on any state change, so every tap
that moved the hover restyled and re-laid out the whole page (wiki: style 7.9 ms, layout
16.3 ms, about 29 ms a tap), even where no selector depends on `:hover` there.

Change:
- `nirvana_style::hover_dependence::HoverSelectors` collects, per style-sheet
  generation, every compound selector that holds `:hover` (user-agent sheet included),
  without the `:hover` and pseudo-elements. A hover move can change styles only if one
  of those compounds matches an element whose `:hover` state flips (the inclusive
  ancestors of one of the two elements and not the other). `:hover` inside `:is`,
  `:where`, `:not`, `:has`, another functional pseudo-class or an `@scope` bound makes
  it answer "may restyle" always.
- `render_frame`: when only the hovered element changed and no compound matches, the
  state goes in with `DomTree::set_element_state_keeping_version`, so style and layout
  are reused. `handle_click` skips its repaint in that case.

Results (`tap_bench`, median / 95th percentile, desktop CPU):
- wiki 28.9 / 31.5 ms -> 0.25 / 0.58 ms
- docs 21.5 / 30.6 -> 0.61 / 32.2 (taps on links still restyle: `a:hover` applies)
- feed 19.5 / 21.9 -> 0.53 / 23.4
- spa 0.39 / 33.7 -> 0.19 / 0.27
- news 10.2 / 14.5 and shop 18.5 / 21.3 unchanged: most of their first screen sits inside
  links or buttons with `:hover` rules, so the restyle is real there.
Tests: hover_restyle_skip_test.rs (5; both an always-skip and a never-skip version fail).

Next for taps: when a `:hover` rule does apply, the whole page is still restyled, laid out
and repainted (news: style 4, layout 3, raster 8 ms) for what is usually a colour or
underline change on one element. Restyling only the flipped elements and their
dependants, and repainting only what changed, would cover news and shop.

## Round 16 (Jan 1): after a tap, repaint only the rows whose paint changed

When a `:hover` rule does apply, the restyle and relayout are real, but the frame was
then painted in full for what is usually a colour or an underline on one element.
`nirvana_gfx::damage::changed_rows` compares the new display list with the one on screen
by their common first and last commands; the commands in between (old and new) give the
vertical reach of the change in CSS px (rect, text baseline +2/-1 font sizes, shadow
blur and spread), mapped to device rows. `render_frame` repaints just those rows (clear
+ band render of the whole list, as the scroll path does) when the canvas shows the old
list at the same scroll and scale and the GPU is off. It gives up (full repaint) when the
change is inside or around a transform, layer, fixed or sticky region, when the changed
run has unbalanced clips, when any backdrop filter is in the list, or when the rows are
two thirds of the screen or more.

Result (`tap_bench`, median of 3 interleaved runs): shop 17.9 -> 15.6 ms. news, docs and
feed unchanged: their hover changes mostly sit in the sticky header, where this gives up.
Tests: partial_repaint_test.rs (3; a frame that differs from a full repaint fails, and a
text reach cut to a fifth fails all three).

## Live sites (Jan 1): first measurements

Aryan allowed youtube.com, github.com, google.com, wikipedia.org and amazon.in for this
machine; the engine reaches them through the proxy support another thread added
(9f741d8). Subresource hosts that stay blocked here: www.gstatic.com (Google),
thumb.wikimedia.org (Wikipedia images), images.ctfassets.net and collector.github.com
(GitHub), images-na.ssl-images-amazon.com and the AWS WAF token host (Amazon).

`pageload_bench` now turns on background image loading, as the app's tabs do
(`tabs.rs`); `PAGELOAD_BLOCKING_IMAGES=1` restores the old behaviour. Without it, a bare
engine fetched every image inside the first frame: Wikipedia's India article showed
`fp_layout` 6.7 s that was 6.6 s of `fetch_and_decode_images` and 71 ms of layout.
The app never did that.

`pageload_bench --one URL` on the live sites (desktop CPU, two runs, ms):
| site | html | first paint | scripts | total | nodes |
|---|---|---|---|---|---|
| Wikipedia India | 340-480 | 760-1000 | 122-125 | 1198-1447 | 32,770 |
| Google | 172-196 | 380-479 | 358-407 | 853-902 | 486 |
| YouTube (m.) | 547-1047 | 954-1798 | 236 | 1247-2093 | 122 |
| GitHub | 174-371 | 1137-1285 | 1538-1644 | 2866-3115 | 2,900 |
| Amazon | 1301 | 2165 | 2082 | | 29 |

`live_probe URL [seconds]` (new example) loads a page, runs its timers for a while and
prints what it shows and its console errors:
- YouTube: redirects to m.youtube.com; after 6 s, 507 nodes showing the signed-out home
  ("Try searching to get started").
- GitHub: content shows, but its scripts hit the script time limit again and again
  ("RangeError: script terminated: it ran too long", 14 times in 6 s) and one
  `classList` of null. For the JS engine thread.
- Amazon: an AWS WAF bot check page (29 nodes); its token script comes from a host
  this machine cannot reach, so it cannot be judged here.

Wikipedia at 32,770 nodes: first-paint style 106 ms and layout 120 ms are the largest
engine costs; next to look at.

## Next candidates (measured, round 1 baseline, warm)

- Scripts: 66 to 107 ms on the pages with a 150 to 210 KB bundle (news, shop, feed,
  spa). Mostly the JS engine running the bundle (for the JS engine thread), plus a DOM
  clone and a stylesheet rebuild after scripts on the browser side.
- Script realm set-up, warm: about 29 ms per page after round 3, nearly all of it the
  preludes running (VM speed). Off the first paint since round 5, but still engine time
  before the scripts. A spare realm built ahead would hide it entirely, but preludes read the URL and clock while they run (`isSecureContext`,
  `window.origin`, `performance.timeOrigin` in webapi/mod.rs and dom_prelude.js) and
  would need a reset hook, and the empty-tree DOM swap needs checking. Lazy install of
  rarely used APIs (Typed OM, canvas, geometry) is the smaller option.
- Raster (after round 2): feed frame after scripts still 17 to 19 ms (its scripts do
  change the page). The unchanged-frame case is done (round 6).
- Fonts: fontdue builds every glyph outline when a face loads (`Font::from_bytes`), so
  each new face (bold, mono, a web font) costs a full parse; the system font list takes
  about 570M instructions at start (now in the start-up warm-up).
- Style with var(): what is left in `apply_decl_with_vars_inner` on spa is
  `apply_declaration` (79M), `expand_vars_to_css` (21M) and `contains("var(")` scans
  (20M, 126k calls).
- Layout: 34 ms on the encyclopedia page (6.5k nodes, floats, tables).
