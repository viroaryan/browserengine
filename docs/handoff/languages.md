# Languages in the engine

Aryan's rule (31 Dec 2026): don't switch the whole engine to another language. Use each
language where it measurably makes the engine better, and skip anything that adds
complexity with no measured gain.

## Decisions

| Option | Decision | Why |
|---|---|---|
| Rust | Stays the core | Whole engine (~900k lines) is Rust, `unsafe_code = "forbid"` workspace-wide, Android via JNI works. |
| Blood (Anomaly, the OpenCode team, announced 22 Dec 2026) | Not now; look again at 1.0 | Pre-alpha 0.0.2x with breaking changes every release; README lists macOS arm64, Linux x86-64/arm64 and experimental Windows, no Android target; ownership checker "still accepts some unsafe programs"; unaudited crypto/TLS; no documented way to call it from Rust. Speed is not ahead of Rust: in an independent test ripgrep beat Blood's `bgrep` 1.5-1.9x on small inputs (Blood won 2x on a 472 MB file). |
| Our own general-purpose language | No | Years of compiler, debugger and tooling work for no gain over Rust. |
| Small declarative tables inside Rust (`macro_rules!`) | Yes, where data is repeated by hand | No new tool or build step, checked by the Rust compiler. Round 1 below. |
| Kotlin | Already used for Android UI | Keep it to UI/platform glue. |
| WGSL / SPIR-V | Already used (`nirvana_shader`) | GPU code. |
| Machine code | Already used (`priti12::jit` x64 + arm64) | JS JIT. |
| NEON SIMD on arm64 | Candidate, round 2 | NEON is baseline on Android arm64, so `core::arch::aarch64` intrinsics can be used without `unsafe` on new Rust. Only where a profile shows a hot loop. |

## Round 1: one table for CSS-wide keywords (branch `lang/round-1-property-table`)

**Problem.** `initial`, `inherit`, `unset` and `revert` were handled by a hand-written
`match` in `nirvana_style::properties::apply_css_wide_keyword`. Any property without a
case fell into a no-op, so the keyword was silently ignored and an earlier rule's value
stayed. 22 properties were affected, including `flex-direction`, `align-items`,
`justify-content`, `order`, `filter`, `clip-path`, `aspect-ratio`, `grid-column-start`,
`isolation`, `container-type`, `will-change`, `fill` and `stroke`.
Separately, `is_inherited_property` was its own list that disagreed with the CSSOM
property database (`nirvana_css::cssom::properties::LONGHANDS`), e.g. `fill`/`stroke`
were treated as not inherited, so `unset` reset them instead of inheriting.
`aspect-ratio: auto|initial|inherit` was dropped by the parser.

**Fix.**
- `css_wide_fields!` table in `properties.rs`: property name → the `ComputedValues`
  fields it owns. The macro generates the copy code and `CSS_WIDE_TABLE_PROPERTIES`.
- `is_inherited_property` asks the CSSOM database first (one source of truth), the old
  list only covers aliases/shorthands/internal names.
- `apply_css_wide_keyword` no longer allocates a lowercase copy of every keyword value.
- Parser keeps `aspect-ratio` keywords; style handles `auto`.
- Test: `crates/nirvana_style/tests/css_wide_keyword_test.rs` (initial/inherit for 24
  properties, unset on fill/stroke, table names are real, inherited flags).

**Numbers.** Style benchmark (synthetic page, ~4,800 elements, 1,200 rules,
callgrind instructions for 16 style passes): 4,718M → 4,570M (−3.1%);
`apply_css_wide_keyword` 272M → 118M (−57%).

## Round 2: mimalloc (C) as the allocator, opt-in (branch `lang/round-2-mimalloc`)

malloc/free were ~25% of style-pass instructions. Feature `mimalloc` on
`nirvana_android` installs Microsoft's mimalloc as the global allocator.
Measured on x86-64 Linux against glibc malloc (Android uses Scudo, usually slower, so
the phone gain should be at least this):

| Benchmark | System malloc | mimalloc | Change |
|---|---|---|---|
| `nirvana_android --example load_bench` (load + render + teardown, mean of 10) | ~107 ms | ~84 ms | ~22% faster |
| `nirvana_style --example style_bench` (mean) | ~8.0 ms | ~7.1 ms | ~11% faster |
| `priti12::Vm::new` + drop (best of 30) | 0.81 ms | 0.57 ms | 30% faster |
| `bench/js` 22 scripts total | 1,765 ms | 1,736 ms | 1.6% faster |
| 20 scroll frames (performance_bench_test) | 49.5 ms | 49.2 ms | no change |

mimalloc's `secure` mode (guard pages, randomisation) loses the whole gain here
(VM start 0.78 ms), so the feature uses the normal mode. Since 31 Dec CI builds and links
the aarch64 Android library with `--features mimalloc` using the runner's NDK (green on
main), so the feature compiles for the phone; running it on a phone is still untested. **Off by default** because
on Android it replaces Bionic's hardened Scudo allocator (a security trade-off for a
browser) and it has not been built with the NDK yet (no NDK in the cloud workspace).
`nirvana_android` tests pass with it on (769 pass, 1 known font failure).

## Round 3: NEON / SIMD, profiled first (no code change)

Callgrind on `load_bench` (one page) and on `performance_bench_test`
`test_horizontal_flex_carousel_and_fixed_header_clearance` (load + 20 scroll frames):

| Hot spot | Share of instructions | Kind of fix | Owner |
|---|---|---|---|
| malloc/free | ~20% of a page load | allocator (round 2, opt-in) | languages |
| `priti12` regex compile from the `nirvana_js` preludes, almost all in `CharSet::close_over_case` (scans the whole case-fold table for each literal char of an `/i` regex) | 6.3% of a page load, 7.7% of the scroll test | algorithm: binary-search the sorted fold table, or cache prelude regexes across VMs | JS engine |
| `Radii::inside_distance` per pixel (rounded borders/clips, via `rounded_rect_coverage_radii`) | 18.8% of the scroll test, +2.8% `max_radius` | span-based coverage per row (only corner pixels need the curve), then batch the curve maths 8 lanes at a time so LLVM emits NEON/SSE | rendering |
| fontdue glyph outlines on first paint | ~4.5% | glyph cache | rendering |

No plain pixel loop (fills, blends) shows up above ~3%, so hand-written NEON
intrinsics would add arm64-only code for no measured gain right now. The rounded-corner
coverage is the one SIMD candidate, and it needs the per-row algorithm change first.
A faster `Radii::contains` was tried and reverted: correct (checked on 100k+ points
against `inside_distance`), but no measured change, since the hot calls need the
coverage distance, not the yes/no test.

## Round 4: compiler settings for the Android library (measured, no change yet)

`nirvana_android` cdylib built for x86-64 Linux release (`cargo build --release -p
nirvana_android --lib --example load_bench`, 4 cores), `load_bench` mean of 3x10 runs:

| Profile | `.so` size | gzip | Page load | Clean build |
|---|---|---|---|---|
| current release (no settings) | 45.5 MB | 16.7 MB | ~95 ms | 165 s |
| + `strip = "symbols"` | 38.6 MB | 15.7 MB | ~95 ms | 163 s |
| + `lto = "thin"` | 38.6 MB | 15.7 MB | ~95 ms | 215 s |
| + `lto = "fat"`, `codegen-units = 1` | 36.1 MB | 14.9 MB | ~95 ms | 306 s |

LTO gives no measured speed gain here, only size. Android Gradle normally strips `.so`
symbols when packaging, so the strip row is mostly already in the APK; fat LTO is the
real extra (-6.5% code, -0.8 MB compressed). `panic = "abort"` is not an option: the JNI
layer relies on `catch_unwind`. **Added (round 6):** `[profile.dist]` in `Cargo.toml` (fat LTO, one codegen unit,
strip), used only by `PROFILE=dist scripts/build_android.sh` or
`scripts/build_android.ps1 -Profile dist`; daily `--release` builds are unchanged.
Checked here: `cargo build --profile dist -p nirvana_android` builds and passes the
load benchmark. **Still needs Aryan's check:** the first `cargo ndk` + Android Studio
build with `dist` (no NDK in the cloud workspace).

**Bigger size lever (JS engine area):** the top 12 read-only blobs in the `.so` are
7.1 MB, mostly `priti12::intl` CLDR text (`datetime_data.rs` 2.9 MB, `locale_data.rs`
1.9 MB, collation, word-break dictionaries) stored uncompressed. xz shrinks them to
1.25 MB (deflate 2.0 MB). Compressing them at build time and decoding each table on
first `Intl` use would cut ~5-6 MB from the installed library.

## Round 7: rebuild speed while coding (measured, no repo change)

Rebuild of `nirvana_android` (lib + `load_bench`, release) after a one-line code change
in `nirvana_style/src/compute.rs`, 4 cores:

| Setting | Rebuild | Page load (`load_bench`) | Style pass |
|---|---|---|---|
| default (`CARGO_INCREMENTAL` off for release) | 52-54 s | ~104 ms | ~7.6 ms |
| `CARGO_INCREMENTAL=1` | 6.6-7.1 s | ~107 ms (~3% slower) | ~7.9 ms (~4% slower) |
| `CARGO_INCREMENTAL=1` + `-C link-arg=-fuse-ld=lld` | 6.8 s | same | same |

Incremental release builds are ~7.5x faster to rebuild for a small runtime cost, so
they suit day-to-day work and test runs, not the shipped library. `Cargo.toml` stays as
it is (Aryan's `--release` and `dist` builds keep full optimisation); set
`CARGO_INCREMENTAL=1` in the shell while iterating, and compare benchmark numbers only
between builds made the same way. The lld linker gave no measurable gain here.

## Round 8 (Jan 1): assembly for the AVIF decoder on phones

Image decoders, one 1920x1080 photo each, best of 5, release, this x86 box, against the
`image` crate (the usual Rust decoders):

| Format | engine | image crate |
|---|---|---|
| AVIF | 368 ms | (no AVIF) |
| JPEG baseline / progressive | 23 / 39 ms | 10 / 24 ms |
| PNG | 38 ms | 22 ms |
| WebP lossless / lossy | 42 / 85 ms | 33 / 87 ms |
| GIF | 22 ms | 21 ms |

AVIF is the outlier: a third of its instructions were `memset` inside rav1d's Rust
inverse transform (`itx::inv_txfm_add`, a zeroed scratch buffer per block), plus CDEF
and entropy decoding, all with no SIMD. rav1d carries dav1d's hand-written assembly
behind its `asm` feature, which the engine had off.

- x86-64 with the assembly: 368 -> 176 ms (instructions 8.9G -> 1.8G).
- ARM64 (the phone build): the published `sqzer-rav1d` 0.1.0 package could not build it
  at all, since its `exclude = ["*.h"]` left out `src/arm/asm-offsets.h`. The crate is now
  vendored in `third_party/sqzer-rav1d` with that header from upstream rav1d at the same
  commit, used through `[patch.crates-io]`; x86 and 32-bit ARM assembly removed
  (`third_party/README.md`). `nirvana_gfx` turns `asm` on for `target_arch = "aarch64"`
  only, so nothing needs nasm. It is assembled by the C toolchain `ring` already uses for
  Android (checked here: `cargo build -p nirvana_gfx --target aarch64-linux-android`).
- Same pixels: 14 AVIF files (the five test fixtures plus 4:2:0, 4:2:2, 4:4:4, 10-bit,
  grey, alpha, PIL-encoded and the 1080p photo) decode byte-identical on ARM64 with and
  without the assembly, and identical to x86 (ARM64 run in qemu-user).
- Link fix (Jan 1): the first try broke the release APK. The assembly addresses rav1d's
  tables (`#[no_mangle]` statics, exported from the `.so`) PC-relative, and lld refuses
  that for symbols that can be replaced from outside a shared library (`R_AARCH64_ADR_PREL_PG_HI21
  ... recompile with -fPIC`; PIC=1 does not help, ARM64's PIC `movrel` is the same
  `adrp`). `crates/nirvana_android/build.rs` now links the Android library with
  `-Wl,-Bsymbolic`, so its symbols bind inside it. Reproduced with an aarch64 shared
  library here, and the APK workflow passed on a branch before it went back on main.
- Speed on ARM64: 1,767 -> 1,260 ms in qemu, which emulates NEON slowly, so this
  understates a phone. Needs a check on a real phone.

AVIF colour conversion (same round): `decode_av01` converted every pixel in `f32`
through closures (bounds-checked sampling, bilinear chroma per pixel). The usual web
AVIF (8-bit, SDR, a YCbCr matrix, 4:2:0 / 4:2:2 / 4:4:4) now takes an integer path
(`yuv8_to_rgb`: 16.16 fixed point, separable bilinear chroma with the same centred
taps). HDR, 10/12-bit, identity/YCgCo and grey keep the float path. Tests: the taps
equal the float path's for every size 1 to 39; every sampled (Y, Cb, Cr) for BT.709,
BT.601 and BT.2020 in both ranges is within one level of the float formula; on the 15
files above at most one level differs (0 to 0.45% of channels).

A 1920x1080 4:2:0 AVIF photo (Pillow/libavif, quality 60, 515 KB), best of 5:

| Build | before | after |
|---|---|---|
| x86-64, no assembly | 152 ms | 59 ms |
| ARM64 in qemu (assembly + integer path vs neither) | 1,190 ms | 188 ms |

(The 1080p file in the first table was RGB-coded, identity matrix, so it keeps the float
path; real web AVIFs are 4:2:0 like this one.)

Next in this area: JPEG and PNG, about 2x slower than the `image` crate.

## Round 9 (Jan 1): PNG unzipping through fdeflate

Callgrind on a 1080p PNG: 85% of the decode was `nirvana_core::inflate` (the in-house
DEFLATE decoder), the rest filters and conversion. Inflate alone, best of 7, this box:

| Stream | in-house | miniz_oxide | zlib-rs | fdeflate |
|---|---|---|---|---|
| PNG pixel data, 6 MB out | 24.2 ms | 26.6 ms | 16.0 ms | 10.7 ms |
| zlib text (JS), 2 MB out | 4.4 ms | 4.5 ms | 2.2 ms | 2.5 ms |

`zlib_decompress_into` / `zlib_decompress` (PNG, WOFF tables, HTTP `Content-Encoding:
deflate`) now run through `fdeflate` 0.3 (safe Rust, `#![forbid(unsafe_code)]`, already
in the build through the `png` crate). Kept as before: the output cap, the partial output
of a cut stream (fed first as "more may follow", then as complete, so even a missing
trailer keeps all decoded data), the Adler-32 trailer ignored as browsers do.
`tests/zlib_fdeflate_test.rs`: miniz_oxide streams at levels 0-10 and sizes up to 1.5 MB
decode to the original and to the same bytes as the in-house inflater; cut streams give
a prefix of the data; the cap holds.

Raw DEFLATE (`inflate_into`: HTTP gzip) stays in-house: fdeflate 0.3 reads only
zlib-wrapped streams. zlib-rs would do raw streams about 2x faster on text; next
candidate for gzip pages.

Whole PNG decode (`decode_image`), best of 5: 1080p photo 38.8 -> 27.2 ms, optimised
1080p PNG 35.0 -> 20.2 ms, 400x300 thumbnail 2.2 -> 1.2 ms.

## Round 11 (Jan 1): JPEG through zune-jpeg

JPEG decode speed moved to this area from the page-load work (coordinator, Jan 1); its
round 11 (`upsample_2x_row`) stays in the engine's decoder. Callgrind on a 1080p photo:
colour conversion 37%, IDCT 35%, entropy decoding 23%, all scalar. The engine's decoder
did about 4x the work per core of `zune-jpeg` 0.5 (the decoder the `image` crate uses;
already in the build through `tiff`; SSE/AVX2 and NEON paths).

- `codec::jpeg::decode` now tries `decode_fast` (zune-jpeg, strict mode, RGBA out) for
  grayscale and YCbCr JPEGs, and falls back to the engine's decoder (`decode_own`) for
  CMYK / YCCK / Adobe RGB, anything zune-jpeg rejects (strict mode turns a cut or damaged
  stream into an error, so partial images keep the engine's behaviour; zune-jpeg would
  fill the rest half-transparent grey) and images over the pixel cap.
- The engine's decoder also gathers baseline coefficients and runs the IDCT on the thread
  pool afterwards (it did so only for progressive files).
- Pixels: on the 9 codec fixtures, 13 more (Pillow 4:4:4 / 4:2:2 / 4:2:0, baseline and
  progressive, grey, q30, q100, 33x17, ffmpeg) and the 118 benchmark-corpus JPEGs, the two
  decoders agree within 3 levels (mean under 0.15). `fast_path_tests` pins this on the
  fixtures (`JPEG_COMPARE_DIR` runs it on any folder).

| Best of 5 | before | after |
|---|---|---|
| 1080p baseline, x86-64 | 23 ms | 10 ms |
| 1080p progressive, x86-64 | 39 ms | 24.5 ms |
| 118 corpus JPEGs, x86-64 (sum) | 46 ms | 13.5 ms |
| 118 corpus JPEGs, ARM64 in qemu (sum) | 400 ms | 228 ms |

In qemu a single big photo is about even (the engine's decoder spreads conversion and
IDCT over cores, zune-jpeg uses one, and qemu emulates NEON slowly); on one core zune-jpeg
is 1.3x faster there too. A check on a real phone would settle big photos.

## Round 12 (Jan 1): WebP

Both WebP decoders stay the engine's own (safe Rust); the image crate's `image-webp`
is slower for lossy and about as fast for lossless on ARM. Callgrind, 1080p: lossy spent
46% in the boolean decoder reading one byte per 8 bits; lossless 48% in prefix-code
reads, with codes over 10 bits walking lengths one by one.

- Lossy (`vp8.rs`): the boolean decoder keeps 56 bits and refills 7 bytes at a time
  (libwebp's layout; same bits, same end-of-data zeros); token probabilities are laid out
  by coefficient position once per frame; DC-only blocks skip the full inverse DCT (same
  result); the loop filter reads each position's 8 pixels once; RGBA conversion runs
  row pairs on the thread pool for big frames.
- Lossless (`vp8l.rs`): two-level prefix tables (10-bit root, sub-tables for longer
  codes) instead of the length walk, bulk 8-byte refills, no division per pixel, three
  symbols read per refill. 30% fewer instructions.
- Fuzzing found a panic that was already on main: damaged token data gave coefficients
  past 16 bits and the inverse transform's multiplies overflowed. Coefficients (and the
  WHT output) are now held to 16 bits, as libvpx stores them; the multiplies widen to
  64 bits. Regression input `tests/fixtures/fuzz/webp_vp8_huge_coeffs.webp`.
- Pixels: identical (hash) on 29 files: the 19 codec fixtures, 1080p lossy and lossless
  photos, Pillow q20/q75/q95, odd sizes, and cut files (which still fail the same way).

| Best of 5, 1080p | before | after |
|---|---|---|
| Lossy, ARM64 in qemu | 322 ms | 248 ms |
| Lossy, x86-64 | 88 ms | 76 ms |
| Lossless, ARM64 in qemu | 242 ms | 125 ms |
| Lossless, x86-64 | 47 ms | 50 ms (noise; the image crate 33 ms) |

On x86 the lossless time is bound by the chain of dependent table reads, not by the
instruction count; ARM cores with less out-of-order room gain more. Next steps there:
a packed table that reads a whole literal pixel at once when its four codes are short.

## Round 13 (Jan 1): RGB-coded AVIF, and what was measured but left alone

- AVIFs stored as RGB (identity matrix, 4:4:4; ffmpeg writes these from RGB input) went
  through the per-pixel float path. 8-bit SDR ones now go through two 256-entry tables
  built with the same float formulas, so the pixels are exactly the float path's (15
  AVIFs hash-identical). 1080p `photo.avif` on ARM64 in qemu: 1,311 -> 972 ms (qemu
  overstates float cost; on a phone the saving is the conversion's share, a few tens of
  ms). Test `rgb_coded_444_matches_libavif` with a 990-byte fixture (max 1 level).
- PNG: after round 9 the inflate runs the same fdeflate code as the image crate (same
  instruction count); the ~20% left is whole-image passes (inflate, unfilter, expand)
  versus its row-by-row streaming. The raw buffer is now reserved at its known size.
  Fusing the passes is the next PNG step.
- rav1d's C-fallback inverse transform zeroes a 16 KB scratch for every block; zeroing
  only the block's size cut a third of the instructions on x86 but only ~3% of the time,
  and ARM uses the assembly transforms instead, so the vendored crate stays unpatched.

## Round 14 (Jan 1): big camera JPEGs decode reduced

`safe_image_decode` plans at most 2x the viewport and 2048 px a side on phones, but
decoded camera photos at full size and then resampled. JPEGs now decode straight at
1/2, 1/4 or 1/8 (zune-jpeg's reduced IDCT, `codec::jpeg::decode_reduced`) when that
keeps 90% or more of the planned size on both axes (`jpeg_reduction`), planned in the
file's own axes when EXIF rotates it. The image keeps the file's size as its natural
(layout) size, rotated with the pixels. CMYK and other files the fast path refuses fall
back to the full decode.

Also fixed: the side cap clamped each side alone, so a 3024x4032 portrait came out
2048x2048 (squashed); with the aspect ratio kept, both sides now scale together.

| Full safe decode, phone plan (1080x2400 viewport), x86-64 | before | after |
|---|---|---|
| 4032x3024 (12 MP) | 252 ms, 2048x1620 | 88 ms, 2016x1512 |
| 8000x6000 (48 MP) | 448 ms, 2048x1620 | 130 ms, 2000x1500 |
| 3024x4032 portrait | 292 ms, 2048x2048 | 91 ms, 1512x2016 |
| 1920x1080 | 10.6 ms | 10.7 ms (no reduction) |

Tests: `big_jpeg_decodes_reduced_at_its_real_aspect_and_natural_size`,
`tall_photos_keep_their_aspect_under_the_side_cap`,
`rotated_big_jpeg_decodes_reduced_with_the_rotated_natural_size`, and
`reduction_keeps_at_least_ninety_percent_of_the_plan`.

Measured and not kept this round: PNG row-by-row inflate/unfilter (same pixels on 78
files, no faster: the image crate's lead is skipping the RGBA expansion) and LZW strings
written without a stack for GIF (no faster; GIF is level with the image crate).

## Round 15 (Jan 1): the display downscaler

Images a bit larger than the plan (a 2560-wide hero photo on a phone plans 2048) are
decoded and then resampled by `RgbaDownscaleKernel::downscale_separable`. That took
95 of the 110 ms for a 2560x1440 JPEG: one core, a 94 MB `[i64; 4]` intermediate, the
colour-mode branch inside the inner loop and three 64-bit divides per pixel.

- Both passes run rows on the thread pool for big images (rows are independent).
- The intermediate is `[i32; 4]` (the sums after `>> 12` stay under 2^21).
- The colour mode is matched once per row; the vertical pass sums whole rows, a loop the
  compiler vectorises.
- `(n + d/2) / d` goes through f64, which is exact for |n| < 2^53 and cheaper.

Output is byte-identical (hashes on the test set; the downscale tests pass unchanged).

| Phone plan, x86-64, 4 cores | before | after |
|---|---|---|
| 2560x1440 JPEG | 110 ms | 40-46 ms |
| 2560x1440 PNG | 162 ms | 88-97 ms |
| 2560x1440 WebP | 180 ms | 104-108 ms |

One core: 2560x1440 JPEG 95 ms (the downscale's instructions fell by a third).

## Round 16 (Jan 1): animated WebP frames decode in parallel

`webp::decode_animated` decoded the ANMF frames one by one before compositing. Each
frame's bitstream is independent, so the frames now decode on the thread pool and only
the compositing runs in order; an error still comes from the first bad frame in file
order. Same frames and delays (hashes on 6 files, incl. lossless and cut animations).
A 480x270, 90-frame animated WebP: 164 -> 66 ms; a 30-frame lossless one 12.5 -> 5 ms.

GIF was left as it is: its frames are parsed and decoded in one interleaved pass with an
early stop on the memory cap, and it is already at the image crate's speed.

## Round 17 (Jan 1): text shaping keeps its face and plans

`Font::shaped_glyphs` (every non-ASCII run: Devanagari, accents, curly quotes, dashes;
plain ASCII has its own table path) parsed a fresh `rustybuzz::Face` and compiled a fresh
shaping plan for every run it had not seen. Microbenchmark, 20,000 short runs: accented
Latin 194 ms -> 17.5 ms with both kept; Devanagari (FreeSans) 1,063 ms -> 35 ms.

- Each `Font` keeps a `rustybuzz::Face` over its own `Arc<Vec<u8>>` (at its variation
  coordinates), built on first shaping. `self_cell` (new dependency, the usual crate for
  this; cosmic-text does the same) holds the face beside the bytes it borrows, as the
  workspace forbids unsafe code.
- Plans are kept per (direction, script), exactly the properties `rustybuzz::shape`
  plans for (after `guess_segment_properties`; a run of common characters has no script).
- `kept_face_and_plans_shape_exactly_like_a_fresh_face` compares glyph ids, advances and
  offsets with a fresh `rustybuzz::shape` for Latin, Devanagari, Arabic, punctuation-only
  and mixed runs, both directions, interleaved (plus system fonts when present).

Page-load bench on two 300-paragraph pages (`/tmp`-made, not in the corpus): Hindi layout
105 -> 62 ms and first paint 133 -> 85 ms; accented Latin layout 71 -> 37 ms. The corpus
pages are ASCII and unchanged.

The accented page also found a crash in `extract_meta_refresh_url` (engine.rs): it sliced
the HTML at byte 8192, which panics inside a multi-byte character, so such pages failed to
load. Fixed with `floor_char_boundary` and a unit test (separate commit).

The same bench shows about 71-75 ms of JS realm setup on every page, the largest single
cost after first paint; that is the JS engine's area.

## Round 18 (Jan 1): remembered glyph coverage

Font fallback (`segment_by_face`, `pick_face`, `ensure_script_fallbacks`) asks
`Font::has_glyph` for every character of every non-ASCII run, often of several faces in
turn; each answer was a cmap lookup (about 8% of the Hindi page's instructions). Each
`Font` now remembers BMP answers in a lazily made 16 KB table (two bits a character,
atomics, so faces stay shareable); astral characters still look up each time.
`remembered_coverage_matches_the_cmap` checks it against the lookup, twice over.
Hindi test page: layout 62 -> 57 ms, first paint 85 -> 78 ms; Latin unchanged.

## Round 19 (Jan 1): bidi only where direction can change

`build_visual_bidi_runs` ran the full Unicode bidi algorithm for any text with a character
at or above U+0590, so every Devanagari, CJK or typographic-punctuation run paid for it.
It now runs only when the text has a character that can be R, AL or AN, or an explicit
direction control (`may_be_rtl`); otherwise a left-to-right paragraph is one run, as
the old ASCII shortcut already assumed. `every_character_outside_the_shortcut_is_left_to_right_safe`
checks all 1.1M code points against unicode-bidi's classes. Hindi test page layout
57 -> 48 ms (first paint about 70 ms, from 133 before round 17); accented Latin 37 -> 35 ms.

## Round 20 (Jan 1): script fallbacks scan each character once

`FontRegistry::ensure_script_fallbacks` ran every non-ASCII character of every measured
run through the implicit-chain check and the per-script table. The chain only grows and
`scripts_tried` only gains bits, so a character already seen has nothing left to load;
an 8 KB bitset (`fallbacks_done`) now skips repeats of BMP characters. Hindi test page
layout 48 -> 44 ms, first paint about 64 ms.

## Round 21 (Jan 1): icon fonts, emoji and Google Fonts subsets

Checked with a test page built from the real files (Font Awesome 6 from npm, Material
Icons, Material Symbols, Inter variable, Noto Color Emoji from Google Fonts and from
fontsource), rendered with `nirvana-harness shot` at 412 px. Font Awesome and the Inter
weights 300/400/600/800 were already right. Fixed:

- **Icon fonts that draw an icon as the ligature of its name** (Material Icons,
  Material Symbols: `<span class=material-icons>home</span>`). The plain-ASCII fast
  paths in `run.rs` (measure and rasterize) drew glyph by glyph, so Material Icons showed
  blank space and Material Symbols the words in capitals. `Font::ligates_ascii` reads the
  face's `liga`/`rlig`/`clig` lookups once (`ascii_ligature_pairs`: every ASCII pair a
  ligature starts with) and the fast paths step aside when a run contains such a pair.
  Material Symbols maps `O` and `o` to one glyph, so the pair table keeps every character
  of a component glyph. Text fonts with `fi`/`ff`/`tt` ligatures (Geist in the news corpus
  page) now get them too, as in Chrome: news first-paint layout 3.7 -> 5.9 ms, the other
  corpus pages unchanged.
- **`unicode-range` subsets.** Google Fonts serves a family as several files (latin,
  latin-ext, cyrillic, devanagari; Noto Color Emoji as 11). `fetch_web_fonts_from_sheets`
  deduplicated by (family, weight, style) and `register_dynamic_face` kept one face per
  style, so only one file was used: Tiro Devanagari Hindi drew Hindi as boxes, Lobster drew
  Russian in a system font, and of the 11 emoji files one was used. Now every subset the
  page's characters need is fetched (dedup key includes the ranges), all are registered
  (Latin one first), and `FontRegistry::subset_siblings` gives `pick_face` the others
  before the system fallback chain. `HAS_SUBSETS` keeps the lookup off until a family has
  two files.
- **The system fallback chain took page web fonts.** `ensure_script_fallbacks` and the
  implicit chain resolved families through `resolve_in_family`, which looks at web fonts
  first, so a page's one-subset "Noto Color Emoji" became the global emoji fallback (for
  later pages too) and emoji turned into boxes. They now use `resolve_installed`.
- **A space after an emoji** stayed in the emoji face, whose space is 1.25 em wide, so
  `😀 😍` was three times wider than in Chrome. It now uses the text font's space.

Not changed: SVG-in-OpenType emoji fonts (fontsource's Noto Color Emoji) draw their
monochrome outlines, which is what Chrome does too (Chrome has no OpenType SVG).

Tests: `crates/nirvana_font/tests/webfont_subsets_test.rs` with small subsets of
Material Icons and Lobster in `tests/fixtures/webfonts/` (licences in its README).

Also in this round: the `image_decode` fuzzer found a panic in the AV1 decoder on damaged
AVIF files (`third_party/README.md`); fixed, with a regression test.

## Round 22 (Jan 1): every family of a `font-family` list

`FontRegistry::resolve` returned the first family of the list that exists and the rest
was dropped, so a character that face lacked went straight to the system fallback chain.
With `font-family: Lobster, 'Tiro Devanagari Hindi', serif` Hindi drew as Lobster's
boxes (or, on a phone, in the system Devanagari face instead of the page's). Now
`ResolvedFont::later` keeps the families after the chosen one (`LaterFamilies`: names
plus the requested weight and style), and `FontRegistry::extra_faces` gives
`pick_face` the chosen face's other subsets, then each later family's face and subsets,
before the system chain (CSS Fonts 4 §5.1). `extra_faces` returns nothing at the cost of
memoized `has_glyph` calls when the chosen face draws the whole run, so the corpus pages
are unchanged (first-paint sum 265 ms, median of 5). A colour emoji font listed later
wins over the system emoji font for emoji, as in Chrome.

Test: `a_character_the_first_family_lacks_comes_from_the_next_family_listed`.

## Round 23 (Jan 1): icon fonts stay invisible while they load

The first paint waits 500 ms (`FONT_BLOCK`) for web fonts, then draws with fallback
faces and swaps fonts in as they land. For an icon font that meant the icons' names
("home search menu favorite settings shopping_cart") showed as words until the font
arrived. Chrome hides that text (`font-display: block`, which icon-font CSS asks for, for
up to 3 s). Now `fetch_web_fonts_from_sheets` calls `registry::begin_font_block` for each
icon font family (`is_icon_font_family`) not in time for the first paint; while a family
is blocked and has no face, `resolve` sets `ResolvedFont::hidden`, and
`rasterize_run_directed` keeps the fallback glyph positions but drops their ink. The
block ends when the font lands (it is in the registry), when the downloads end
(`end_font_blocks(None)` on the channel's disconnect), after `FONT_BLOCK_PERIOD` (3 s,
`expire_font_blocks` in `drain_late_web_fonts`), or on the next page. Text fonts keep
the swap behaviour. Checked with a test server that delays the icon fonts 2 s.

`font-display` itself is not parsed (`FontFaceRule` has no field for it); icon fonts
are recognised by family name.

Tests: `text_in_an_icon_font_still_loading_takes_its_space_but_is_not_drawn`,
`a_font_that_never_arrives_shows_its_fallback_text_when_downloads_end`.

## Round 24 (Jan 1): streaming players (Shaka Player, dash.js) and YouTube checks

**YouTube live, from this machine:** with the engine going through the session proxy
(9f741d8), `https://www.youtube.com/embed/<id>` loads the real player (base.js) but
reports `embedder.identity.missing.referrer` (YouTube wants a Referer for embeds; the
app opens an embed's watch page instead, so phones do not hit this), and
`m.youtube.com/watch` answers this datacenter address with Google's `/sorry` page (429)
or the player's "Sign in to confirm you're not a bot". So YouTube playback itself can't
be checked here; a phone on a home connection does not get these checks.

**The same streaming chain, with real players:** Shaka Player 4.12.6, hls.js 1.5.18
and dash.js 4.7.4 (npm) on streams made with ffmpeg the way YouTube serves them
(separate video and audio, VP9 + Opus WebM and H.264 + AAC fragmented MP4, DASH and
HLS), served locally. Before: Shaka loaded nothing, dash.js failed on the manifest.
After: all three fetch every segment and buffer 0-12 s.

- `media_prelude.js`: `load()` runs resource selection: the `src` attribute, else the
  first `<source>` child's; a `blob:` MediaSource found there is attached. Shaka's
  `MediaSourceEngine.createMediaSource` attaches only this way. `currentSrc` follows.
- `dom_prelude.js` `DOMParser` for XML types: a real XML parse (`parseXmlRoot`) in
  place of `innerHTML` on an HTML div, which upper-cased names and put everything in
  the XHTML namespace. Names keep their case, elements get the namespaces their
  `xmlns` attributes give, entities and CDATA are read, malformed XML gives
  `<parsererror>`. The detached XML document's `getElementsByTagName` matches exactly;
  `getElementsByTagNameNS` added (document and `Element.prototype`); `XMLSerializer`
  keeps XML names' case.
- Live runs here go through the session proxy with the proxy support that landed on
  main at the same time (9f741d8, "Pages open through a network proxy").

Tests: `crates/nirvana_android/tests/streaming_players_test.rs`.

Not yet: `video.currentTime` moves only with the app's ExoPlayer, so playback past the
buffer, quality switches and seeking need the phone. EME (`requestMediaKeySystemAccess`)
does not exist, so DRM players check their own polyfills (Shaka's `installAll`).

## Stopped Jan 1, 14:35 UTC (Aryan: stop and push)

Round 25 was not started in code. Its plan, for whoever picks it up:
- Check what YouTube's player asks of the page beyond MSE: `navigator.mediaCapabilities.decodingInfo`,
  `canPlayType`, `MediaSource.isTypeSupported` answers for VP9 profile 2, AV1 and high
  resolutions, and EME (`navigator.requestMediaKeySystemAccess`, `MediaKeys`, which do not
  exist; an honest version rejects every key system with `NotSupportedError`).
- Live YouTube from a datacenter address gets the bot check (round 24); test on a phone.
- Test pages and streams used in round 24 are recreated by the commands in that section
  (ffmpeg DASH/HLS, npm players); they were in /tmp and are gone.

## Next candidates

1. Property IDs instead of strings in `Declaration.name` (style dispatch is a ~300-arm
   string `match`; memcmp + slice compares are ~8% of style instructions). Overlaps the
   page-load speed work, so coordinate before starting.
2. NEON SIMD for a measured hot loop on arm64.
