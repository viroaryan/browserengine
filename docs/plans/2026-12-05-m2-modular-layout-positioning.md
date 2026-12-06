# Milestone 2 — Modular Layout, CSS Grid, Positioning & Sticky Layers Plan

**Goal:** Decompose the monolithic 1,707-line `block.rs` into spec-aligned layout modules (`length.rs`, `position.rs`, `inline.rs`, `table.rs`, `grid.rs`, `flex.rs`, `block.rs`), implement a real CSS Grid track solver (`fr`/`px`/`%`/`minmax`/`auto-fit`/`span`), fix 2-pass `position: absolute` containing blocks with `inset` stretching, and add real scroll-pinned `position: sticky` layers in `nirvana_gfx`.

**Spec:** `docs/architecture/production-scale-spec.md`

## Tasks
1. **CSS & Style Extensions (`nirvana_css`, `nirvana_style`):**
   - Parse full `grid-template-columns` tracks (`px`, `%`, `fr`, `auto`, `minmax()`, `repeat(N, ...)`, `repeat(auto-fit/auto-fill, minmax(...))`), `grid-column: span N`, `row-gap` & `column-gap`, `order`, `align-self`, `justify-content: space-around/space-evenly`, `flex-direction: row-reverse/column-reverse`.
2. **Modularize `crates/nirvana_layout/src/`:**
   - Create `length.rs`, `position.rs`, `inline.rs`, `table.rs`, `grid.rs`, `flex.rs`, slim `block.rs` orchestrator.
   - 2-pass `position: absolute` layout: lay out in-flow children first, compute parent's final `padding_box()`, then resolve absolute children (`top`/`right`/`bottom`/`left` + `inset` stretching) against that exact containing block.
3. **Scroll-Pinned `position: sticky` (`nirvana_gfx`):**
   - Add `DisplayCommand::StickyBegin { natural_y, sticky_top, max_y }` / `StickyEnd` in `display_list.rs`, emit in `builder.rs`, apply scroll-clamped offset in `canvas.rs`.
4. **Tests & Verification:**
   - Add `crates/nirvana_layout/tests/m2_grid_position_test.rs` & `crates/nirvana_gfx/tests/m2_sticky_test.rs`.
   - Run `cargo test --workspace --no-fail-fast`, cross-compile ARM64 `libnirvana_engine.so`, rebuild APK.
