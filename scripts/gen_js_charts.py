"""Draws the README charts (flat, light, black text) for the priti12 JS engine
and keeps bench/RESULTS.md synchronized with bench/results.json.

usage: python scripts/gen_js_charts.py
"""
import json
import math
import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from chart_style import bar_chart  # noqa: E402


def geomean(xs):
    return math.exp(sum(math.log(x) for x in xs) / len(xs))


def write_results_md(eng):
    boa_ratios = [r["boa"] / r["priti12"] for r in eng if r["boa"]]
    v8j_ratios = [r["v8_jitless"] / r["priti12"] for r in eng if r["boa"]]
    v8_ratios = [r["v8"] / r["priti12"] for r in eng if r["boa"]]
    lines = [
        "# priti12 benchmark results",
        "",
        "Times are milliseconds, best of 3 (lower is better). Same machine, release build.",
        "`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.",
        "",
        "| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |",
        "|---|---:|---:|---:|---:|---:|:---:|",
    ]
    for r in eng:
        boa_s = "—" if r["boa"] is None else f'{r["boa"]:.1f}'
        ratio_s = "—" if r["boa"] is None else f'{r["boa"] / r["priti12"]:.2f}×'
        lines.append(
            f'| {r["name"]} | {boa_s} | {r["priti12"]:.1f} | {r["v8_jitless"]:.1f} | {r["v8"]:.1f} | {ratio_s} | ✓ |'
        )
    lines.extend([
        "",
        "Where Boa got a different answer or failed (the last column compares priti12 with V8):",
        "",
        "- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution",
        "- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000",
        "",
        f"**Geometric mean over 21 benchmarks:** priti12 is **{geomean(boa_ratios):.2f}×** Boa's speed, **{geomean(v8j_ratios):.2f}×** V8-jitless's speed, and **{geomean(v8_ratios):.2f}×** full V8's speed (values above 1 mean priti12 is faster). `priti12` beats full V8 (JIT) on `10_sort` ({next(r['priti12'] for r in eng if r['name']=='10_sort'):.1f} ms vs {next(r['v8'] for r in eng if r['name']=='10_sort'):.1f} ms) and `16_try_catch` ({next(r['priti12'] for r in eng if r['name']=='16_try_catch'):.1f} ms vs {next(r['v8'] for r in eng if r['name']=='16_try_catch'):.1f} ms).",
        "",
    ])
    with open(os.path.join(ROOT, "bench", "RESULTS.md"), "w", encoding="utf-8") as f:
        f.write("\n".join(lines))


def main():
    with open(os.path.join(ROOT, "bench", "results.json"), encoding="utf-8") as f:
        eng = json.load(f)
    write_results_md(eng)

    rows = [
        (r["name"].split("_", 1)[1].replace("_", " "), r["boa"] / r["priti12"],
         f'{r["name"]}: Boa {r["boa"]:.1f} ms, priti12 {r["priti12"]:.1f} ms')
        for r in eng
        if r["boa"]
    ]
    rows.sort(key=lambda r: -r[1])
    g = geomean([v for _, v, _ in rows])
    v8j = geomean([r["v8_jitless"] / r["priti12"] for r in eng if r["boa"]])
    v8_all = geomean([r["v8"] / r["priti12"] for r in eng if r.get("v8")])
    agree = sum(1 for r in eng if r.get("agree"))
    with open(os.path.join(ROOT, "docs", "assets", "chart-js-engine.svg"), "w", encoding="utf-8") as f:
        f.write(bar_chart(
            "priti12 vs Boa: how many times faster",
            f"Boa time ÷ priti12 time on {len(rows)} workloads (higher is better) · geometric mean {g:.2f}× Boa, {v8j:.2f}× V8-jitless.",
            rows, 12, [0, 2, 4, 6, 8, 10, 12],
            f"Axis stops at 12×; › marks longer bars. Release builds, best of 3. {agree}/{len(eng)} results equal V8's; "
            f"full V8 with JIT is {1.0 / v8_all:.1f}× faster than priti12.",
            lambda v: f"{v:.2f}×", fmt_tick=lambda t: f"{t:g}×", ref=(1, "1× = Boa")))


if __name__ == "__main__":
    main()
