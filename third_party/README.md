# Third-party sources

## sqzer-rav1d (AV1 decoder for AVIF images)

`sqzer-rav1d/` is the crates.io package `sqzer-rav1d` 0.1.0 (rav1d, the Rust port of
dav1d; BSD-2-Clause, see its `COPYING`), used through `[patch.crates-io]` in the root
`Cargo.toml`. Changes from the published package:

- Added `src/arm/asm-offsets.h`, copied from upstream rav1d at the same commit
  (`memorysafety/rav1d` `d3d1cd6`, `src/arm/asm-offsets.h`). The package's `exclude = ["*.h"]`
  dropped it, so its ARM64 assembly could not build.
- Removed the x86 and 32-bit ARM assembly sources, the CI files and the benchmark
  scripts. The engine turns on the `asm` feature only for 64-bit ARM (the phone build,
  see `crates/nirvana_gfx/Cargo.toml`), so nothing needs nasm.

Check after an upgrade: the AVIF pixels must stay the same with and without `asm`
(docs/handoff/languages.md, round 8).
