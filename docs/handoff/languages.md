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
(VM start 0.78 ms), so the feature uses the normal mode. **Off by default** because
on Android it replaces Bionic's hardened Scudo allocator (a security trade-off for a
browser) and it has not been built with the NDK yet (no NDK in the cloud workspace).
`nirvana_android` tests pass with it on (769 pass, 1 known font failure).

## Next candidates

1. Property IDs instead of strings in `Declaration.name` (style dispatch is a ~300-arm
   string `match`; memcmp + slice compares are ~8% of style instructions). Overlaps the
   page-load speed work, so coordinate before starting.
2. NEON SIMD for a measured hot loop on arm64.
