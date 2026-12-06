# Nirvana visual fidelity harness

Measures how close Nirvana's rendering is to a reference browser, site by site, so
every engine change can be judged by numbers instead of by eye.

## How it works

For each URL in `sites.txt` the harness:

1. renders the page with **Nirvana** (in a child process, so a crash or hang on one site
   can't stop the run),
2. takes a screenshot of the same URL with a **reference browser** (headless Chrome or
   Edge, driven over the DevTools Protocol with true mobile emulation: the exact
   viewport, `mobile: true` meta-viewport handling and the same mobile User-Agent
   Nirvana sends; `--window-size` alone cannot go below ~500px). The reference
   browser is only a test oracle. Nothing from it ends up in the engine.
3. compares the two images in 8×8-pixel blocks and writes a red heatmap of where they
   differ.

Scores (higher is better, 100 = identical):

| Score | Meaning |
|---|---|
| **content** (headline) | % of blocks that hold visible content (text, images, borders, coloured boxes) in either render and match. Most sensitive to wrong layout, missing content, wrong colours. |
| layout blocks | % of all blocks whose average colour matches. |
| pixels | 100 − mean absolute per-pixel difference. Inflated by white space, so use it only as a secondary signal. |

**overall** = average content score, where a site that fails to load counts as 0.

## Running

```powershell
cargo build --release -p nirvana_harness
.\target\release\nirvana-harness.exe run --label "my-change"
```

Then open `harness/out/report.html`. Sites are ranked **worst first**, so the top of the
report is the to-do list.

Useful options:

| Option | Default | Purpose |
|---|---|---|
| `--sites FILE` | `harness/sites.txt` | Site list (URLs or local `.html` paths, `#` comments). |
| `--only TEXT` | all | Only sites whose URL contains TEXT. |
| `--reuse-reference` | off | Keep existing reference screenshots. Use when comparing two engine builds so the live site can't change between runs. |
| `--width` / `--height` | 412 × 915 | Viewport (a typical Android phone at 1×). |
| `--timeout SECS` | 60 | Per-site limit for each browser. |
| `--reference PATH` | auto-detect | Reference browser executable (or set `NIRVANA_REFERENCE_BROWSER`). |

Every run appends one line to `harness/out/history.csv`, so progress over time is
recorded. `results.json` holds the per-site numbers of the latest run.

Render one page with Nirvana only:

```powershell
.\target\release\nirvana-harness.exe shot https://example.com out.png 412 915
```

## Notes

- The reference browser runs with a throwaway profile in `harness/out/reference-profile`,
  never your own browser profile.
- Live sites change (ads, news, A/B tests), so expect a few points of noise between runs.
  For before/after comparisons, run the baseline first, then the new build with
  `--reuse-reference`.
- Sites that refuse Nirvana's request (HTTP 202/401/403/405/429/451/503, usually bot
  protection) are reported as `blocked` and left out of the overall score: there is no
  page to compare, so they say nothing about rendering. Pages with no reference
  screenshot are left out the same way. Engine crashes still count as 0.
- `harness/out/` is git-ignored.
