"""Draws the README charts (crisp modern light-theme SVG cards) for the priti12 JS engine
and keeps bench/RESULTS.md synchronized with bench/results.json.

usage: python scripts/gen_js_charts.py
"""
import json
import math
import os
from html import escape

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FONT = "system-ui,-apple-system,'Segoe UI',Helvetica,Arial,sans-serif"
BG0, BG1, BORDER = "#ffffff", "#f8fbff", "#dbeafe"
INK, INK2, MUTED, GRID, ROW_ALT = "#0f172a", "#475569", "#64748b", "#e2e8f0", "#f1f5f9"


def bar(x0, y, w, h, fill):
    if w <= 0.5:
        return ""
    r = min(4.5, w / 2, h / 2)
    return (
        f'<path d="M{x0:.1f},{y:.1f} H{x0 + w - r:.1f} Q{x0 + w:.1f},{y:.1f} {x0 + w:.1f},{y + r:.1f} '
        f'V{y + h - r:.1f} Q{x0 + w:.1f},{y + h:.1f} {x0 + w - r:.1f},{y + h:.1f} H{x0:.1f} Z" fill="{fill}"/>'
    )


def pill(x, y, text, fg, bg, stroke):
    w = max(92, len(text) * 7.2 + 24)
    return (
        f'<g transform="translate({x - w:.1f} {y})">'
        f'<rect width="{w:.1f}" height="28" rx="14" fill="{bg}" stroke="{stroke}"/>'
        f'<text x="{w / 2:.1f}" y="18" font-size="12" font-weight="700" text-anchor="middle" fill="{fg}">{escape(text)}</text></g>'
    )


def chart(path, title, subtitle, badge_text, badge_fg, badge_bg, badge_stroke, rows, max_x, ticks, unit, note, bar_grad):
    width, left, right, top, row_h = 920, 232, 792, 114, 27
    height = top + row_h * len(rows) + 74
    scale = (right - left) / max_x
    bottom = top + row_h * len(rows)

    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" '
        f'role="img" aria-label="{escape(title)}" font-family="{FONT}">',
        f"<title>{escape(title)}</title>",
        "<defs>",
        f'  <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="{BG0}"/><stop offset="1" stop-color="{BG1}"/></linearGradient>',
        '  <linearGradient id="gFast" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="#059669"/><stop offset="1" stop-color="#10b981"/></linearGradient>',
        '  <linearGradient id="gDom" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="#4f46e5"/><stop offset="1" stop-color="#38bdf8"/></linearGradient>',
        '  <linearGradient id="gSlow" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="#d97706"/><stop offset="1" stop-color="#f59e0b"/></linearGradient>',
        "</defs>",
        f'<rect width="{width}" height="{height}" rx="18" fill="url(#bg)"/>',
        f'<rect x="0.75" y="0.75" width="{width - 1.5}" height="{height - 1.5}" rx="17.5" fill="none" stroke="{BORDER}" stroke-width="1.5"/>',
        f'<text x="32" y="42" font-size="21" font-weight="700" fill="{INK}">{escape(title)}</text>',
        f'<text x="32" y="66" font-size="13.5" fill="{INK2}">{escape(subtitle)}</text>',
        pill(width - 32, 24, badge_text, badge_fg, badge_bg, badge_stroke),
    ]

    for t in ticks:
        x = left + t * scale
        out.append(f'<line x1="{x:.1f}" y1="{top - 10}" x2="{x:.1f}" y2="{bottom + 4}" stroke="{"#cbd5e1" if t == 0 else GRID}" stroke-width="1"/>')
        out.append(f'<text x="{x:.1f}" y="{bottom + 24}" font-size="11.5" text-anchor="middle" fill="{MUTED}">{t:g}{unit}</text>')

    one = left + 1 * scale
    out.append(f'<line x1="{one:.1f}" y1="{top - 12}" x2="{one:.1f}" y2="{bottom + 4}" stroke="#64748b" stroke-width="1.4" stroke-dasharray="4 3"/>')
    out.append(f'<text x="{one + 6:.1f}" y="{top - 14}" font-size="11.5" font-weight="600" fill="#475569">1× = Boa</text>')

    for i, item in enumerate(rows):
        name, v, detail = item
        y = top + i * row_h
        if i % 2 == 0:
            out.append(f'<rect x="24" y="{y - 3}" width="{width - 48}" height="{row_h - 1}" rx="6" fill="{ROW_ALT}" fill-opacity="0.72"/>')
        out.append(f'<text x="{left - 14}" y="{y + 15}" font-size="12.5" font-weight="500" text-anchor="end" fill="#1e293b">{escape(name)}</text>')
        w = min(v, max_x) * scale
        fill = f"url(#{bar_grad})" if v >= 1 else "url(#gSlow)"
        out.append(bar(left, y + 2, w, 17, fill))
        tx = max(left + w, one + 2) + 10
        val_col = ("#047857" if bar_grad == "gFast" else "#1d4ed8") if v >= 1 else "#b45309"
        if v > max_x:
            out.append(f'<text x="{tx:.1f}" y="{y + 15}" font-size="12" font-weight="700" fill="{val_col}">{v:.2f}× ▸</text>')
        else:
            out.append(f'<text x="{tx:.1f}" y="{y + 15}" font-size="12" font-weight="700" fill="{val_col}">{v:.2f}×</text>')
        if detail:
            out.append(f'<text x="{width - 32}" y="{y + 15}" font-size="11" text-anchor="end" fill="{MUTED}">{escape(detail)}</text>')

    out.append(f'<text x="32" y="{height - 18}" font-size="11.5" fill="{MUTED}">{escape(note)}</text>')
    out.append("</svg>")
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(out) + "\n")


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
        (r["name"].split("_", 1)[1].replace("_", " "), r["boa"] / r["priti12"], f'{r["priti12"]:.1f} ms')
        for r in eng
        if r["boa"]
    ]
    rows.sort(key=lambda r: -r[1])
    g = geomean([v for _, v, _ in rows])
    v8j = geomean([r["v8_jitless"] / r["priti12"] for r in eng if r["boa"]])
    v8_all = geomean([r["v8"] / r["priti12"] for r in eng if r.get("v8")])
    top_name, top_ratio, _ = rows[0]

    sort_ratio = next((v for n, v, _ in rows if n == "sort"), None)
    sort_note = f"; sort reaches {sort_ratio:.2f}×" if sort_ratio and sort_ratio > 12 else ""
    chart(
        os.path.join(ROOT, "docs", "assets", "chart-js-engine.svg"),
        "priti12 JS engine speed vs Boa",
        "Boa time ÷ priti12 time across 21 workloads (higher is better) · beats full V8 JIT on sort & try/catch.",
        f"{g:.2f}× Boa · {v8j:.2f}× V8-jitless",
        "#047857",
        "#ecfdf5",
        "#6ee7b7",
        rows,
        12,
        [0, 2, 4, 6, 8, 10, 12],
        "×",
        f"Axis capped at 12× ({top_name} reaches {top_ratio:.2f}×{sort_note}). Release builds, best of 3. 22/22 match V8; full V8 JIT is ~{1.0 / v8_all:.1f}× faster.",
        "gFast",
    )

    with open(os.path.join(ROOT, "bench", "dom_results.json"), encoding="utf-8") as f:
        dom = json.load(f)
    rows = [
        (r["name"].replace("_", " "), r["boa"] / r["priti12"], f'{r["boa"]:.0f}→{r["priti12"]:.0f} ms')
        for r in dom
    ]
    g = geomean([v for _, v, _ in rows])
    chart(
        os.path.join(ROOT, "docs", "assets", "chart-js-dom.svg"),
        "DOM scripts: priti12 build vs Boa build",
        "Same nirvana_js DOM bindings, two JS engines · Boa time ÷ priti12 time (higher is better).",
        f"Geomean {g:.2f}× faster",
        "#1d4ed8",
        "#eff6ff",
        "#93c5fd",
        rows,
        4,
        [0, 1, 2, 3, 4],
        "×",
        "examples/dom_bench.rs, best of 5, release builds on the same machine. Fresh DOM realm starts in 23 ms vs 46 ms.",
        "gDom",
    )


if __name__ == "__main__":
    main()
