# Dead, fake and unwired code: audit and progress

Owner: the dead-code thread (started Dec 31, 2026). Other threads own HANDOFF.md.
Rule for every item: wire it into the live pipeline with tests, or delete it when the live
pipeline already does the same job (or the code cannot work, e.g. QUIC without crypto).

## How the audit was done
- `todo!`/`unimplemented!`: 0. Orphan `.rs` files (not in any module tree): 0.
- Modules whose name or items are used only by `tests/`, `examples/`, `benches/`, a
  `pub mod` line or a `pub use` re-export were listed, then checked by hand against the
  live code path (engine.rs -> layout/style/gfx/js) for a live equivalent.
- JS web APIs: the final definition after every prelude runs (runtime.rs installs webapi
  preludes, then dom/extras.rs runs cssom, dom, range, media, typed_om, animations, canvas).
  `def`/`getter`/`wval` in dom_prelude only define a name when it is still absent.

## Round 1 (Dec 31)
Fakes made real:
- `CanvasRenderingContext2D.isPointInPath` / `isPointInStroke`: were `return false`. Now a
  winding / even-odd test (edges count as inside) and a line-width distance test on the
  flattened device-space path (ctx path or Path2D under the current transform).
- `createConicGradient`: returned a radial gradient of radius 50. Now a real conic
  gradient: style token `k:<angle>,<x>,<y>:<matrix>` evaluated per pixel in
  `nirvana_gfx::canvas2d::ConicSpec` and drawn through the fill/stroke mask.

Wired from dead code:
- Table `rowspan` (idea from the unused `grid_subgrid_tables.rs` occupancy grid): the tree
  builder reads `rowspan` (0 = rest of the group, max 65534) into `LayoutBox::rowspan`;
  `table.rs::table_cell_slots` places cells on the grid (skipping covered columns, spans
  kept inside a row group or a run of loose rows); column widths and the column count use
  those slots; spanning cells add nothing to their own row and `resolve_row_spans` makes
  them fill their rows, growing the last spanned row (and moving later rows) when needed.
  Tests: nirvana_android/tests/table_rowspan_test.rs (5).

Deleted (never ran; the live pipeline already does this):
- gfx `webp_anim` (live: `codec/webp.rs::decode_animated`), gfx `path2d_conic` (live: JS
  Path2D + tiny-skia; its two real gaps were ported above), font `indic_scripts` (live:
  rustybuzz in `font.rs::shaped_glyphs`), style `cascade_layers` (live: compute.rs layer
  ranks, reversed `!important`, revert-layer, `@scope`), css `color4` (live:
  `parser.rs::parse_color_function`/`parse_color_mix` + `nirvana_core::colorspace`),
  js `dom_binding` (re-export shim), net `quic_h3` (no AEAD/header protection/TLS 1.3/UDP,
  so it could never talk to a server; real HTTP/3 should use rustls::quic).

## Round 2 (Dec 31)
Fakes made real:
- `input.value` / `textarea.value` / `.checked` were the `value` / `checked` attributes, so
  `defaultValue`, `defaultChecked`, `getAttribute('value')` and reset could not work. Now
  `DomTree` keeps the dirty value and checkedness (`control_value`, `set_control_value`,
  `checkedness`, `set_checkedness`, `reset_control_state`); JS accessors, typing
  (engine.rs insert/delete), form submission and checkbox/radio toggles (interaction.rs),
  painting (gfx builder.rs), `:checked` and `:placeholder-shown` use it. Inputs in
  default/default-on modes (hidden, submit, button, checkbox, radio) still set the attribute,
  as the spec says. Checking a radio by script unchecks its group.
- Constraint validation (dom_prelude.js): `validity` (valueMissing incl. radio groups,
  typeMismatch email/url, patternMismatch with `v` flag, tooLong/tooShort for edited values,
  range under/overflow, step, badInput, customError), `validationMessage`, `willValidate`
  (barred controls), `checkValidity`/`reportValidity` firing `invalid`, `setCustomValidity`;
  `requestSubmit` validates unless `novalidate`/`formnovalidate`. Was: always valid.
- Selection API on input/textarea: `selectionStart/End/Direction` (get/set),
  `select()`, `setSelectionRange()`, `setRangeText()` with all modes, `select` event,
  InvalidStateError on types without selection. Was: no-ops reading `value.length`.
- `form.reset()`: cancelable `reset` event, then each control's dirty state is cleared
  (`__nirvanaResetControl`). Was: no-op.
Tests: nirvana_js/tests/form_validation_test.rs (9).
Known gap: `<select>` selectedness is still the `selected` attribute (no default vs current).

## Round 3 (Dec 31)
Fakes made real / dead code wired:
- `focus()` / `blur()` were native no-ops and `document.activeElement` was always `<body>`.
  Now the prelude moves the DOM focus (`ElementState.focused`, via `__nirvanaSetFocused`)
  for focusable areas only, firing blur/focusout then focus/focusin with `relatedTarget`;
  `activeElement` reads it. The engine syncs both ways each frame and after
  `evaluate_js` (`sync_focus_with_script`), so typing goes into the field script focused.
- `document.execCommand` / `queryCommandSupported/Enabled/State/Value` (were `false`):
  wired to the unused `nirvana_dom::RichEditor` (`nirvana_js/src/dom/editing.rs`): the page
  tree and the document selection go into the editor for the call and come back with the
  moved selection; works inside `contenteditable` hosts; fires `input`. Undo/redo report
  unsupported (needs a history kept between calls).
- `ElementInternals` (was a plain object, always valid, setters no-ops): real interface for
  form-associated custom elements: setFormValue (string or FormData) joins the form entry
  list, setValidity flags/message (TypeError without a message), validity/validationMessage/
  willValidate, check/reportValidity firing `invalid`; form.checkValidity includes them.
  NotSupportedError for non-form-associated elements and a second attachInternals.
- `new FormData(form)` built its own partial list (no disabled/fieldset/select/submitter
  rules); it now uses the DOM layer's entry list (`__nirvanaFormEntries`).
Tests: nirvana_js focus_test (3), exec_command_test (4), element_internals_test (3);
nirvana_android script_focus_test (1).
Found: a tapped `method=post` form is submitted as a GET with the fields in the URL
(interaction.rs build_form_submit_url ignores method) and script POST submit is dropped.

## Round 4 (Dec 31)
- POST forms send a real request body. Tap path: `interaction::build_form_submission`
  returns `Get(url)` or `Post { url, content_type, body }` (method/action/enctype with the
  submitter's `form*` overrides; urlencoded, multipart/form-data, text/plain encoders in
  `encode_form_body`). Script path: `form.submit()`/`requestSubmit()` call
  `__nirvanaSubmitPost(url, enctype, entries)` (DomHandle.pending_form_post). The engine
  keeps the body (`pending_form_post`, one use, 60 s) and `create_nav_snapshot(url)` puts it
  in `NavSnapshot.post`; `fetch_navigation_offline_safe` sends it with
  `ResourceLoader::post_with_headers` -> `ProtocolHandler::send_navigation_with_body`
  (HttpHandler: navigation headers + Content-Type + Origin, never cached). 307/308 keep
  POST, other redirects become GET.
- GET submissions now honour the submitter's `formaction` (was ignored).
Tests: nirvana_android/tests/form_post_test.rs (4, one with a local HTTP server).

## Round 5 (Dec 31)
- Omnibox history and bookmark suggestions come from `FtsHistoryIndex` (BM25F over title and
  URL, plus frecency), which only tests used before. Rust: `nirvana_android/omnibox_history.rs`
  (process-wide index; rebuild/record_visit/set_bookmark/clear_history/query) and
  `omnibox_jni.rs` (`HistoryIndex.native*`). Kotlin: `engine/HistoryIndex.kt` (no-op and
  `query` = null when the library is missing). `BrowserStorage` stays the source of truth:
  `syncHistoryIndex()` seeds the index at start (MainActivity, on suggestExecutor), and
  recordHistory / toggleBookmark / saveBookmarks / saveHistory / clearHistory keep it current.
  `scheduleOmniboxSuggestions` uses it, substring search only as fallback.
  Limit: visit counts live only in the in-memory index, so frecency resets per app start
  (the stored list keeps one row per URL). Persisting counts is a follow-up.
- Vault `Csprng::from_entropy` now seeds from the OS (`getrandom`); `try_from_entropy` returns
  the error. The Argon2id-style KDF still lacks RFC 9106 vectors, so the vault stays unwired.
Tests: nirvana_android/tests/omnibox_history_test.rs (2) + lib test (JSON escaping),
nirvana_storage vault_fts_history_test `csprng_from_entropy_uses_fresh_os_randomness`.

## Round 6 (Dec 31)
- Bug: the ad block rule parser (`nirvana_adblock/parser.rs`) ignored options it did not
  know, so `||site^$removeparam=x`, `$csp=`, `$redirect-rule=`, `$badfilter` became block
  rules for the whole site, and `@@||site^$generichide` / `$elemhide` became allow-everything
  rules. Rules with those modifiers are now skipped (`is_non_blocking_modifier`).
- Tracking parameters come off GET navigations while ad blocking is on: `UrlTrackerStripper`
  (built-in utm_*/fbclid/gclid/... list, test-only before) plus the user's own
  `$removeparam` rules through `ShieldFilterEngine`. Engine: `TrackingParamStripper` in
  `fetch_navigation_offline_safe` strips the first URL, manual redirect hops and meta
  refresh targets. Redirects the network client follows itself go through the new
  `client::Options.redirect_rewrite` (`nirvana_net::RedirectRewrite`, GET hops only) via
  `ResourceLoader::fetch_navigation_rewriting` / `ProtocolHandler::fetch_navigation_rewriting`.
  POST navigations and 307/308 re-POSTs are left alone.
Tests: nirvana_android/tests/tracking_params_test.rs (5, local HTTP server),
nirvana_adblock adblock_test `rules_that_rewrite_instead_of_block_are_not_read_as_block_rules`.

## Round 7 (Dec 31)
- Removed the 26 Android resources lint reported unused, all left from the old XML UI (the
  UI is built in code now): drawables bg_badge, bg_card_glass, bg_home_gradient,
  bg_home_search, bg_omnibox, bg_pill_selected, bg_pill_unselected, bg_shortcut_card,
  bg_tab_count, ic_contrast, ic_launcher (the launcher icon is the mipmap), ic_tabs; layout
  sheet_list; colors primary_tint, surface_muted, text_muted, shield_active, shield_tint,
  shield_badge_bg, danger (day and night); strings shield_title, ads_blocked, enable_adblock,
  close, reset; style Theme.NirvanaBrowser.Settings. Each was grepped across Kotlin and XML
  first; the only references were from other unused files.

## Round 8 (Dec 31)
- Canvas read-back is real. `getImageData`, `putImageData`, `toDataURL` and `toBlob` were
  fakes (transparent pixels, no-op, "data:,", null). JS (`canvas_prelude.js`) asks the
  embedder through `__nirvanaCanvasRead(w,h,ops)` (ArrayBuffer of straight RGBA) and
  `__nirvanaCanvasPng(w,h,ops)` (base64 PNG); nirvana_js `CanvasBackend` /
  `JsRuntime::set_canvas_backend`; the engine connects it (`connect_canvas_backend`) to
  `nirvana_gfx::canvas2d::{canvas2d_pixels, canvas2d_png}`, the same renderer that paints,
  against the page's decoded images (engine `images` is now `Rc<RefCell<ImageMap>>`).
  `putImageData` records `D x y w h <base64>`, written as-is (no transform, clip, alpha).
  Origin-clean: drawing an image from another origin (or a canvas or pattern that did)
  taints the canvas; read-back then throws SecurityError. Only PNG is encoded (other
  types fall back to PNG, as the spec allows). Canvases over 16 MP read back transparent.
Tests: nirvana_android/tests/canvas_readback_test.rs (5).

## Round 9 (Dec 31)
- `href` (a, area, link, base) and `src` (img, script, iframe, embed, video, audio, source,
  track, input, frame) read back as the URL resolved against the document's base URL
  (first `<base href>` in head, else the document URL; `<base>` itself against the
  document URL), and the attribute as written when it does not parse. They returned the
  attribute raw, so `a.href` of `/x` was `/x`. `nirvana_js/src/dom/element.rs`
  `make_url_accessor`, `document_base_url`.
Tests: nirvana_js/tests/url_reflection_test.rs (3).

## Round 10 (Dec 31)
- `EventSource` is real; it was a stub (readyState 2, listeners ignored). Network:
  `nirvana_net::sse` opens its own HTTP/1.1 connection (plain or TLS via `tls::connect`,
  up to 5 redirects, `Accept-Encoding: identity`), decodes chunked bodies incrementally
  (`ChunkedDecoder`) and feeds the existing `web_security::SseParser` (new
  `reset_stream` for reconnects). JS: `nirvana_js/src/sse.rs` (`SseBridge`, reader thread
  per source, pumped with fetch/WebSocket in `NetBridge::pump`) and `sse_prelude.js`.
  Reconnects after `retry:` (clamped 250 ms..60 s) with `Last-Event-ID`; non-200 or
  non-`text/event-stream` closes for good. Request filter applies; cookies only
  same-origin or `withCredentials`; cross-origin needs CORS (ACAO, +ACAC with
  credentials). Threads stop when the page's runtime is dropped.
- Found: `fetch()`/XHR did not enforce CORS on cross-origin responses: fixed in round 11.
Tests: nirvana_js/tests/event_source_test.rs (4), sse chunked unit test, CORS unit test.

## Round 11 (Dec 31)
- CORS for `fetch()` and XHR, using `web_security::CorsEvaluator` (test-only before).
  `nirvana_js/src/net.rs`: each request carries a `CorsCtx` (page origin, mode, credentials,
  the page's own headers). Cross-origin answers are checked when they arrive
  (`apply_cors`, also for a same-origin request that redirected away): allowed ones keep
  only safelisted and exposed headers (`type: "cors"`), refused ones reject with
  TypeError / XHR error. Non-simple requests send an `OPTIONS` preflight first on the
  worker thread (`preflight`, cached by the evaluator per Access-Control-Max-Age); a
  refused preflight means the real request is never sent. `mode: "no-cors"` allows only
  GET/HEAD/POST with safelisted headers and gives an opaque answer (status 0, no headers
  or body); `mode: "same-origin"` refuses other origins. Cookies stay same-origin as
  before; Set-Cookie is stored only from same-origin answers. JS passes the mode as the
  6th argument of `__nirvanaHttpStart` / `__nirvanaHttpSync`.
Tests: nirvana_js/tests/cors_test.rs (5).

## Round 12 (Dec 31)
- `alert`, `confirm`, `prompt` show the app's dialog and return the user's answer; they
  were no-ops (confirm false, prompt null), and still answer that way with no embedder.
  JS: `__nirvanaDialog(kind, message, default)` (dom/extras.rs) -> `DomHandle.dialog_handler`
  (`JsRuntime::set_dialog_handler`, `nirvana_js::dom::{DialogKind, DialogAnswer}`).
  Engine: `connect_dialog_handler` titles the dialog with the page's host and, from the
  third dialog, offers to stop the page's dialogs (then they answer as dismissed).
  Android: `nirvana_android/src/js_dialog.rs` calls `JsDialogs.show` (Kotlin,
  `engine/JsDialogs.kt`) over a stored JavaVM like `platform_codec.rs`; the engine thread
  waits on a latch while the UI thread shows an `AlertDialog` (never on the UI thread
  itself; dismissed after 10 minutes). MainActivity attaches in onResume.
Tests: nirvana_js/tests/dialogs_test.rs (2), js_dialog answer parsing unit test.

## Round 13 (Dec 31)
- User activation is real: a tap the engine dispatches (`dispatch_pointer_event` with
  pointerdown/up, mousedown/up, touchend, click) marks `DomHandle.user_activation` (5 s
  window) and `has_been_active`; `navigator.userActivation` reads them (was always false).
- `window.open` (always null before): with activation it opens the URL in a new tab
  (resolved against the base URL, http(s) only, at most 4 per call batch) and uses the
  activation up; `_self`/`_top`/`_parent` navigate this page; without activation it is
  a blocked popup (null). Returns a small stand-in object (no scripting of the new tab;
  `noopener` returns null). Engine `take_new_tab_requests` -> JNI
  `nativeTakeNewTabRequests` -> `NirvanaView.onNewTabListener` (loop tick) ->
  MainActivity opens a tab of the same kind (private stays private) and navigates.
Tests: nirvana_js/tests/window_open_test.rs (2).

## Round 14 (Dec 31)
- Select/option selectedness lives in the DOM tree like checkedness (round 2): the
  `selected` attribute is only `defaultSelected`. `DomTree::{select_options,
  selected_options, option_is_selected, set_option_selected, option_disabled,
  option_select}`; `checkedness` of an option defaults from `selected`;
  `reset_control_state(select)` restores its options. A single select with nothing
  chosen shows its first enabled option until script or the user set the selection.
  Readers switched: layout shown text (`tree_builder.rs`), form submission (all selected
  options, disabled left out), `:checked` (style matcher, incremental flags, JS selector).
  JS: `select.value` get/set and `option.value` (text fallback) in Rust
  (`make_value_accessor`), `selectedIndex`, `selectedOptions`, `options` (with optgroups),
  `option.selected/defaultSelected/index/text/label`, `select.remove`; `type` for
  select/button/input/textarea is the HTML-limited value (`control_type`).
Tests: nirvana_js/tests/select_test.rs (2).

## Round 15 (Dec 31)
- The app had no picker for `<select>`: tapping one did nothing. Now `handle_click` notes
  a tapped (enabled) select, `NirvanaEngine::take_select_picker` gives its options as
  JSON (labels, optgroup, disabled, selected), and `choose_select_options` applies the
  pick, firing `input` then `change`. `interaction::{tapped_select, select_picker_json,
  apply_select_choice}`. JNI `nativeTakeSelectPicker / nativeChooseSelectOptions /
  nativeCancelSelectPicker`; Kotlin `engine/SelectPicker.kt` (single choice list, or
  check boxes and OK for `multiple`; disabled options can't be picked), shown from
  `NirvanaView.onSingleTapUp`. A navigation closes the pending picker.
Tests: nirvana_android/tests/select_picker_test.rs (2).

## Round 16 (Dec 31)
- Top layer for real. `DomTree::{top_layer, add_to_top_layer, remove_from_top_layer,
  is_modal, is_popover_open}` (`TopLayerKind`). `:modal` and `:popover-open` match in
  the style matcher, the incremental flags (new `MODAL` bit) and the JS selector. UA CSS:
  `dialog:modal` fixed and centred, `[popover]` hidden until open, fixed and centred.
  Paint (`nirvana_gfx::builder`): the main walk leaves top layer boxes out, then each
  paints last in top layer order, a modal dialog over a `::backdrop` veil (rgba 0,0,0,.1)
  that is also a hit box, so taps can't reach the page under it.
- JS (dom_prelude): `show/showModal/close/requestClose` with HTML's errors, focus on
  open and back on close, async `close` event, `returnValue`; `showPopover/
  hidePopover/togglePopover`, `beforetoggle` (cancelable) and `toggle` (ToggleEvent),
  auto popovers close each other and on a tap outside, `popovertarget` buttons,
  `popover`, `popoverTargetElement/Action` reflection. Natives `__nirvanaTopLayer*`.
- A `method=dialog` form tapped in the app closed nothing (the native submit path
  returned None). Now the engine calls `__nirvanaDialogSubmit` through the new
  `JsRuntime::call_global_with_nodes`.
- Removed the dead second `option.index` / `option.text` getters the round 14 ones hid.
Tests: nirvana_js/tests/dialog_popover_test.rs (2), nirvana_android/tests/top_layer_test.rs (2).

## Round 17 (Dec 31)
- `execCommand('undo'/'redo')` always returned false. `nirvana_js/src/dom/editing.rs`
  now keeps an edit history per document: each command that changes its editing host
  saves the host's earlier children (detached copies); undo swaps them back and keeps
  the current ones for redo, so nodes keep their identity. A script change to the host
  in between drops the history (its markup no longer matches). `queryCommandEnabled`
  reports whether undo/redo has something. 100 steps deep.
- The `input` event after a command reported `insertText` for every command; it now
  carries the Input Events type (`formatBold`, `historyUndo`, ...).
Tests: exec_command_test.rs (+2).
- Fix (found by the rendering thread, WPT css-overflow/text-overflow-ellipsis-editing-input):
  the form-control painter drew a fixed blue 2px ring round any focused control, so
  `outline: none` and `all: initial` could not remove it, and the caret ignored
  `caret-color`. The ring is now the UA `:focus-visible { outline: auto }` rule; new
  `caret-color` (computed, inherited; transparent hides the caret). `all: initial|unset|
  revert` now also resets every property the CSS-wide keyword table knows (outline,
  display, sizes, ...), not only the hand-picked few. Tests: nirvana_android/tests/focus_ring_test.rs (3).

## Round 18 (Dec 31)
- Only taps reached page script: a drag sent nothing, so sliders, drawing canvases and
  swipe carousels did not move, and `setPointerCapture` was a stub. Now the app calls
  `NirvanaEngine::drag_start / drag_move / drag_end` from `NirvanaView.onScroll` and the
  touch up/cancel (taps still go through `handle_click`). The page gets `pointerdown` +
  `touchstart` at the down point, then `pointermove` (to the capturing element or the one
  under the finger) and `touchmove` (to the touch target), then `pointerup` + `touchend`.
  A cancelled `touchstart` / first `touchmove`, or `touch-action` without a pan in the
  drag's direction, gives the gesture to the page (the view neither scrolls nor flings);
  otherwise the view scrolls and the page gets `pointercancel`. Pages that listen for none
  of these (and have no touch-action) run no script per move (`JsRuntime::wants_drag_events`).
- Pointer capture: `setPointerCapture / releasePointerCapture / hasPointerCapture` with
  NotFoundError / InvalidStateError, `gotpointercapture` / `lostpointercapture` at the next
  pointer event, implicit release on lift. New computed `touch-action`.
Tests: nirvana_android/tests/page_drag_test.rs (4).

## Round 19 (Dec 31)
- `visualViewport` was a plain object whose `addEventListener` dropped the listener. It
  is now a `VisualViewport` EventTarget (illegal constructor, `onresize/onscroll/
  onscrollend`) and the engine fires its `resize` with the window's, so keyboard-aware
  toolbars hear the viewport shrink. Scale 1 and offsets 0 are the truth: the app has no
  pinch zoom. Note: `compositor::PinchZoomController` is held by the engine but never fed
  (no pinch gesture reaches it); real pinch zoom is a separate piece of work.
- XHR: `xhr.upload` dropped every listener. Now an `XMLHttpRequestUpload` with `loadstart /
  progress / load / loadend` (and `error / abort / timeout`) for requests with a body,
  fired only when a listener was set before `send()`. `responseXML` (XML types) and
  `responseType = 'document'` (XML or HTML) now parse with DOMParser instead of null.
  XHR listeners take `{ once }` and `handleEvent` objects; events are ProgressEvents.
Tests: nirvana_android/tests/visual_viewport_test.rs (1), nirvana_js/tests/xhr_upload_test.rs (2).

## Round 20 (Dec 31)
- Sweep of the JS preludes for stubs (empty bodies, constant returns): left are
  `input.showPicker`, `CanvasPattern.setTransform`, media `textTracks`, MediaSource live
  seekable range. `Attr.hasChildNodes() == false` is correct (attributes have no children).
- `Selection.modify` did nothing. Now moves/extends by character (surrogate pairs), word
  (letters of cased, Indic and CJK scripts, digits, `_`), sentence, line and lineboundary
  (laid-out lines via `__nirvanaTextRects`, else paragraphs), paragraph(boundary) and
  documentboundary, inside the editing host (else the body). `range_prelude.js`.
- Image lifecycle was faked: `complete` always true, `naturalWidth` read the width
  attribute, `decode()` resolved at once, failed images never fired `error`, and `new
  Image()` fired `onload` after a timer without loading. Now `complete` follows HTML (no
  source, loaded, or broken), natural sizes are 0 until loaded, failed sources fire
  `error` (`errored_image_nodes`, `JsRuntime::set_broken_images`, `__nirvanaImgBroken`),
  `decode()` waits (EncodingError on failure), and detached `<img>`s given a source
  (`DomTree::detached_images`) are discovered and loaded like any image. `load` is
  dispatched on the element by id, not by scanning `querySelectorAll('img')`.
Tests: nirvana_js/tests/selection_modify_test.rs (2), nirvana_android/tests/image_lifecycle_test.rs (1).

## Round 21 (Dec 31)
- Text tracks were fake (`textTracks` an empty array, `addTextTrack` a dead object).
  `media_prelude.js` now has TextTrack, TextTrackList, TextTrackCue/VTTCue,
  TextTrackCueList, and `<track>` elements (kind, srclang, label, default, readyState,
  track) that fetch and parse WebVTT (ids, timings, align/line/position/size/vertical,
  NOTE/STYLE/REGION skipped) when their track is not disabled, firing `load` / `error`.
  Active cues follow `currentTime` at each timeupdate/seeked: `enter` / `exit` on cues,
  `cuechange` on the track and the `<track>`, `pauseOnExit`. The native player does not
  draw the subtitles yet (the app's player would need the track URL).
- Removed the dead media stubs in dom_prelude (play/pause/load/canPlayType/paused/... ):
  media_prelude.js defines every one of them.
- `showPicker()`: NotAllowedError without a tap, InvalidStateError when not mutable; a
  `select.showPicker()` from a tap opens the app's select picker
  (`JsRuntime::take_select_picker_request`, read in `handle_click`).
Tests: nirvana_js/tests/text_tracks_test.rs (2), select_picker_test.rs (+1).

## Round 22 (Dec 31)
- File upload did not exist: tapping `input type=file` did nothing, `input.files` was
  missing, and file fields went out as empty text. Now:
  - `DomTree::{input_files, set_input_files}` (`FileData`, `FormValue`), reset by `form.reset()`.
  - A tap on an enabled file input, or a tap's script calling `input.click()` /
    `showPicker()`, asks the app: `NirvanaEngine::take_file_chooser` (JSON: accept,
    multiple, capture), `add_chosen_file`, `finish_file_choice` (`input` + `change`, or
    `cancel`). JNI `nativeTakeFileChooser / nativeAddChosenFile / nativeFinishFileChoice`.
  - Kotlin: `NirvanaView.onFileChooserListener` / `deliverChosenFiles`; MainActivity opens
    the system picker (OpenDocument / OpenMultipleDocuments, `accept` mapped to MIME
    types), reads name/size/last-modified and bytes off the main thread, 100 MB a file.
  - JS: `input.files` (FileList of File), `value` "C:\\fakepath\\name" (only '' can be set,
    it clears), FormData and form entries carry the File objects, GET queries use the
    file name, `__nirvanaSubmitPost` keeps file bytes, and the native tap path's
    multipart encoder (`interaction::encode_form_values`) writes filename, type and bytes.
  - FileReader is real: loadstart/progress/load/loadend (or error/abort) as handlers and
    listeners, readAsText with an encoding, abort. `new Option(t, v, defSel, sel)` sets
    selectedness for `sel` instead of the attribute.
  - Removed dead Blob/File fallbacks from dom_prelude (the web API prelude installs them first).
Tests: nirvana_android/tests/file_upload_test.rs (2).

## Round 23 (Dec 31)
- Date, time and colour fields had no picker: a tap opened the text keyboard. Now a tap on
  an enabled, editable `date`/`time`/`datetime-local`/`month`/`week`/`color` input (or a
  tap's `showPicker()`) asks the app: `NirvanaEngine::take_value_picker` (JSON: type,
  value, min, max, step), `choose_picker_value` (checked against the type, then `input` +
  `change`), `cancel_value_picker`; JNI `nativeTakeValuePicker / nativeChoosePickerValue /
  nativeCancelValuePicker`; Kotlin `engine/ValuePicker.kt` (DatePicker/TimePicker dialogs,
  ISO weeks, a swatch + hex colour dialog, Clear). Pickers and file/range/image inputs no
  longer open the keyboard.
- nirvana_html's value sanitization and stepping (`sanitize_input_value`,
  `sanitize_range_value`, `DateTimeColorParser`, `InputConstraintSpec::step_up`) was only
  used by its own tests. Now wired in through `sanitized_input_value`,
  `input_value_as_number`, `input_value_from_number` and `step_input_value`:
  - `input.value` reads and writes are sanitized for the type (colour lower case or
    #000000, invalid date/number as "", range clamped and stepped); form submission sends
    the same value.
  - `valueAsNumber`, `valueAsDate`, `stepUp()`, `stepDown()` exist (they were missing),
    with InvalidStateError for types without them. Week numbers start at Monday 1969-12-29.
  - A number field holding non-numeric text reports `validity.badInput`.
- Forms had no named properties: `form.email` was undefined. `named.rs::collect_form_names`
  passes each form's control ids/names after tree changes; the prelude defines live getters
  (RadioNodeList with `value` for several radios; names hide prototype members as in
  browsers). `form.elements` now includes controls outside the form that name it with
  `form="id"` and drops ones inside that name another form.
- `new URLSearchParams(formData / Map / any iterable)` read the object's own fields
  instead of its entries; a pair without 2 items now throws TypeError; a stray `%` in a
  query no longer throws URIError.
Tests: nirvana_android/tests/value_picker_test.rs (4).

## Round 24 (Dec 31)
- `nirvana_gfx::paint_controls_svg::NativeControlPainter` (checkbox, radio, range,
  progress, meter painting, ~7k lines) was only used by its own tests, and the display
  list had nothing for these controls: a checked checkbox looked unchecked (an empty white
  square), a slider was an empty text box, `<progress>`/`<meter>` showed fallback text.
  New `nirvana_gfx::native_controls` draws each one through the painter into a bitmap at
  3x and places it over the border box (cached per look and size); colour inputs show a
  well with their colour. `accent-color` applies (it was parsed but unused);
  `appearance: none` leaves drawing to the page. UA CSS and intrinsic sizes follow Chrome
  (13px checkbox/radio, 129x16 slider, 10em progress, 5em meter). nirvana_gfx now
  depends on nirvana_html (it was a dev-dependency).
- Sliders took no input. A tap moves the thumb to the tap (`input` + `change`); a sideways
  drag (`drag_start` returns 2) moves it with `input` on each step and `change` when the
  finger lifts; a vertical drag still scrolls.
Tests: nirvana_android/tests/native_controls_test.rs (3).

## Round 25 (Dec 31)
- `<select>` drew a letter "v" after its label as the arrow, showed "Select..." when
  empty, and was capped at 220px. Now the arrow is painted
  (`native_controls::paint_select_arrow`, text clipped before it, RTL on the left), the
  label is the option's `label` attribute or collapsed text, an empty select shows
  nothing, and the box is as wide as its widest option plus
  `tree_builder::SELECT_ARROW_SPACE`.
- Canvas patterns were fake: every `createPattern()` fill painted flat grey (#808080),
  the repetition argument was ignored and `CanvasPattern.setTransform()` was empty. Now
  the style token `p:<repetition>:<matrix>:<image key>` is drawn with a tiny-skia
  Pattern shader (`canvas2d::PatternFill`); `repeat-x`, `repeat-y` and `no-repeat` mask
  the fill to their band; the pattern's own transform composes with the context's;
  `createPattern` throws SyntaxError for an unknown repetition and returns null for an
  image with no pixels.
- Not done: pinch zoom. `compositor::PinchZoomController` is complete but the app has no
  scale gesture and the renderer has no visual-viewport scale separate from layout
  (`render_scale` drives layout width), so wiring it means renderer work; left for the
  rendering thread.
Tests: nirvana_android/tests/canvas_pattern_test.rs (4), native_controls_test.rs (+1),
nirvana_layout/tests/input_layout_test.rs (+1, one updated).

## Round 26 (Dec 31)
- Canvas shadows were stored and never drawn (`shadowBlur`, `shadowColor`,
  `shadowOffsetX/Y`). The prelude now writes an `H <blur> <colour> <dx> <dy>` op whenever
  the shadow in force changes before a fill, stroke, text or image op; `canvas2d` draws
  the op alone, shifts, blurs (sigma = blur / 2, `filters::apply_gaussian_blur`) and tints
  its alpha, composites that first, then the op (`CanvasShadow`, `draw_op`). Offsets
  ignore the transform; a transparent colour casts nothing; bad values are ignored.
- `imageSmoothingEnabled = false` was ignored: image ops now carry the flag and scale
  with nearest-neighbour pixels.
- Text with a pattern fill was not drawn and gradient text used the first stop's colour:
  `draw_text` now fills the gradient or pattern through the glyphs' coverage.
Tests: nirvana_android/tests/canvas_shadow_test.rs (4).

## Round 27 (Dec 31)
- `ctx.filter` was stored and never drawn. A `G <css filter>` op now goes before draws
  when it changes; `canvas2d` draws the op alone, runs `filters::parse_filter_chain` /
  `apply_filter_chain` (blur, grayscale, drop-shadow, ...) on it, casts the shadow from
  the filtered result, then composites it. `none` or an unparsable string draws plainly.
- `letterSpacing` was stored and ignored: it now widens `measureText()` and drawn text
  (px, em, rem; a non-length is ignored).
- `strokeText()` filled the glyphs like `fillText()`. It now draws their outline: the
  ring between the glyph coverage dilated by ceil(lineWidth/2) and eroded by
  floor(lineWidth/2) (`filters::FeMorphology`), in the stroke style.
Tests: canvas_shadow_test.rs (+3).
Still open on canvas: `wordSpacing`, `fontKerning` and `fontStretch` are stored only.

## Round 28 (Dec 31)
- `navigator.clipboard.writeText()` resolved without copying anything (pages showed
  "Copied!" falsely) and `readText()` returned "". Writes now reach the device clipboard
  after a tap (`__nirvanaClipboardWrite`, DomHandle `clipboard_write`,
  `NirvanaEngine::take_clipboard_write`, JNI `nativeTakeClipboardWrite`, Kotlin
  `NirvanaView.deliverPageHandoffs` -> ClipboardManager); without one they reject with
  NotAllowedError. `clipboard.write()` takes a text/plain ClipboardItem; reading is
  refused. `execCommand('copy'|'cut')` fires a `copy`/`cut` event the page can fill
  (`clipboardData.setData`) or cancel, then copies; `paste` stays refused;
  `queryCommandSupported/Enabled` answer for them.
- `navigator.share()` always rejected and `canShare()` was false. A share after a tap
  (it uses the tap up) now opens Android's share sheet (`take_share_request`, JNI
  `nativeTakeShareRequest`, ACTION_SEND chooser); data is checked (http(s) url resolved
  against the page; files refused).
- `TextDecoder` decoded every encoding as UTF-8 and echoed the label back. It now uses
  `webapi::text_codec` (UTF-8, UTF-16LE/BE, windows-1252 and its Latin-1/ASCII labels,
  x-user-defined) with `fatal`, `ignoreBOM` and `{stream: true}`, and throws RangeError for
  an encoding it doesn't support instead of decoding it wrongly.
- XHR `responseText` ignored the response charset (always UTF-8); it now decodes the
  declared charset (fetch's `text()` stays UTF-8, as specified). `overrideMimeType()` was
  empty: it now sets the type for `responseXML`/blobs and its charset for `responseText`
  (the x-user-defined binary trick works), and throws InvalidStateError once loading.
- Removed dead fallbacks from dom_prelude: MessageChannel, BroadcastChannel, Worker and
  WebSocket (workers.rs and ws_prelude.js install the real ones first).
- (Checked in round 29: the tap after `navigate()` missed because a page with no meta
  viewport lays out at 980px and is zoomed out to fit, as on phones; not a bug.)
Tests: nirvana_android/tests/clipboard_share_codec_test.rs (4).

## Round 29 (Dec 31)
- The Fullscreen API was fake: `requestFullscreen()` always rejected (video players'
  fullscreen buttons did nothing), `document.fullscreenElement` was always null,
  `fullscreenEnabled` false and `exitFullscreen()` resolved without doing anything. Now:
  - `TopLayerKind::Fullscreen` in the DOM's top layer; `:fullscreen` in the style matcher,
    incremental (`FULLSCREEN` bit) and the JS selector; UA rules make the element fill the
    screen; paint puts a black backdrop behind it that takes stray taps.
  - JS: `requestFullscreen()` (also `webkitRequestFullscreen`, video
    `webkitEnterFullscreen`) after a tap, `exitFullscreen()` (and webkit names),
    `fullscreenElement` / `fullscreen` / `webkitIsFullScreen`, `fullscreenchange` (and
    `webkitfullscreenchange`) before the promise resolves, `fullscreenerror` on refusal.
  - App: `NirvanaEngine::take_fullscreen_change` -> Kotlin hides the toolbar, bottom bar
    and system bars; Back calls `exit_fullscreen()` first.
- `screen.orientation.lock()/unlock()` were missing: allowed while fullscreen, they set
  the activity's requested orientation (`take_orientation_request`); leaving fullscreen
  unlocks.
- `window.print()` did nothing: after a tap (once per tap) it fires `beforeprint` /
  `afterprint` and opens the app's save-as-PDF sheet (`take_print_request`).
Tests: nirvana_android/tests/fullscreen_test.rs (2).

## Round 30 (Dec 31)
- `navigator.wakeLock` was missing (video and recipe pages let the screen sleep). Now
  `request('screen')` gives a WakeLockSentinel (`release()`, `released`, `type`,
  `release` event); `NirvanaEngine::take_wake_lock_change` tells the app, which sets
  `keepScreenOn`; a page's locks end with the page. Other lock types throw TypeError, a
  hidden page gets NotAllowedError.
- `window.close()` did nothing. It now asks the app (`take_close_request`), which closes
  the tab when a page opened it with `window.open` (`BrowserTab.openedByScript`) and
  ignores it otherwise, as browsers do.
Tests: fullscreen_test.rs (+2).


## Round 31: blocked tracker scripts run as stand-ins (Dec 31)
- Web Animations were already real (`animations_prelude.js` drives the engine's
  animation code); the round 30 note saying they jump to the end was wrong.
- `privacy_shield::SurrogateRegistry` (uBO-style `$redirect=` stubs for GA, GTM/gtag,
  AdSense, IMA, Facebook pixel, comScore, apstag, Outbrain) was only used by the hub.
  New `nirvana_adblock::script_surrogate(host, path)` maps a tracker script URL to its stub.
  `engine.rs` `blocked_script_surrogate`: when adblock blocks a classic, module or
  dynamically added script and a stub exists, the stub runs in its place (dynamic ones fire
  `load`, not `error`). Pages that wait on `hitCallback` / `event_callback` /
  `eventCallback` before following a link or sending a form keep working; nothing is fetched.
- The always-on defuser (`scriptlets.rs`) defined `ga`/`gtag` as empty functions, so those
  callbacks never ran: it now calls them back. The analytics stub replays a queued `ga.q`;
  the GTM stub calls `event_callback` from `gtag(...)` arguments pushed to `dataLayer`.
- Test: `nirvana_android/tests/tracker_surrogate_test.rs` (5).

## Round 32: word-spacing (Dec 31)
- CSS `word-spacing` was parsed, inherited and compared for restyle, but no layout code
  read it. `block_flow_text.rs` now adds it at each word gap: the line's run ends at the
  space and the next word starts its own run past the extra gap, so painting, hit testing
  and caret code need no change. Whitespace-only text between inline boxes and the
  trailing space get it too; it counts in line wrapping and in flex/table max-content
  widths (`word_spacing_extra`). `normal` now resets an inherited value to 0.
  Not yet: `white-space: pre` text (spaces stay inside one run).
- Canvas: `ctx.wordSpacing` was missing. It is now a validated length (px/em/rem) that
  `measureText` counts and the T op draws (a word at a time, `canvas2d.rs`).
  `fontKerning` now only takes auto/normal/none, but kerning itself is always on
  (no no-kern path in `nirvana_font` yet).
- Tests: `nirvana_layout/tests/word_spacing_test.rs` (4),
  `nirvana_android/tests/canvas_word_spacing_test.rs` (3).

## Round 33: write-only style fields removed (Dec 31)
- A scan of `ComputedValues` for fields no code outside `nirvana_style` reads found eight
  that were set on every element and never read: `background_size`, `background_position`,
  `background_repeat`, `mask_size`, `mask_position`, `mask_repeat` (the per-layer lists
  `bg` / `mask` replaced them), `list_style_none` and `float_active`. Removed, with the
  `BackgroundSize` / `BackgroundRepeat` enums and their parsers. `ComputedValues` went
  from 2416 to 2240 bytes per element.
- Real bug found on the way: the restyle diff compared lists only as "none or not", so a
  `<ul>` changing `list-style-type` from disc to decimal kept its old markers. The diff and
  `inherited_properties_changed` now compare `list_style_type` (test in
  `incremental_style_test.rs`).
- Fields that look unused to a plain grep but are read through methods (for example
  `text_fill_color`, `contain_size`, `border_spec_widths`) were checked and kept.

## Round 34: one selector engine for script and CSS (Dec 31)
- `querySelector`, `querySelectorAll`, `matches` and `closest` used a separate string
  matcher in `nirvana_js/src/dom/selector.rs`. Of 27 common selectors it got 14 wrong:
  `:nth-child()` / `:nth-of-type()` / `:last-of-type` were ignored (every element
  matched), `+` and `~` matched nothing, no `|=` or `i` flag, `:required` matched every
  input, and an invalid selector returned results instead of throwing.
  Now a selector is validated with the CSSOM grammar (`SyntaxError` when invalid), parsed
  with `nirvana_css::parser::parse_selector_list` (cached by text, 128 entries) and
  matched with `nirvana_style::matcher::matches_selector`, with `:scope` bound to the
  element the method was called on. `nirvana_js` now depends on `nirvana_style`.
- The CSS parser dropped the `i` flag of attribute selectors (`[type=email i]`); the AST
  now carries `case_insensitive` and the matcher folds case. The bloom filters skip the
  exact-value hash for such selectors.
- `nirvana_css/src/selectors_v4.rs` (4715 lines, a second Selectors 4 parser and matcher
  used only by its own test) is removed; the live parser already handles `:is/:where/
  :not/:has`, `:nth-child(An+B of S)`, `@supports selector()` and nesting (checked).
- Tests: `nirvana_android/tests/query_selector_engine_test.rs` (3),
  `nirvana_style/tests/attribute_case_flag_test.rs` (2).

## Round 35: real innerText and the table DOM (Dec 31)
- `innerText` / `outerText` (`dom_prelude.js` `collectRenderedText`) returned
  `textContent`: hidden text included, no line breaks for `<br>`, blocks, `<p>` or table
  rows, no `text-transform`. Now the HTML "rendered text collection steps": computed
  `display` / `visibility` / `white-space` / `text-transform` per element (through
  `__nirvanaComputedStyleProp`), required line breaks merged, collapsible spaces trimmed
  at line ends, tabs between cells. A box that is not rendered gives its `textContent`.
  The setter now turns newlines into `<br>`; `outerText =` replaces the element.
  The engine's computed-style lookup gained `text-transform` (it returned nothing).
  Approximation left: soft line wraps inside one block are not reported (needs the
  laid-out lines).
- Tables: `table.rows` was undefined. Added `rows`, `tBodies`, `caption`, `tHead`,
  `tFoot`, `create*/delete*` for caption/thead/tfoot/tbody, `insertRow` / `deleteRow`
  (IndexSizeError when out of range) on tables and sections, `cells`, `rowIndex`,
  `sectionRowIndex`, `insertCell`, `deleteCell` on rows, `cellIndex` on cells.
- Test: `nirvana_android/tests/inner_text_and_tables_test.rs` (4).

## Round 36: el.click() activation, event handler attributes, label.control (Dec 31)
- `HTMLElement.prototype.click()` fired the event only. It now runs the activation
  behaviour of the nearest element on the path (HTML §6.4.3): checkbox / radio change
  before the event (handlers see the new state) and go back if it is cancelled, then
  `input` + `change`; a label clicks its control; the first `<summary>` toggles its
  `<details>`; a link navigates (`target=_blank` opens a tab, a same-page fragment moves
  the hash, a `download` link does nothing as there is no download manager yet); submit
  and image buttons call `requestSubmit`, reset buttons reset; disabled controls ignore
  it; a click in progress is not re-entered. Taps keep the engine's own activation.
- Event handler attributes (`onclick="..."`, `onsubmit=`...) only ran for events the
  engine dispatched, and `el.onclick` read `undefined`. Now `on<event>` on HTML and SVG
  elements reflects the attribute (compiled once), a script-set property replaces it,
  and a new attribute brings it back. `runtime.rs` runs the attribute code only when the
  property does not already stand for it, so a tap runs it once.
- `label.control` was missing (for= target or first labelable descendant).
- Found, next round: `history.pushState` / `replaceState` are a fallback object that never
  changes the URL (no popstate, back/forward do nothing), and `location.hash` /
  `pathname` / `search` setters do nothing. `web_observers_nav.rs` (5.4k lines, test only)
  has a session history model.
- Test: `nirvana_android/tests/element_click_activation_test.rs` (5).

## Round 37: real session history and location setters (Dec 31)
- `history` was a fallback object in `webapi/mod.rs`: `pushState` bumped `length` and
  stored the state, but the URL never changed, there was no `popstate`, and
  `back` / `forward` / `go` did nothing. `location.hash` / `pathname` / `search` / `host` /
  `port` / `protocol` could not be set and `port` was missing.
- Now (`dom_prelude.js`, last IIFE): a per-document entry list (50 max) with `pushState` /
  `replaceState` (state structured-cloned, other origins throw `SecurityError`; an opaque
  origin may change only its query and fragment), `go` / `back` / `forward` (queued, fire
  `popstate`, and `hashchange` when only the fragment differs), `scrollRestoration`.
  Location setters go through `__nirvanaLocationSet`: a fragment-only change is a
  fragment navigation (new entry, URL changes in place, the engine scrolls to the target,
  `hashchange` follows); anything else navigates. `assign` / `replace` take the same path
  (`replace` keeps the entry count).
- Natives (`dom/extras.rs`): `__nirvanaSetDocumentUrl` (sets the document URL and records
  `url_change`), `__nirvanaNavigate`. Engine: `take_url_change` (keeps `current_url` in
  step for relative URLs and fragment links), `history_step(delta)`; a tapped fragment
  link now also makes an entry. JNI `nativeTakeUrlChange`, `nativeHistoryStep`.
- App: the address bar and tab URL follow `onUrlChangeListener`; Back and Forward step
  through the page's own entries before leaving the page.
- `URL` re-serialized the query through `URLSearchParams` on every read (`?a` became
  `?a=`, `%20` became `+`). The query now stays as written until `searchParams` changes
  it, which writes it back.
- `nirvana_js/tests/webapi_test.rs` pushed `/search` on about:blank, which browsers refuse
  (opaque origin); it now pushes a state only.
- Not yet: `history.back()` before the first entry does not leave the page (the app's
  Back button does); the whole `URL` class is still a regex parser, not `nirvana_url`.
- Test: `nirvana_android/tests/session_history_test.rs` (5).
## Backlog (not live today)
Wire (no live equivalent, matters for real pages):
- Tables: border-collapse conflict resolution, caption-side
  (`nirvana_layout/grid_subgrid_tables.rs` table half, `fragmentation.rs`).
- CSS multi-column (`nirvana_layout/multicol.rs`; style has no column-* properties).
- Hyphenation / CJK-Thai word breaking (`nirvana_font/intl_shaping_bidi.rs`, check first).
- JS fakes: popovers / dialog top layer
  (`nirvana_style/top_layer_ui.rs`), execCommand undo/redo, pointer capture, visualViewport,
  text tracks, Selection.modify,
  XHR upload events, CanvasPattern.setTransform.
- Animated AVIF frame table (`nirvana_gfx/avif_decode.rs`), then delete the rest of it.

Decide per subsystem (large, test-only today):
- Only `nirvana_android/platform_services_hub.rs` uses: adblock `privacy_shield`, ipc
  `extensions_mv3`, dom `rich_edit_selection`, gpu `texture_atlas_glyphs`, html
  `forms_custom_elements`, media `av_codecs_pipeline`, net `webrtc_transport`, pdf
  `pdf_reader_renderer`, storage `vault_fts_history` (~74k lines).
- shader `wgsl_compiler`, gpu `webgpu_device`, wasm `wasm_simd_gc`, core
  `wpt_stress_harness`, gfx `paint_controls_svg`, `tile_compositor`, layout
  `modern_css_layout`, `incremental_layout`, `spatial_hit`, js `web_observers_nav`, html
  `parallel_preload`, workers `atomics`, storage `btree`, net `doh`, webgl `cubemap`,
  sw `push_sync`, style `web_animations`, font `shaper`.
- priti12 (JS engine thread's crate): `ssa_regalloc`, `runtime_polish`, `es_conformance`,
  `jit_ic_spec`, `intl/cldr_extra`, `gc_stress`.

## Hub subsystems: wiring plan (Aryan chose "wire for real", Dec 31)
Audit of the code behind `platform_services_hub.rs` (real logic unless noted):
- storage `vault_fts_history`: hand-written SHA/HMAC/HKDF/PBKDF2/BLAKE2b/(X)ChaCha20-Poly1305 with
  RFC vectors. `Csprng::from_entropy` uses OS randomness since round 5 (it seeded from
  clock/PID/addresses); the Argon2id-style KDF has no RFC 9106 vectors: fix before any vault use. Search (BM25F, frecency) and CRDT sync look real.
  Live today: Kotlin `BrowserStorage` (SharedPreferences JSON) + linear `contains()` omnibox.
- adblock `privacy_shield` + ipc `extensions_mv3`: real filter compiler, removeparam,
  redirect surrogates, DNR evaluate, MV3 manifest parser. CNAME uncloaking only has in-memory
  resolvers (use net `doh.rs`). No extension JS runtime. `cosmetic_rules.rs`
  `ExtendedAdBlockEngine` duplicates removeparam/CNAME and is also unused.
- pdf `pdf_reader_renderer`: real parser/xref/filters/text, live in the PDF viewer since round 43 (DCTDecode and inline-image filters fixed there). Was: DCTDecode passed raw and
  drawn as pixels (~:1905, :6781); text drawn with a 5x7 bitmap font (~:5327).
- net `webrtc_transport`: STUN/ICE/SDP/SRTP/SCTP real; FAKE DTLS (premaster sent in clear
  ~:5242, unencrypted app data ~:4902, XorShift RNG ~:112). Not shippable until DTLS is real.
- media `av_codecs_pipeline`: bitstream parsers/resampler/jitter real; FAKE decoders
  (flat-colour video ~:6564, Opus = sine ~:6999, AAC/FLAC/Vorbis = silence) and encoders.
  Back with Android MediaCodec over JNI.
- dom `rich_edit_selection` (RichEditor::exec_command_by_name) and html
  `forms_custom_elements` (FormValidator, FormDataSet): real, work on DomTree.
- gpu `texture_atlas_glyphs`: real CPU allocators + LRU; live `renderer.rs` Atlas is one
  shelf wiped when full.
- engine.rs `web_platform` bridge: stored, never called; `browser_ux` only for 2 DevTools calls.

Order: 1 execCommand + ElementInternals + POST forms; 2 omnibox history search (Rust index via
JNI, Kotlin store stays source of truth); 3 privacy shield after should_block (removeparam done in round 6; redirect surrogates, CSP,
CNAME next);
4 GPU multi-page atlas; 5 PDF viewer after JPEG + font fixes; 6 MV3 DNR, then content scripts;
7 vault after OS CSPRNG + KDF validation; 8 WebCodecs on MediaCodec; WebRTC last (real DTLS).

## Round 38

- Removed `nirvana_js/src/web_observers_nav.rs` (5462 lines) and its test file (20 tests). It was a second, test-only copy of MutationObserver / IntersectionObserver / ResizeObserver / History that nothing in the engine used. A probe confirmed the live observers in the realm are real (records, thresholds, size changes), and session history became real in round 37.
- `element.style` faked its list: `style.length` was `undefined`, `style[0]` and `style.item()` read nothing and `getPropertyPriority` was missing. They now read the declared longhands from the style attribute through `nirvana_css::cssom::DeclarationBlock` (`length`, `item(i)`, index access through the proxy, `getPropertyPriority`).
- `KeyboardEvent.which` was always 0. It now falls back to `keyCode`, then `charCode`, as UI Events §B says; `charCode`, `location` and `isComposing` now exist.
- Test: `nirvana_android/tests/style_length_and_key_which_test.rs` (3).
- Checked and left for later (big jobs): the JS `URL` class and `nirvana_url` are not WHATWG (no IDNA, no percent-encoding, credentials dropped, hex IPv4 kept); the Navigation API (`window.navigation`) is absent; WebGL `texImage2D` takes only typed arrays; `:valid`/`:invalid` don't match in the Rust style matcher (validity lives only in JS); `OffscreenCanvas`, `createImageBitmap` and `AudioContext` are missing.
- Stopped here on Aryan's word (Dec 31). Suggested next round when work restarts: the engine has 6 separate "same site?" functions, each with its own public-suffix list (cookies, process isolation, adblock can disagree). Fold them into one.

## Round 39 (Jan 1, restart)

Aryan said he sees no change in the browser after all the work. Two findings:

- **The installable APK:** CI's own jobs never build the app, but the UI thread's `.github/workflows/android-apk.yml` (added Jan 1) does: every push to main that touches the engine or the app leaves `nirvana-apk` (the arm64 release APK with the engine library) under that run's Artifacts, plus emulator screenshots. I first added the same job to `ci.yml`, then found that workflow and removed mine as a duplicate. The runner signs with its own debug key, so that APK installs over a locally built one only after the local one is uninstalled (which clears the app's data).
- The overflow menu's items (reader view, desktop site, dark web pages, find in page, save as PDF, share, add to start, clear data) were checked: each reaches the engine.

**One Public Suffix List (`crates/nirvana_psl`).** Seven places each had their own short suffix list (15 to 300 entries) and disagreed about what one site is:

| Where | Used for | Missing before (examples) |
|---|---|---|
| `nirvana_net` `web_security::registrable_domain` | SameSite and partitioned-cookie keys | github.io, everything but 18 two-label suffixes |
| `nirvana_net` `chrome_net_zstd::PublicSuffixTable` | `Sec-Fetch-Site`, cookie jar's public-suffix refusal | ~300 curated rules only |
| `nirvana_ipc` `isolation` / `extensions_mv3` | which sites share a process; extension host permissions | com.ng, web.app, blogspot.com |
| `nirvana_adblock` `cosmetic_rules` / `privacy_shield` | `$third-party` and `$domain` checks | cosmetic: github.io (15 suffixes) |
| `nirvana_storage` vault `OriginMatcher` | which saved logins fill on a page; WebAuthn RP IDs | web.app, blogspot.com, com.ng; any single label (`com`) |
| `nirvana_android` `autofill_media_ux::is_public_suffix` | WebAuthn RP ID check | ~90 entries |

- `nirvana_psl` compiles in the full list from publicsuffix.org (fetched from its official GitHub repository, comments removed, MPL-2.0 header kept, listed in NOTICE): 10,646 lines, ICANN and private sections, indexed on first use. It passes the list's own checkPublicSuffix vectors (wildcards, exceptions, Japan, `*.ck`/`!www.ck`, K12, IDN in Unicode).
- Every function above now asks `nirvana_psl` (`site`, `registrable_domain(_in)`, `is_public_suffix(_in)`); the old lists are deleted. `PublicSuffixTable` is a thin wrapper (its unused `add_rule` is gone).
- Real bugs this fixed (each test fails on the old code): a saved login for `shop.com.ng` filled on `evil.com.ng`, and one for `alice.web.app` on `bob.web.app`; a WebAuthn RP ID of `com` matched every .com site; `shop.com.ng` and `evil.com.ng` shared a process; adblock's cosmetic rules treated every github.io site as first-party to every other.
- Tests: `nirvana_psl/tests/psl_test.rs` (3), `nirvana_storage/tests/vault_public_suffix_test.rs` (2), `nirvana_ipc/tests/isolation_public_suffix_test.rs` (1), `nirvana_adblock/tests/third_party_public_suffix_test.rs` (1). Suite: 3937 pass, 1 known failure (Hindi PDF).
- Left: hosts in `xn--` form match only ASCII rules (no punycode decoding); the JS `URL` class and `nirvana_url` are still not WHATWG (next round).

## Round 40: form validity you can see

Pages style their forms with `input:invalid`, `:user-invalid`, `:out-of-range` and
`form:invalid` (red borders, "enter a full email address" notes, a greyed Sign up
button). None of these matched: the style matcher had no arms for them, so every such
rule was dropped silently. Before/after of a sign-up form:
`/mnt/project-files/browserengine-shots/round40-form-validity-before-after.png`.

What was fake or unused, and what it is now:

- **`nirvana_html` had a complete constraint-validation engine that nothing used on a
  real page.** `FormValidator`, `InputConstraintSpec`, `ValidationReport` and its
  `ControlPseudoStates` were only reached by their own tests; `InputConstraintSpec::from_dom`
  read attributes only (the `value` attribute, not what was typed; `checked` attribute,
  not checkedness; the `selected` attribute; no files; no custom error).
  `from_dom` now reads the control's live state from `DomTree`: `control_value` and
  the dirty flag, `checkedness`, `selected_options` (with the placeholder label
  option), `input_files`, and the new `custom_validity`. Bad input (text in a number or
  date field that doesn't parse) is detected from the raw value.
- **A second regular-expression engine.** `forms_custom_elements.rs` carried its own
  1,068-line ECMAScript regex parser and backtracker for `pattern`, with its own
  limits (a handful of `\p{}` classes). `EcmaRegExp` now compiles `^(?:pattern)$` with
  priti12's RegExp (flag `v`, falling back to `u`), so a pattern means exactly what it
  means to page script; compiled patterns are cached (64 per thread). Dependency
  added: `nirvana_html -> priti12` (no cycle: priti12 has no dependencies).
- New `nirvana_html::element_validation(tree, id)`: one control's `ValidationReport`
  with radio groups resolved as a whole (same name and form owner; required if any is)
  and `:user-valid`/`:user-invalid` from the DOM's user-validity flag.
- `DomTree` gains `custom_validity` (set by `setCustomValidity`) and `user_validity`
  (set when the engine delivers a `change` event, and for every control of a form on a
  submission attempt: `reportValidity`, `requestSubmit`, submit buttons; cleared by
  reset).
- `nirvana_style` matcher: `:valid`, `:invalid` (controls by their own validity; `form`
  and `fieldset` invalid when an owned control is, including controls elsewhere with a
  `form=` attribute), `:user-valid`, `:user-invalid`, `:in-range`, `:out-of-range`.
  `nirvana_html` moved from dev-dependency to dependency of `nirvana_style`.
- **The JS realm's own copy of validation** (`computeValidity`, about 110 lines in
  `dom_prelude.js`, with its own email regex, radio group and step arithmetic) is gone.
  `validity`, `willValidate`, `checkValidity`, `reportValidity`, `validationMessage` and
  `setCustomValidity` ask natives (`__nirvanaValidity`, `__nirvanaSetCustomValidity`,
  `__nirvanaSetUserValidity` in `dom/extras.rs`), so script and CSS can't disagree.
  `checkValidity` now skips barred controls (a disabled field with a custom error no
  longer fails it).
- Test: `nirvana_android/tests/form_validity_pseudo_test.rs` (4). Suite: 3941 pass, 1
  known failure (Hindi PDF).
- Left: `getComputedStyle` reports no `outline-*` values (the property exists in style,
  not in the computed-style table); the validation messages are still the JS realm's
  English strings (nirvana_html's localized `ValidationMessage` is not used for them).

## Round 41: images from blob: URLs, ImageBitmap, OffscreenCanvas

- **`<img src="blob:...">` never showed.** An upload preview (`URL.createObjectURL(file)`),
  a pasted image, a canvas `toBlob` result: the image loader only fetched over the
  network, so a blob URL failed to join the page URL and the image stayed blank.
  `fetch_and_decode_images` now reads blob URLs from the page (`JsRuntime::resolve_blob_bytes`,
  the Blob's bytes through `__nirvanaBlobFor`), decodes them like any image and keeps
  them under the blob URL; `blob_images_settled` makes the next tick fire their `load`
  (or `error`), as background loads do when they arrive. Before/after:
  `/mnt/project-files/browserengine-shots/round41-blob-image-before-after.png`.
- **`canvas.transferControlToOffscreen` was a stub that always threw.** Feature checks
  (`'transferControlToOffscreen' in canvas`) passed and the page then crashed on the
  call. Removed: pages now take their non-offscreen path.
- **`OffscreenCanvas`, `createImageBitmap`, `ImageBitmap` did not exist.** Added in
  `canvas_prelude.js`, with snapshots the engine keeps as images
  (`CanvasBackend::{snapshot, put, forget}`, natives `__nirvanaCanvasSnapshot`,
  `__nirvanaImagePut`, `__nirvanaImageForget`; keys limited to `nirvana-canvas:` and
  `nirvana-bitmap:` so a page can't replace its real images).
  - `OffscreenCanvas(w, h)`: `getContext('2d')` (the same 2D context), `width`/`height`
    (a new size clears it), `transferToImageBitmap()` (then blank), `convertToBlob()`
    (PNG). Drawing one rasterises it at that moment, and again only after it changed.
  - `createImageBitmap(source[, sx, sy, sw, sh][, options])` for images, canvases,
    offscreen canvases, ImageBitmaps, ImageData and Blobs; crop (negative sizes
    normalised, zero is a RangeError), `resizeWidth`/`resizeHeight` (aspect kept when one
    is given), `resizeQuality: 'pixelated'`, `imageOrientation: 'flipY'`. A cross-origin
    image's bitmap taints the canvas it is drawn into.
  - `ImageBitmap.close()`: width and height become 0 and drawing it throws
    InvalidStateError; its pixels stay while a canvas that drew it still shows them
    (freed at the next frame once nothing refers to them).
- **A canvas drawn into another showed last frame's pixels (or nothing, on the first).**
  Canvases were rasterised in the order the page first asked for their contexts, so a
  buffer canvas made after the main canvas was painted after it. `rasterize_canvases`
  now paints a canvas before every canvas whose commands draw it.
- Test: `nirvana_android/tests/image_bitmap_offscreen_test.rs` (7). Suite: 3980 pass, 1
  known failure (Hindi PDF).
- Left: `createImageBitmap(video)` rejects (video frames aren't readable from script
  yet); `ImageBitmapRenderingContext` (`getContext('bitmaprenderer')`) is absent; an
  OffscreenCanvas in a worker is not supported.

## Round 42: one URL parser, the URL Standard's

- **Script's `URL` was a regular expression** (`webapi/mod.rs`, about 150 lines): `host`
  kept `user:pass@`, `bücher.de` stayed in Unicode, `0x7f.1` and `2130706433` weren't
  IPv4 addresses, `[0:0::1]` wasn't compressed, spaces and `é` stayed raw in `href`,
  `http://ex ample.com` parsed, and setters wrote strings without checking them
  (`u.hostname = 'bad host'` stuck). Sites that build, compare or send URLs (routers,
  API clients, OAuth redirects, analytics) got different strings than in any browser.
- **`nirvana_url` (the engine's own parser) wasn't the URL Standard either**, despite its
  doc comment: it dropped credentials, collapsed `//` in paths, lost port 0, didn't
  normalize IPv4/IPv6 or IDN hosts, didn't percent-encode, rejected `a b`, and resolved
  relative references with string concatenation.
- `crates/nirvana_url/src/parser.rs` is now the standard's basic URL parser state
  machine (§4.4) with the host parser (§3.5: IPv4 in all number forms, IPv6 with
  compression and embedded IPv4, opaque hosts, forbidden code points), Punycode for
  non-ASCII labels (UTS 46 mapping reduced to lowercasing, full-stop variants and
  removal of soft hyphens and zero-width joiners; no NFC), every percent-encode set, dot
  segments including `%2e`, Windows drive letters in `file:` URLs, opaque paths, and the
  state overrides the setters use (`Url::set(UrlComponent, value)`). New accessors:
  `username`, `password`, `explicit_port`, `host_port`, `origin`, `has_opaque_path`,
  `is_special`, `parse_with_base`. `port()` still returns the default port when none
  is written; `host()` is still `None` for an empty (`file:`) host.
- The JS realm's `URL` reads and sets through natives (`__nirvanaUrlParse`,
  `__nirvanaUrlSet`), so page script and the engine agree on every URL; `URL.parse` is
  added; `searchParams` still writes back to the query.
- One old test changed: `url_test.rs` expected `base.join("z:/foo/bar.css")` to be
  path-relative; every browser (and the standard) reads `z:` as a scheme.
- Tests: `nirvana_url/tests/whatwg_url_test.rs` (5 test sets, 110 inputs with the
  standard's results, RFC 3986 reference resolution, setters),
  `nirvana_android/tests/js_url_whatwg_test.rs` (3). Suite: 4004 pass, 1 known failure.
- Left: full UTS 46 (NFC, mapping tables, the disallowed list) and `xn--` label
  validation; URLSearchParams is still its own JS implementation (correct for the
  common cases).

## Round 43: pictures, text files and PDFs open in the browser (Jan 1)
- **Every response was parsed as HTML.** Opening a picture's address, a `.txt`/`.json`
  file or a PDF showed its raw bytes as a wall of garbage text (see
  `browserengine-shots/round43-document-viewers-before-after.png`).
- New `nirvana_android/src/document_viewer.rs`: `classify(content_type, body)` (type
  first; a missing or `octet-stream` type is sniffed for PDF/PNG/JPEG/GIF/WebP/BMP/ICO
  signatures), and three documents the engine lays out like any page:
  - image document: dark backdrop, picture centred and fitted to the width, title
    `name (W×H)`. The navigation's own bytes are decoded and placed in the image cache,
    so the picture is not downloaded twice;
  - text document: the text in a wrapped `<pre>` (never parsed), JSON pretty-printed by
    a small validating printer (`pretty_json`, depth-bounded);
  - PDF viewer: `nirvana_pdf` rasterizes each page's graphics (first 16 pages, 2x) and
    the page's upright text is laid over the bitmap as positioned `<span>`s in the
    engine's own fonts (family/bold/italic mapped from the PDF font name, colour from
    the fill colour), so PDF text is sharp, selectable and reachable by Find in page.
    Link annotations become links (web/mail only; internal ones jump to `#page-N`). The
    title is the PDF's `/Title` or the file name. An unreadable file gets "This PDF
    could not be opened". Page bitmaps go straight into the image cache (not subject to
    data saver's image deferral).
- Hooked in `fetch_navigation_offline_safe` (the one navigation path): no meta-refresh
  and no XHTML parse for viewer documents; a 4xx/5xx keeps the old error page.
- `nirvana_pdf`: `ExtractedTextSpan` gained `color`, `invisible` (render mode 3) and
  `upright`; `RenderOptions::text_layer` leaves upright text out of the raster.
  **Fakes fixed:** a `DCTDecode` (JPEG) image was "decoded" by passing the compressed
  bytes through and painting them as pixels; it is now decoded with the engine's image
  codecs (soft mask applied, scaled to the decoded size). Inline images ignored their
  `/F` filter and painted compressed bytes; they now run the filter chain too.
- `nirvana_net` file handler: more extensions get a type (`pdf`, `gif`, `webp`, `avif`,
  `bmp`, `ico`, `xml`, `md`, `csv`, `log`, `mjs`, `xhtml`), so files from the device use
  the same viewers.
- **Deleted `nirvana_android/src/platform_services_hub.rs` (6,555 lines) and its test
  (25 tests).** Nothing used it: it wrapped the PDF reader, vault, privacy shield,
  WebRTC, codecs, editor and atlas behind one struct that no code constructed. The PDF
  part is now real (this round); the others stay listed under "Hub subsystems" above.
- Tests: `nirvana_android/tests/document_viewer_test.rs` (6: classification, JSON,
  picture centred with one download, text not parsed, PDF text/colour/font/link/
  graphics/Find in page and the error page, `file://` files),
  `nirvana_android/tests/pdf_embedded_images_test.rs` (2, both fail on the old code),
  `nirvana_pdf/tests/text_layer_test.rs` (1). Suite: 3997 pass, 1 known failure.
- Left: rotated PDF text is still painted with the reader's 5x7 bitmap font (the raster
  text path for any caller with `text_layer: false`); it should draw real glyphs with
  `nirvana_font`. Save as PDF writes no link annotations and no `/Title`, and its table
  borders sit half a line off the cell text (poppler shows the same, so it is the
  exporter). No download for other binary types (`octet-stream` still falls through to
  the page parser).

## Round 44: Save as PDF puts text in place and keeps links (Jan 1)
- **Every line of text in a saved PDF sat about one line too high.** The exporter used
  the display list's text origin as the PDF baseline, but that origin is the top of the
  run's line box (the engine paints the baseline one font ascent below it). Table cell
  text crossed the cell's top border and headings overlapped the line above
  (`browserengine-shots/round44-save-as-pdf-before-after.png`; poppler showed the same,
  so it was the exporter). `nirvana_pdf/src/renderer.rs` `render_text` now adds the
  run's font ascent, like `nirvana_gfx::Canvas::draw_text`.
- **Saved PDFs had no links**, though the writer could write link annotations
  (`PdfPage::add_link`, unused by the exporter). `PdfExportOptions::links`
  (`PdfExportLink { rect, uri }`, document CSS px) is new; the exporter clips each link
  to the pages it reaches. `engine.rs` `print_links` walks the layout tree: every text
  run, picture or block inside an `<a>`/`<area>` whose `href` resolves to http(s) or
  mailto (javascript: and others are dropped), with a link's pieces on one line joined.
- Tests: `nirvana_android/tests/print_to_pdf_layout_test.rs` (2; both fail on the old
  code). Suite: 4018 pass, 1 known failure (the Devanagari print test needs a
  Devanagari font, which this machine lacks; CI installs one).
- Left: links inside CSS transforms use their untransformed boxes; `<base href>` is not
  applied (the engine's link clicks don't apply it either).

## Round 45: typing reaches the page, Enter submits, the right keyboard (Jan 1)
- **Typing sent the page nothing.** `insert_text`/`delete_backward` changed the value
  and repainted, with no `keydown`, `beforeinput`, `input`, `keyup`; a tap that focused
  a field fired no `focus`/`blur`, and leaving a field never fired `change`. Search
  suggestions, live filters, character counters, React/Vue controlled inputs and
  validation-as-you-type did nothing (`browserengine-shots/round45-typing-before-after.png`).
- Now (`engine.rs` `edit_insert`, `delete_backward`, `focus`, `blur`, `press_enter`; prelude
  `__nirvanaBeforeUserEdit`/`__nirvanaAfterUserEdit`/`__nirvanaUserFocus`/`__nirvanaUserEnter`):
  keydown (229 "Unidentified", as Chrome on Android sends for IME input), cancelable
  `beforeinput` (cancelling stops the edit), the edit, `input` (with `inputType`/`data`),
  keyup; a focus change the user makes fires `change` (when the value changed since
  focus) then blur/focusout/focus/focusin. Typing over a selection replaces it;
  `maxlength` caps typing. New runtime call `call_global_with_node_and_strings`.
- **Enter/Go/Search only closed the keyboard.** `press_enter` sends keydown/keypress
  Enter; unless cancelled, a textarea gets a new line (`insertLineBreak`) and a
  single-line field does implicit submission (HTML §4.10.21.2: click the default
  button, or submit when it is the form's only blocking field), committing `change`
  first. JNI `nativePressEnter`.
- **Every field got the same plain-text keyboard** (suggestions on, learning on, even for
  passwords). `focused_input_info` (JNI `nativeFocusedInputInfo`) gives type, inputmode,
  enterkeyhint, multiline and form; Kotlin `KeyboardSpec` maps it: number/tel/email/url
  layouts, password with no learning, `inputmode` overrides, Enter labelled Search/Go/
  Done/Send (`enterkeyhint`), new line in textareas. `NirvanaView` restarts input on each
  field tap, and Enter as a key event or a "\n" commit goes to `press_enter`.
- Spec fix in the prelude: events the browser fires itself (focus changes, `submit`
  from `requestSubmit`, a checkbox's input/change) are now `isTrusted`.
- Tests: `nirvana_android/tests/typing_events_test.rs` (7), Kotlin `KeyboardSpecTest` (3).
  Rust suite 4032 pass, 1 known (missing Devanagari font locally); Kotlin compile, unit
  tests and lint pass on CI (wip/deadcode-round-45).
- Left: `enterkeyhint=next/previous` (focus the next field) is not supported and shows
  Go/Done; composition (`setComposingText`) is still not shown as it is typed (only
  committed text reaches the field), and `inputmode=none` still shows a keyboard.

## Round 46: the keyboard's word in progress (Jan 1)
- **A predictive keyboard's word never reached the field while it was typed.** Gboard and
  most Android keyboards send each word with `setComposingText` and commit it at the
  space. `NirvanaView`'s input connection left composing text in
  `BaseInputConnection`'s own hidden buffer, so the field showed nothing until the word
  was committed, and `finishComposingText` (the keyboard closing, a tap elsewhere)
  dropped the last word altogether. The keyboard also read an empty field around the
  caret (no suggestions from context, no capital at a sentence start).
- Engine: `set_composing_text` (replaces the word so far, or the selection, caret after
  it), `commit_text` (replaces and ends the word, or types), `finish_composing_text`,
  `focused_caret`; the word ends on focus moves, typing, Backspace, Enter and
  navigation. The page gets `compositionstart`/`compositionupdate`/`compositionend` and
  `beforeinput`/`input` with `inputType` "insertCompositionText" and `isComposing`.
  Prelude gains the `CompositionEvent` constructor (it was missing; `createEvent` listed
  it). JNI `nativeSetComposingText`/`nativeCommitText`/`nativeFinishComposingText`/
  `nativeFocusedCaret`.
- Painting: `FormState::composition`; the word is underlined in the text colour
  (`browserengine-shots/round46-keyboard-word-before-after.png`).
- Kotlin: `setComposingText`, `finishComposingText`, `getTextBeforeCursor`,
  `getTextAfterCursor` (UTF-16 offsets from the engine's character caret).
- Tests: `typing_events_test.rs` +3 (10). Suite 4044 pass, 1 known (Devanagari font);
  Kotlin compile/tests/lint and aarch64 clippy pass on CI (wip/deadcode-round-46).
- Left: the underline is not drawn in textareas' multi-line layout beyond the first line
  position used for inputs (it follows the same single-line text path), and
  `getExtractedText`/`setSelection` from the keyboard are not wired.

## Round 47: datalist suggestions (Jan 1)
- **A field's `<datalist>` never showed.** `<input list=...>` is how sites offer
  city, size, model or tag suggestions; the app showed nothing. `nirvana_html`'s
  `DatalistFilter` (ranked exact > prefix > word start > substring, over value and
  label, disabled options skipped) was written but unused.
- Engine: `datalist_suggestions()` (the focused text-like input's list filtered by what
  is typed, at most 8, the option equal to the whole value left out, JSON
  `[{"value","label"?}]`) and `choose_datalist_suggestion(value)` (fills the field,
  `beforeinput`/`input` with "insertReplacementText", honours maxlength). JNI
  `nativeDatalistSuggestions`/`nativeChooseDatalistSuggestion`. The filter now folds
  case beyond ASCII (`to_lowercase`).
- Kotlin `DatalistPopup` (a non-modal `ListPopupWindow` under the field, keyboard stays
  open): refreshed after every keyboard edit and field tap, closed on scroll, Enter,
  tapping outside a field, navigation and teardown. No screenshot: the list is an
  Android popup, not engine-painted.
- Tests: `nirvana_android/tests/datalist_suggestions_test.rs` (2). Suite 4048 pass, 1
  known; Kotlin compile/tests/lint and aarch64 clippy pass on CI (wip/deadcode-round-47).

## Round 48: call, mail, WhatsApp, map and intent links open their app (Jan 1)
- **Tapping a `tel:`, `mailto:`, `sms:`, `geo:`, `whatsapp:`, `upi:` or `intent:` link did
  nothing.** The engine reported the href, but `NavigationPolicy.pageMayNavigate`
  (correctly) refuses non-web schemes for page navigation and the app only logged it.
  Business sites' "Call", "Email us", "Chat on WhatsApp", "Directions" and UPI "Pay"
  buttons were dead.
- Kotlin `engine/AppLinks.kt`: any scheme the browser does not load itself is an app
  link; `open` starts `ACTION_VIEW` with `CATEGORY_BROWSABLE` (the dialer with the number,
  not a call). An `intent:` link is parsed with `Intent.parseUri`, limited to view, with
  its component and selector removed; when no app takes it, its
  `S.browser_fallback_url` (http/https only) loads instead, otherwise a notice says no
  app can open it. Only a tap (`NirvanaView.onAppLinkListener`, from the tap path)
  opens an app; script navigations to these schemes stay refused. No manifest change
  (`startActivity` needs no `<queries>`).
- Tests: Kotlin `AppLinksTest` (3). CI: Kotlin compile/tests/lint pass (wip/deadcode-round-48).

## Round 49: links meant for a new tab open one (Jan 1)
- **`target="_blank"` was ignored**: every tapped link replaced the current page, so a
  search result, a "read more" or a store's "open in new tab" link lost the page the
  user was on. `NirvanaEngine::link_opens_new_tab(node)`: `_blank` or a named target
  (no frame here has one), from the link's own `target` or the document's
  `<base target>`; `_self`/`_parent`/`_top` keep the tab. The tap JSON from
  `nativeHandleClick` carries `"new_tab"`, and `NirvanaView` sends such links to the
  app's new-tab handler (the same one `window.open` uses, keeping incognito).
- **The tap JSON was read with regexes**, so a link or caption with a quote or a
  backslash came back cut or with escape sequences in it; `parseHitTargetJson` now uses
  `JSONObject`, and `escape_json` escapes every control character (a raw one made the
  JSON invalid).
- Tests: `nirvana_android/tests/link_target_test.rs` (2). Suite 4056 pass, 1 known;
  Kotlin and aarch64 clippy pass on CI (wip/deadcode-round-49).

## Round 50: downloads, and video/audio addresses (Jan 1)
- **There was no download at all.** A link to a zip, an APK, an office file or any
  `Content-Disposition: attachment` response was parsed as a page and showed its bytes
  as garbage text (and became the tab's page and a history entry).
- `document_viewer::download_offer`: an attachment, or a type no page view shows
  (archives, APKs, installers, `application/vnd.*` office files, fonts, unsniffable
  `octet-stream`), over http(s), is a download: JSON `{"url","filename","mime","size"}`
  with the name from `filename*=` (RFC 8187 UTF-8) or `filename=`, else the address,
  made safe (`safe_file_name`: no folders, reserved or control characters, not hidden,
  at most 120 characters). `fetch_navigation_offline_safe` returns it as
  `PreparedNavigation::download`; committing it (JNI and `apply_prepared_navigation*`)
  keeps the page and history and leaves `pending_download`
  (`take_download_offer`, JNI `nativeTakeDownloadOffer`).
- Kotlin `engine/Downloads.kt`: the system `DownloadManager` with the tab's cookies
  (so signed-in downloads work), progress and "open" in its notification; to the shared
  Downloads folder on Android 10+, the app's own Downloads folder before (the shared one
  needs a storage permission). `MainActivity.loadUrlInternal` restores the tab (page,
  home screen, omnibox, the back entry it pushed) and shows "Downloading name".
- **A video or audio address** (`video/*`, `audio/*`) now opens a player page
  (`ViewerKind::Media`, `<video controls>` on black; a tap plays it in the app's player)
  instead of garbage.
- Also fixed the lint error on main that failed CI's Kotlin job
  (`BrowserListsSheet.kt`: `importantForAutofill` needs API 26; now guarded).
- Tests: `nirvana_android/tests/downloads_test.rs` (3). Suite 4070 pass, 1 known; Kotlin
  compile/tests/lint and aarch64 clippy pass on CI (wip/deadcode-round-50).
- Left: the engine's navigation fetch still reads the whole file before it knows it is a
  download (the download manager then fetches it again); `<a download>` and `blob:`/
  `data:` downloads ("Export CSV" buttons in web apps) are not handled; POST results
  that are files are not downloaded.

## Round 51: `<a download>` links and Export buttons (Jan 1)
- **Fake:** the prelude's link activation returned early for any link with a `download`
  attribute ("No download manager to hand the file to"), so a web app's Export CSV /
  Download button (`a.href = URL.createObjectURL(blob); a.download = 'x.csv'; a.click()`)
  did nothing, and a tapped `<a download>` opened the file as a page.
- `nirvana_js`: `__nirvanaDownload(href, name)` host function; a `blob:` or `data:`
  file's bytes and type are read at once (pages revoke the blob right after the click),
  at most 64 MB and 8 waiting. `DomHandle::pending_downloads`,
  `JsRuntime::take_pending_downloads`, exported `ScriptDownload`. The prelude calls it
  for same-site, `blob:` and `data:` addresses; another site's file is followed like a
  link, as in browsers (the server's headers then decide, see round 50).
- Engine: the tap path handles `<a download>` the same way (`link_downloads`) and
  returns no href, so the app stays on the page; `take_script_download` (JSON
  `{"url","filename","mime","size","inline"}`, from
  `document_viewer::link_download_offer`: the page's name made safe, else the
  address's, else "download", plus an extension for the type) and
  `take_script_download_bytes`; JNI `nativeTakeScriptDownload(Bytes)`.
- Kotlin: `NirvanaView.onDownloadListener` (polled with the timer loop, with the
  page's cookies for an address); `Downloads.save` writes bytes to Downloads with
  MediaStore on Android 10+ (no permission), the app's Downloads folder before, as
  "name (1).ext" when the name is taken; `MainActivity` shows "Saved name to
  Downloads". Same-site addresses go to `Downloads.start` (round 50).
- Changed `element_click_activation_test`: it asserted that a cross-origin download link
  is not followed, which was the fake behaviour.
- Tests: `link_download_test.rs` (4), Kotlin `DownloadsTest` (1). Suite 4077 pass, 1
  known; Kotlin CI and aarch64 clippy pass (wip/deadcode-round-51).
- Left: `window.open(blobUrl)` / `location = blobUrl` for binary blobs, and
  `showSaveFilePicker`, are not saved.

## Round 52: the keyboard's Next key in forms (Jan 1)
- **Missing:** the keyboard's action key was always Go (or the page's `enterkeyhint`)
  in a form, so on a sign-up form tapping it after the first field submitted the half-
  filled form; `enterkeyhint="next"`/`"previous"` were ignored, and nothing moved focus.
- Engine: `adjacent_text_field(forward)`: the form's text fields in document order
  (form owner from the `form` attribute or the enclosing form; textareas and text-like
  inputs that are shown, enabled, not read-only, not `tabindex=-1`);
  `focus_adjacent_field(forward)` focuses it with the caret at the end (page gets
  change/blur/focus as for a tap) and scrolls it into the upper half of the screen,
  above the keyboard. `focused_input_info` adds `has_next`/`has_previous`. JNI
  `nativeFocusAdjacentField`.
- Kotlin: `KeyboardSpec.of(..., hasNext, hasPrevious)`: a form field with another after
  it shows Next (Go on the last), `enterkeyhint` next/previous honoured, and the
  NAVIGATE_NEXT/PREVIOUS flags for keyboards with arrow keys. `NirvanaView` handles
  IME_ACTION_NEXT/PREVIOUS by moving focus and restarting input (the next field may
  want an email, number or password keyboard).
- Tests: `next_field_test.rs` (2), `KeyboardSpecTest` (+1); `typing_events_test` expects
  the new info fields. Suite 4087 pass, 1 known; Kotlin CI and aarch64 clippy pass.
- Screenshot: /mnt/project-files/browserengine-shots/round52-keyboard-next.png.

## Round 53: Find in page highlights (Jan 1)
- **Half fake:** `find_in_page` counted layout runs whose ASCII-lower-cased text contained
  the words (two matches in a line counted once, `É`/`CAFÉ` and other scripts' capitals
  never matched) and scrolled to the line; nothing was highlighted, so the user had to
  find the word on the screen. Closing the bar did nothing. (`browser_ux_bridge`'s
  find session, never called by the app, guessed highlight rects from byte ratios of
  a box's width; it is still unused.)
- `nirvana_gfx::builder`: `FindPaint` in `FormState` (the words, the current match as
  text node, line run and start); `find_matches`/`find_fold` (character-wise Unicode
  lower case, no-break space as space, no overlaps). The painter measures the text
  before each match with `measure_run` and fills the font's box behind it: yellow
  (255,235,59), the current match orange (255,150,50), as in Chrome.
- Engine: `find_in_page` lists every occurrence in layout order (`collect_find_matches`),
  wraps the index, scrolls only when the current match is outside the upper part of the
  screen the keyboard leaves free, re-renders; an empty query or `clear_find` removes the
  highlights; navigation clears them.
- Kotlin: emptying or closing the find bar calls `NirvanaEngine.clearFind()`; a search
  with no matches redraws too.
- Tests: `find_in_page_test.rs` (3, pixel checks of the colours). Suite 4093 pass, 1
  known; Kotlin CI and aarch64 clippy pass.
- Screenshot: /mnt/project-files/browserengine-shots/round53-find-in-page-before-after.png.
- Left: a match that spans two elements (`en<b>gine</b>`) or a line break is not found;
  right-to-left runs are counted but not highlighted.

## Round 54: Reader view uses the real article extractor (Jan 1)
- **Unused:** `nirvana_ipc::reader_find::ReaderModeExtractor` (a Readability-style
  extractor: candidate scoring by text and commas, class/id hints, link density,
  siblings, metadata for title, author, site and date) was never called. The app's
  Reader view used `collect_reader_blocks`: every `p`/`h1-3`/`li`/`blockquote` in the
  page outside `nav`/`aside`/`footer`, as plain text. So pictures, lists, links, code
  and tables were lost, the `<title>` with its " | Site" suffix was the heading and the
  article's own h1 came again, and comments and other page text came along.
- `extract_reader_html` now uses the extractor (fallback: the old blocks), demotes the
  article's h1 and drops it when it repeats the title, adds "Author · 30 Dec 2026"
  (`reader_date`), and makes every `src`/`href` a whole address against the page (its
  `<base>` too; `absolutize_reader_urls`), since the reader page is loaded without the
  article as its base, which had left pictures blank.
- Extractor: `reader_image_src` takes `data-src`/`data-lazy-src`/`data-original` before
  a `src` placeholder, else the first `srcset` candidate (lazily loaded news pictures).
- Kotlin `ReaderStyle`: styles for the byline, captions and code blocks.
- Tests: `reader_view_test.rs` (2, fixture `tests/fixtures/reader_article.html`). Suite
  4095 pass, 1 known; Kotlin CI and aarch64 clippy pass.
- Screenshot: /mnt/project-files/browserengine-shots/round54-reader-view-before-after.png.
- Still unused in `browser_ux_bridge`: its reader and find sessions (the engine calls
  the extractor directly).

## Round 55: selecting and copying page text (Jan 1)
- **Missing:** a long press did something only on a link; text on a page could not be
  selected, copied, shared or searched. The DOM Selection (`range_prelude.js`) and its
  painting (`paint_document_selection`) and `TextGeometry::caret_at` were there, used
  only by page script.
- Engine: `select_word_at(x, y)` (the word under the finger: letters and digits of any
  script with their marks and joiners, apostrophes inside a word; nothing off the text),
  `drag_selection_handle(start, x, y)`, `select_all_text`, `clear_text_selection`, all
  through the page's own `Selection` (prelude `__nirvanaUserSelect`, `...SelectAll`,
  `...ClearSelection`), so the page sees `selectionchange` and `getSelection()`;
  `selected_text` from new `TextGeometry::range_text` (only painted text, in reading order,
  white space as shown, a line break between lines: no script or style text);
  `selection_handles` (JSON, screen px). JNI for each.
- Kotlin `engine/TextSelectionUi.kt`: two drop handles (PopupWindows) that drag the ends,
  and the floating ActionMode with Copy, Share, Web search (new tab) and Select all; the
  handles follow the page as it scrolls; a tap, Back or a new page ends the selection.
  `NirvanaView.onLongPress` selects text when it is not on a link or a field.
- Tests: `text_selection_test.rs` (4: English, Hindi, apostrophes, off-text, handles,
  select all without script text, painted highlight). Suite 4112 pass, 1 known; Kotlin CI
  and aarch64 clippy pass.
- Screenshot: /mnt/project-files/browserengine-shots/round55-text-selection.png (the
  toolbar is Android's own and is not in the engine picture).
- Left: text inside fields (`input`/`textarea`) keeps its own handling; no magnifier
  while dragging.

## Round 56: long press on a picture (Jan 1)
- **Missing:** a long press on a picture did nothing (the long-press sheet needed a link),
  and on a picture inside a link it offered only the link: a picture could not be saved,
  opened on its own or its address copied.
- Engine: `image_address_at(x, y)`: the `<img>` under the finger (also inside a link or
  `<picture>`), at the address it shows: `img_chosen_src` (now shared with
  `discover_images`: `src`, or for a lazily loaded picture `data-src`, `data-original`,
  `srcset`, `<source srcset>`) made whole against the document's base. `save_image(address)`
  offers it through the download-link channel of round 51 (web pictures by address with the
  page's cookies, `data:`/`blob:` pictures as bytes; an address with no extension is saved
  as "image"). JNI `nativeImageAddressAt`, `nativeSaveImage`.
- Kotlin: `onLinkLongPressListener` gets the picture too; `LinkActionsSheet` adds Save
  image, Open image in new tab and Copy image address (link rows stay when the picture is
  in a link); `Downloads.start` leaves the type to the server when it is unknown.
- Tests: `image_actions_test.rs` (2). Suite 4118 pass, 1 known; Kotlin CI and aarch64
  clippy pass.
- Left: Share image (needs a file provider for the picture's bytes).

## Round 57: Find in page across markup and line wraps (Jan 1)
- Round 53's find matched inside one painted line run: a word split by markup
  (`en<b>gine</b>`), a phrase across a link or italics (`the <b>search</b> <a>box</a>`)
  or across a line wrap was not found.
- New `TextGeometry::find(dom, query)`: the painted text of each block as one string
  (Text nodes in document order, white space collapsed as shown, white-space-only nodes
  between inline elements as a space, a break between blocks), `find_fold` (moved here),
  each match mapped back to its DOM pieces and their boxes with `text_rects`.
- Painting moved next to the selection painter (`paint_find_matches`, shared
  `insert_behind_text`); `FormState::find`, `FindPaint`, `find_matches` and the builder's
  find code are removed, and `collect_find_matches`/`FindHit` with them.
- Tests: `find_in_page_test.rs` +1 (markup, link phrase, line wrap, not across
  paragraphs, not in scripts or hidden text, space between elements). Suite 4119 pass,
  1 known.
- Screenshot: /mnt/project-files/browserengine-shots/round57-find-across-markup.png.

## Round 58: pinch zoom and double-tap zoom (Jan 1)
- **Unused:** `compositor::PinchZoomController` (focal-point pinch math, meta viewport
  constraints, double-tap plan) was held by the engine and never driven; the app had no
  pinch or double-tap handling at all, so a page could not be zoomed.
- Engine: `render_scale()` is now the layout scale (`layout_scale()`: density times the
  meta viewport zoom, which layout and `css_viewport` use) times the pinch zoom, so the
  page is magnified without being laid out again; paint, hit tests, scroll limits,
  selection handles and focus bounds follow it. `begin_pinch`/`update_pinch`/`end_pinch`
  drive the controller (the point between the fingers stays under them; the engine's one
  scroll offset is the visual viewport's place), `double_tap_zoom` uses its plan (fit the
  block under the finger, at least a fifth of the screen wide; a second one zooms out),
  `apply_pinch` repaints the whole frame. `update_page_zoom` sets the controller's limits
  from the meta viewport (`user-scalable=no`, `maximum-scale`) and resets zoom for each
  page. `double_tap_zooms`: not on pages made for phones (`width=device-width` or
  `initial-scale>=1`), the app's own pages, or pages that forbid zoom, as in Chrome.
- Kotlin: `NirvanaView` feeds a `ScaleGestureDetector` (single-finger gestures stand by
  while pinching), `onDoubleTap` zooms; on pages where a double tap zooms, a tap clicks
  on `onSingleTapConfirmed` (Chrome's delay), elsewhere at once as before; scroll deltas
  divide by the pinch zoom.
- Tests: `pinch_zoom_test.rs` (5). Suite 4125 pass, 1 known; Kotlin CI and aarch64
  clippy pass.
- Screenshot: /mnt/project-files/browserengine-shots/round58-zoom-before-after.png.
- Left: zoom is not animated; pinch below 1x (zooming out past fit) is not offered.

## Round 59: back and forward return to where the page was scrolled (Jan 1)
- **Fake:** the page's `history.scrollRestoration` setter accepted `auto` and `manual`,
  but nothing ever restored a place: every back or forward opened the page at the top,
  because each load zeroes the scroll and the app's history kept only the URL and HTML.
- Engine: `restore_scroll_on_next_load(x, y)` is taken by the next page that loads (both
  load paths); `apply_scroll_restore` after each render scrolls there, keeps trying while
  the page grows (late pictures and fonts, up to ten seconds), and gives up when the user
  starts a scroll gesture or the page set `history.scrollRestoration = "manual"`.
- JNI `nativeRestoreScrollOnNextLoad`; Kotlin: `HistoryStep` keeps `scrollX`/`scrollY`
  (back stack, forward stack and both directions), `restoreHistoryStep` passes them on.
  Also removed the duplicate `pageScrollY` the new getter would have clashed with.
- Tests: `scroll_restore_test.rs` (3). Suite 4137 pass, 1 known; Kotlin CI and aarch64
  clippy pass.
- Screenshot: /mnt/project-files/browserengine-shots/round59-back-scroll-before-after.png.
- Left: the page's own history entries (`history.back()` inside a single-page app) still
  keep the page's current place, as before.

## Round 60: scroll anchoring, the text being read stays put (Jan 1)
- **Unused:** `compositor::ScrollAnchorTracker` (CSS Scroll Anchoring Level 1) was held
  by the engine and never driven; `overflow-anchor` was listed as a CSS property but not
  computed. When a picture, ad or font loaded above the part being read, the text jumped
  down the screen.
- Engine: `select_scroll_anchor` before each layout picks the leaf text or picture box at
  the top of the screen (not at the very top of the page, not inside fixed or absolute
  boxes or `overflow-anchor: none`); after a relayout `apply_scroll_anchor` scrolls by as
  far as that box moved. The pick is redone only after a scroll or a new layout, so still
  frames cost nothing. Cleared on each page load.
- Style: `ComputedValues::overflow_anchor_none` (`overflow-anchor: none | auto`, not
  inherited; cascade, `all` and the CSS-wide keywords handle it).
- Tests: `scroll_anchor_test.rs` (3). Suite 4140 pass, 1 known; clippy clean.
- Screenshot: /mnt/project-files/browserengine-shots/round60-scroll-anchoring.png (the
  "before" panel is the same page with `overflow-anchor: none`, which is what every page
  did before this round).
- Left: scrollable boxes inside the page (`overflow: auto` divs) are not anchored yet.

## Round 61: editing in text fields (Cut, Copy, Paste, Select all, keyboard selection) (Jan 1)
- **Missing:** a long press on a text field did nothing (`onLongPress` returned for
  inputs); the keyboard connection had no `setSelection`, `getSelectedText` or
  `performContextMenuAction`, so the space-bar cursor swipe, the keyboard's Select all
  and its Cut/Copy/Paste did nothing; the engine's `set_selection` had no caller and left
  the caret behind; backspace ignored a selection (after Select all it removed one
  letter).
- Engine: `field_long_press` (focuses the field with the caret under the finger, selects
  the word there; not in password fields), `field_menu` JSON (`box` in screen px,
  `selected`, `copy`), `field_selection`, `field_select_all`, `field_selected_text` and
  `field_cut` (never from a password field), `field_paste` (`insertFromPaste`; a line
  break is a space in one-line fields), `delete_field_selection` used by cut
  (`deleteByCut`) and by backspace. The tap's caret-from-point code became
  `field_index_at`, shared. `set_selection` puts the caret at the range's end.
- JNI: `nativeFieldLongPress`, `nativeFieldMenu`, `nativeFieldSelectAll`,
  `nativeFieldSelectedText`, `nativeFieldCut`, `nativeFieldPaste`,
  `nativeFieldSetSelection`, `nativeFieldSelectionRange`.
- Kotlin: new `engine/FieldEditMenu.kt` (floating toolbar; Paste only with something on
  the clipboard, Cut and Copy only with a selection in a non-password field);
  `NirvanaView` long press on a field shows it and the keyboard; a tap or scroll hides it;
  the input connection converts the keyboard's UTF-16 offsets to characters.
- Tests: `field_edit_menu_test.rs` (2). Suite 4145 pass, 1 known; Kotlin CI and aarch64
  clippy pass.
- Screenshot: /mnt/project-files/browserengine-shots/round61-field-edit-menu.png (the
  toolbar is drawn by Android; the picture marks where it shows).
- Left: no drag handles inside a field (the keyboard's cursor keys and space-bar swipe
  move the selection); read-only fields cannot be selected for copying yet.

## Round 62: long text in a text box stays in view; textarea taps land on the right line (Jan 1)
- **Missing:** a one-line field painted its text from the box's left edge with no
  sideways scroll, so typing past the box's width hid what was typed and the caret (it
  went off the right edge). A tap in a textarea used only the finger's x, so a tap on any
  line put the caret on the first line.
- Builder: `FormState::field_scroll_x` shifts the focused one-line field's text,
  selection and caret; `keep_caret_in_view` (pure) keeps the scroll while the caret is
  visible and moves it just enough otherwise, never past the start or the text's end.
  `wrap_textarea_text` is now public for hit testing.
- Engine: `update_field_scroll` remembers the focused field's scroll each frame
  (`field_scroll`, reset when focus moves); `field_index_at(node, x, y)` measures the
  painted text (bullets for passwords, letter spacing) with the scroll added, and in a
  textarea picks the wrapped line under the finger (with the textarea's own scroll) and
  keeps a tap past a wrapped line's end on that line. `focused_field_scroll` for tests.
- Tests: `field_scroll_test.rs` (2). Suite 4147 pass, 1 known; clippy clean.
- Screenshot: /mnt/project-files/browserengine-shots/round62-long-text-in-box.png.
- Left: no drag-to-scroll inside a field; `text-align: right/center` inputs still paint
  from the left.

## Round 63: pages open through a proxy; `data:` URLs in fetch and XHR (Jan 1)
- **Missing:** the engine's HTTP client ignored every proxy. On a network that reaches
  the web only through one (Android's Wi-Fi proxy setting, or `HTTPS_PROXY` in a desktop
  shell such as this sandbox) each page failed with "dns: … failed to lookup". So no
  engine test here could open a live site.
- `nirvana_net::proxy` (new): `ProxyConfig`, `set_proxy` (the app's setting, overriding
  the environment; `None` = direct), `proxy_for(host)` (else `HTTPS_PROXY` with
  `NO_PROXY`: names, `.suffix`, `*.suffix`, CIDR ranges, `*`), `parse_proxy_url`
  (`user:pass@` becomes `Proxy-Authorization: Basic`), `connect_tunnel` (`CONNECT
  host:port`; the proxy resolves the name; a refusal is a connect error naming its
  status). `Client::connect` tunnels through it, with TLS to the site inside the tunnel.
  `tls`: a PEM bundle in `SSL_CERT_FILE` is added to the WebPKI roots (never replaces
  them; Android sets no such variable for an app).
- App: `NirvanaEngine.applySystemProxy()` reads Android's `https.proxyHost`/port and
  `http.nonProxyHosts` (the system keeps them current with the Wi-Fi proxy), at startup
  and before each navigation; JNI `nativeSetProxy`; `engine::android_proxy` maps them.
- **Fake:** `fetch('data:…')` and XHR on `data:` URLs threw "unsupported URL scheme"
  (sites use `fetch(dataUrl).then(r => r.blob())` for pictures, fonts and inline wasm).
  Host function `__nirvanaDataUrl` answers with the URL's bytes and MIME type; any
  method but GET is a network error, as the Fetch standard says.
- Tests: `proxy_tunnel_test.rs` (tunnel, auth header, refusal, bypass, direct),
  `proxy.rs` unit tests (URL and NO_PROXY parsing), `android_proxy_test.rs`,
  `fetch_data_url_test.rs` (2). Suite 4156 pass, 1 known; Kotlin CI and aarch64 clippy
  pass.
- Live check through the sandbox proxy (Jan 1): en.m.wikipedia.org, github.com and
  m.youtube.com render; google.com answered its "unusual traffic" page to the proxy's
  address; amazon.in's first answer is its AWS WAF check, whose script comes from a
  host this sandbox does not allow. GitHub logs `u.l is not a function` in a custom
  element's connectedCallback and a script watchdog stop: next round.
- Screenshot: /mnt/project-files/browserengine-shots/round63-live-sites-through-proxy.png.
- For other threads: `cargo run -p nirvana_android --example js_errors_probe -- <out>
  <url>` now opens live sites from this sandbox (only hosts the network settings allow).
- Left: WebSocket connections (`ws.rs`) do not use the proxy yet; PAC files are not read.

## Round 64: big module apps load all their chunks (Jan 1)
- **Forced-in limit:** `module_loader::MAX_MODULES_PER_PAGE` was 96. Past it every
  `import()` failed with "Module load limit reached for this document"; GitHub's Issues
  and Pull requests pages load over 130 module chunks, so live in this sandbox
  (release build, Jan 1) `rust-lang/rust/issues` logged six "Loading chunk … failed
  after 3 retries" and the parts of the page those chunks run (the tab overflow menu,
  filter menus) stayed dead. Now 4096, only as a guard against a page importing
  endlessly many new URLs; each URL is still fetched once and the heap limit bounds the
  rest. Live re-check: no chunk failures on either page.
- Test: `many_modules_test.rs` (300 dynamic imports; fails at chunk 96 on the old cap).
  Suite 4162 pass, 1 known; clippy clean.
- Screenshot: /mnt/project-files/browserengine-shots/round64-github-module-chunks.png.
- Probe: `js_errors_probe` takes `NIRVANA_PROBE_CHARS` (default 200) to print longer
  errors with their stacks.
- Also looked at (no change): GitHub's `ghcc-consent` element logging `u.l is not a
  function` appears only in the debug build (script time limits are hit 10-30x sooner
  there); with all of GitHub's real modules loaded as classic scripts it works, and the
  release build does not log it. Still open for the JS/GitHub threads: `Cannot read
  properties of null (reading 'classList')` at core-….js 3:26747 on every GitHub page,
  and "script terminated: it ran too long" on Issues pages in release.

## Round 65: a page keeps its network for a long session (Jan 1)
- **Forced-in limit:** `net::MAX_REQUESTS_PER_PAGE` let a page start 400 `fetch`/XHR
  requests in its whole life; the 401st and every later one failed with "request limit
  reached". YouTube's endless feed (each scroll, plus its stats and logging calls), a
  chat or a dashboard that polls passes that within minutes of use, and then stops
  loading anything new. Browsers set no total.
- Now `MAX_REQUESTS_PER_MINUTE` (1200 started in any 60 seconds): a guard against a
  script that fires requests in a tight loop, never reached by a page in use.
  `NetBridge::may_start_request` keeps the start times of the last minute;
  `MAX_IN_FLIGHT` (12 at once) is unchanged.
- Tests: `long_session_requests_test.rs` (450 requests in one page all succeed; a burst
  of 1200 in a minute is refused, and allowed again a minute later). Suite 4175 pass,
  1 known; clippy clean.
- No screenshot: the fix shows only after a page has been used for a while.

## Round 66: chat and live pages keep their connections (Jan 1)
- **Forced-in limit:** `MAX_WS_PER_PAGE` and `MAX_SSE_PER_PAGE` (16 each) counted every
  WebSocket or EventSource a page ever opened, so the 17th reconnect failed and a chat,
  live score or socket.io page went quiet for good after a few network drops. Now they
  count sockets and streams open at once (the bridges' `live` maps); a closed one frees
  its place.
- **Missing:** `ws::dial` (used by WebSocket and EventSource) connected directly, so on a
  proxied network (round 63) both failed while page loads worked. It now tunnels through
  `proxy::proxy_for`, as `Client::connect` does.
- Tests: `ws_reconnect_test.rs` (24 reconnects in a row all open; 20 at once still refuse
  the 4 past the limit), `proxy_tunnel_test.rs` (a WebSocket through the tunnel).
  Suite 4181 pass, 1 known; clippy clean.
- No screenshot: the change shows after a page reconnects many times, or on a proxy.

## Round 67: Wikipedia's search box takes typing (Jan 1)
- Checked live (release build) on en.m.wikipedia.org: tapping the search icon opened the
  overlay, but the keyboard went nowhere and no suggestions were asked for.
- **Fake answer:** `Object.prototype.toString` gave `[object Object]` for every DOM
  object, because no interface prototype had its `Symbol.toStringTag`. Vue's `reactive()`
  wraps anything that reads that way in a Proxy, so the Codex dialog's element ref was a
  Proxy that `!==` the element, and its "hide everything around me" walk set `inert` on
  its own backdrop and the teleport target, input included. A new prelude
  (`INTERFACE_TAGS_PRELUDE` in `dom/extras.rs`, run last) tags every interface that
  inherits from EventTarget or Event plus NodeList, DOMTokenList, Range and the like:
  `String(div)` is now `[object HTMLDivElement]`, as in browsers.
- **Missing:** the `outerHTML` setter did not exist (assigning it did nothing). It now
  parses in the parent's context and replaces the element; a detached element is left
  alone and a document child throws `NoModificationAllowedError`.
- **Wrong:** a node at the top of a DocumentFragment or a shadow root reported a
  `parentElement` (the fragment, or the host). Both now give null.
- **Wrong:** a tap that a page's own handler answers by focusing another field (a fake
  search box that opens the real one) blurred that field straight after.
  `handle_click` now keeps focus a script moved during the tap (`adopt_script_focus`).
- Live after: the overlay's input has focus, "delhi" is in it, and the title search is
  sent. From this sandbox Wikimedia answers that API with 429 (rate limit for the
  shared address, same for curl), so the list shows "Loading search suggestions".
- Probes kept: `examples/tap_type_probe.rs` (tap, type, count a selector) and
  `examples/scroll_feed_probe.rs` (scroll a feed, count items).
- Tests: `dom_identity_test.rs` (3), `script_focus_on_tap_test.rs` (2). Suite 4186 pass,
  1 known; clippy clean.

## Round 68: Google search opens Google's results (Jan 1)
- Aryan's phone (4G, no proxy): searching "hello" with Google showed the app's own
  "Google could not complete this search: all 3 resolution steps failed" page.
- **Forced-in rule:** `isSearchWallOrEmpty` called any google.com page with under 550
  characters of text a wall, but the app reads at most 512 (`getPageTextSnippet(512)`),
  so every Google page, results included, was thrown away and replaced by the app's own
  fetch. Now only a page with under 40 characters counts as empty.
- **Fake fallback:** that fetch (`nirvana_net::search_engine`, chain GoogleDirect,
  GoogleMobileHtml, StartpageSyndicated) runs no JavaScript, and Google has answered
  non-JS clients with its script check since 2025, so all 3 steps fail on every network.
  When it fails and the engine did load a page, `performSearch` now keeps the engine's page.
- **Too short a wait:** the app gave a page 4 x 40 ms of timers before judging it. The
  engine passes Google's check (checked live: its script sets `SG_SS` and moves on with
  `location.replace` to `&sei=`), but on a slow phone the check can take longer. While
  the page still reads as a check, timers now keep running up to 3 s
  (`SEARCH_CHECK_WAIT_MS`), up to 3 hops.
- **Wrong text:** `page_text_snippet` read hidden text too. Google's check keeps "If
  you're having trouble accessing Google Search" in a `display:none` div, which matched
  the wall words. Elements with `hidden` or inline `display:none` / `visibility:hidden`
  are now skipped (`is_hidden_element`).
- Not checked: Google's results page itself. From this sandbox Google answers the
  `&sei=` request with its "unusual traffic" page (the sandbox's address), so the phone
  is the real test. Round 63's proxy code connects directly when Android has no proxy.
- Tests: `search_check_flow_test.rs` (2; the hidden-text one fails on the old code),
  `BrowserModelsTest.aRealGoogleResultsPageIsNotTakenForAWall`. Probe:
  `examples/search_nav_probe.rs`. Suite 4191 pass, 1 known; clippy, Android CI clean.

## Round 69: animation and transition events say what happened (Jan 1)
- **Fake events:** the engine sent `transitionend`, `animationstart` and the rest as bare
  `Event`s: no `propertyName` / `animationName`, no `elapsedTime`, no `pseudoElement`,
  and not `instanceof TransitionEvent` / `AnimationEvent`. The style engine had all of it
  (`AnimationEvent { name, elapsed_s }`) and the dispatch dropped it. Menus, drawers and
  carousels that wait for `e.propertyName === 'transform'` never finished.
  `JsRuntime::dispatch_css_animation_event` now carries the fields (bubbles, not
  cancelable), and `__nirvanaAdoptEvent` gives the right interface.
- **Missing events:** `transitionstart` went out when a transition was created, even with
  a delay, and `transitionrun` and `transitioncancel` never fired. Now `transitionrun`
  fires on creation, `transitionstart` when the delay ends (`TransitionRecord.started`),
  and `transitioncancel` when a running transition is replaced, its property stops
  transitioning, or the element stops transitioning (`cancel_event`).
- **Missing values:** `getComputedStyle` had no `transition-*` or `animation-*`
  (duration read "0s" whatever the CSS said). `web_animations::timing_css` now writes
  them from the computed lists (`0.15s`, `cubic-bezier(...)`, `infinite`, longhands and
  both shorthands).
- Tests: `css_animation_events_test.rs` (4; all fail on the old code). Suite 4197 pass,
  1 known; clippy clean.

## Round 70 (unfinished, on branch wip/deadcode-round-70): service worker scope basics
- Stopped Jan 1 on Aryan's word. Live: Amazon's service worker fails to start
  ("a.setTimeout is not a function"). The `ServiceWorkerGlobalScope` (`nirvana_sw`) had no
  timers and no `importScripts` (its doc comment said it had), and none of the web APIs a
  Dedicated Worker gets (`URL`, `TextEncoder`, `atob`, `crypto`, ...).
- On the branch, builds, not yet tested: `SwRealm::boot_with(.., scope_init)`;
  `ServiceWorkerManager::set_scope_init`, set by `nirvana_js::sw::SwHostState::new` to
  `workers::worker_scope_init()`; `setTimeout` / `setInterval` / `clear*` on a per-turn
  clock run by `SwRealm::settle` (timers due within 1 s of the turn run, the rest are
  dropped with the realm); `importScripts` through the SW fetcher; `WorkerGlobalScope` /
  `ServiceWorkerGlobalScope` so `self instanceof ServiceWorkerGlobalScope` holds.
- Still to do: a test in `nirvana_sw/tests` (boot a script that uses each API; an
  `importScripts` through a custom fetcher; timer order and `clearTimeout`), re-check
  which globals are still missing (`navigator`, `Event`), full suite, clippy, then merge.
