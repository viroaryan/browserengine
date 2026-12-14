# Roadmap to 600k LOC: 40 weak points, 10 phases

Baseline on 2026-12-14: **448,893 code lines** (`python tools/loc.py`; this script is the only
count used). Target: **600,000**. Gap: 151,107, so each phase adds about **15,000** lines.

## Rules for every line

1. Only code the app or a test runs. No dead modules, copies, generated filler or comment padding.
2. A feature is done when it is wired into the engine or app, and a test fails without it.
3. Third-party test data (test262, WPT, html5lib) is not committed as our code and is not counted.
4. Work lands in slices of about 1-3k lines: build, test, commit. A stop at any moment loses at
   most the slice in progress; it is finished if it is close to green, else discarded.
5. Push when the owner asks, and at the end of every phase.
6. A phase ends with: its tests green, the workspace tests green, the number below updated.
7. After phases 3, 6 and 9: brutal testing (fuzzing, stress pages, conformance reruns, phone run,
   panic/hang hunt). Phase 10 ends with the full pass from every angle.

## Weak points

M = measured, C = found in the code, S = suspected (to be measured in its phase).

| # | Weak point | Evidence | Phase |
|---|------------|----------|-------|
| 1 | 23k lines in 18 modules that no production file uses (QUIC/H3, web security, cosmetic filters, cubemaps, push sync, Indic shaping, multicol, subgrid, anchor, container queries, color4, TTC, WebP animation, CLDR data, GC stress) | C | wired in 2-9 |
| 2 | test262 language pass rate: last published 96.6 %, needs a fresh run | M (old) | 1 |
| 3 | test262 built-ins pass rate: last published 99.0 %, needs a fresh run | M (old) | 1 |
| 4 | test262 multi-realm and agent tests need a `$262` host object in the runner | C | 1 |
| 5 | test262 module, async and intl402 groups have no recorded score | C | 1 |
| 6 | `es_conformance.rs` (6.7k lines) is not called by any other production file | C | 1 |
| 7 | No tracked test262 baseline; runs are manual and take long | C | 1 |
| 8 | `vm.rs` is 11.7k lines: hard to test and change | C | 1 |
| 9 | HTML parser is not tested against the html5lib tree-construction suite | S | 2 |
| 10 | Encodings other than UTF-8 and Latin-1 pages | S | 2 |
| 11 | No WPT reftest score tracked for CSS | C | 3 |
| 12 | Container queries, color level 4 written but not used by the cascade | C | 3 |
| 13 | Cascade speed: style 250+ ms on Wikipedia | M | 3, 7 |
| 14 | Text overlap in NDTV article cards | M | 4 |
| 15 | Multicol, subgrid, anchor positioning written but not used by layout | C | 4 |
| 16 | Layout 800 ms on Hindi Wikipedia, 1.5 s on NDTV desktop | M | 4, 7 |
| 17 | Indic shaping module unused | C | 4 |
| 18 | Page scripts hold the engine lock for up to 8.8 s (Flipkart) | M | 7 |
| 19 | priti12 much slower than production engines on real sites | M | 7 |
| 20 | No HTML streaming: the whole document downloads before parsing | C | 6 |
| 21 | No persistent HTTP cache with revalidation | S | 6 |
| 22 | HTTP/3 module unused | C | 6 |
| 23 | No preload scanner for early fetches | C | 6 |
| 24 | Some stylesheet waves take 3 s on one slow request | M | 6 |
| 25 | `web_security.rs` (cookie partitioning, origin rules) unused | C | 9 |
| 26 | Cosmetic ad-hiding rules unused; grey ad boxes remain (BBC) | M | 9 |
| 27 | Storage quota and eviction behaviour unverified | S | 9 |
| 28 | Many `unwrap()` calls in IPC, devtools and a11y production paths | C | 9 |
| 29 | Fuzzing covers only a few parsers | C | 3, 6, 9 |
| 30 | WebGL cube maps unused; WebGL conformance untested | C | 8 |
| 31 | Animated WebP module unused | C | 8 |
| 32 | Canvas 2D conic paths unused | C | 8 |
| 33 | Media: playback correctness on real sites untested | S | 8 |
| 34 | Dark mode behaves differently between two loads of the same page | M | 8 |
| 35 | Common DOM/Web APIs missing on real sites (to be collected from console errors) | S | 5 |
| 36 | No automatic site-compatibility run over top sites with saved results | C | 5 |
| 37 | Page push sync / background APIs unwired | C | 5 |
| 38 | Phone UI: find in page, downloads, zoom, tab restore gaps | S | 10 |
| 39 | Crash and ANR reporting on device is only a log file | C | 10 |
| 40 | CI runs no conformance or fuzz job | C | 10 |

## Phases

| Phase | Single target | Verified by | LOC goal (total) |
|-------|---------------|-------------|------------------|
| 1 | JavaScript conformance (priti12) | test262 pass counts, before and after | 464,000 |
| 2 | HTML parsing and encodings | html5lib-tests pass counts | 479,000 |
| 3 | CSS: cascade, selectors, values | WPT css reftests; then **brutal test 1** | 494,000 |
| 4 | Layout and text | WPT reftests, stress pages, phone screenshots | 509,000 |
| 5 | DOM and Web APIs | WPT dom testharness, top-site console errors | 525,000 |
| 6 | Networking and loading | loopback server tests, phone load times; then **brutal test 2** | 540,000 |
| 7 | Speed: scripts in slices, incremental style/layout | phone timings, benchmarks | 555,000 |
| 8 | Graphics, canvas, WebGL, media | pixel tests | 570,000 |
| 9 | Security, storage, robustness | attack-page tests, fuzzing; then **brutal test 3** | 585,000 |
| 10 | Android app features and release hardening | full pass from every angle | 600,000+ |

## Progress

| Date | Phase | LOC | Notes |
|------|-------|-----|-------|
| 2026-12-14 | baseline | 448,893 | |
| 2026-12-14 | 1 (in progress) | 449,123 | test262 language 96.6 % to 97.2 %; built-ins 99.0 % |
