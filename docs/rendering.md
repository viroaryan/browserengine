# Rendering fidelity reference

What the engine implements today, and the pixel tests that pin each behaviour
(`crates/nirvana_android/tests/render_fidelity_test.rs`).

## Colour

- Hex, `rgb()/rgba()` (legacy comma and modern space syntax with `/ alpha`), `hsl()/hsla()`,
  `hwb()`, `lab()/lch()`, `oklab()/oklch()`, `color()` and all 148 CSS named colours.
- `currentColor`, `transparent`, element `opacity` (folds into painted alpha).
- Viewport canvas starts opaque: the root element background propagates, otherwise white.

## Typography

- `font-family` lists resolve against locally installed faces (`/system/fonts` on Android,
  the platform font directory elsewhere, `NIRVANA_FONT_DIRS` to override).
- Weight/style matching picks the closest face; missing bold/italic faces are synthesised
  (horizontal smear / shear) instead of silently rendering regular.
- Per-glyph fallback chain keeps text visible when the chosen face lacks a codepoint.
- `letter-spacing`, `word-spacing`, `line-height`, `text-transform`, `white-space`
  (`normal`/`nowrap`/`pre`/`pre-wrap`/`pre-line`), `text-decoration: underline`.

## Boxes, backgrounds, content

- Background colours, `linear-gradient()` / `radial-gradient()`, `background-image: url()`
  (fetched, decoded, cover-fit), `box-shadow` (alpha-decayed layer approximation).
- `border-radius`, borders, `overflow: hidden|clip|auto|scroll` clipping.
- `::before` / `::after` with `content: "text"` and `content: attr(name)`.
- `list-style` markers: bullets for `<ul>`, incrementing `N.` for `<ol>` (`start` respected).
- `position: fixed` paints in an unscrolled region, so bars stay anchored while scrolling;
  positioned boxes paint above in-flow siblings.

## Known limits

- No `@font-face` web fonts (WOFF2 transform not decoded), no SVG element rendering yet.
- Grid is a column-track approximation; no `float`, no table `border-collapse`.
- Blur radii for `box-shadow`, gradients and background images are approximations.

## Verifying

```bash
cargo test -p nirvana_android --test render_fidelity_test
cargo run -p nirvana_android --release --example render_probe -- https://news.ycombinator.com out/
cargo test -p nirvana_android --test top_100_sites_test --release -- --ignored
```
