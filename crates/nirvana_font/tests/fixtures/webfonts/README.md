Small subsets of real web fonts, made with `pyftsubset` (fonttools) for the tests in
`tests/webfont_subsets_test.rs`:

- `material_icons_home.woff2`: Google's Material Icons (Apache License 2.0), only the
  glyphs of `home` and its ligature (the house icon).
- `lobster_latin_subset.woff2`, `lobster_cyrillic_subset.woff2`: Lobster by Pablo
  Impallari (SIL Open Font License 1.1), two of the `unicode-range` files Google Fonts
  serves, cut down to the characters of "Hello a" and "Привет".
