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

## Backlog (not live today)
Wire (no live equivalent, matters for real pages):
- Tables: border-collapse conflict resolution, caption-side
  (`nirvana_layout/grid_subgrid_tables.rs` table half, `fragmentation.rs`).
- CSS multi-column (`nirvana_layout/multicol.rs`; style has no column-* properties).
- Hyphenation / CJK-Thai word breaking (`nirvana_font/intl_shaping_bidi.rs`, check first).
- JS fakes: form POST submit, constraint validation (`nirvana_html/forms_custom_elements.rs`),
  input selection API, canvas get/putImageData + toDataURL, EventSource
  (`nirvana_net/web_security.rs` SSE parser), popovers / dialog top layer
  (`nirvana_style/top_layer_ui.rs`), form.reset, execCommand
  (`nirvana_dom/rich_edit_selection.rs`), pointer capture, visualViewport,
  ElementInternals, text tracks, window.open/confirm/prompt, Selection.modify,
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
