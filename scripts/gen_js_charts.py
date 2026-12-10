"""Draws the README charts for the priti12 JS engine.

usage: python scripts/gen_js_charts.py
Reads bench/results.json (engine microbenchmarks) and bench/dom_results.json (DOM
benchmark through nirvana_js, priti12 build vs the last Boa build) and writes
docs/assets/chart-js-engine.svg and docs/assets/chart-js-dom.svg.
"""
import json
import math
import os

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FONT = "system-ui,-apple-system,'Segoe UI',Helvetica,Arial,sans-serif"
INK, MUTED, GRID, FRAME, BG = "#1f2937", "#5b6575", "#e3ecf8", "#d6e6fb", "#f8fbff"
BAR, SLOW = "#338ced", "#e0913a"


def bar(x0, y, w, h):
    """A bar anchored at x0 with a 4px rounded data end."""
    r = min(4, w / 2, h / 2)
    if w <= 0:
        return ""
    return (f'<path d="M{x0:.1f},{y} H{x0 + w - r:.1f} Q{x0 + w:.1f},{y} {x0 + w:.1f},{y + r} '
            f'V{y + h - r} Q{x0 + w:.1f},{y + h} {x0 + w - r:.1f},{y + h} H{x0:.1f} Z"')


def chart(path, title, subtitle, rows, max_x, ticks, unit, note):
    left, right, top, row_h = 250, 810, 92, 26
    height = top + row_h * len(rows) + 90
    scale = (right - left) / max_x
    out = [f'<svg xmlns="http://www.w3.org/2000/svg" width="880" height="{height}" viewBox="0 0 880 {height}" '
           f'role="img" aria-label="{title}" font-family="{FONT}">',
           f'<title>{title}</title>',
           f'<rect x="0.5" y="0.5" width="879" height="{height - 1}" rx="14" fill="{BG}" stroke="{FRAME}"/>',
           f'<text x="32" y="40" font-size="20" font-weight="600" fill="{INK}">{title}</text>',
           f'<text x="32" y="66" font-size="14" fill="{MUTED}">{subtitle}</text>']
    bottom = top + row_h * len(rows)
    for t in ticks:
        x = left + t * scale
        out.append(f'<line x1="{x:.1f}" y1="{top - 6}" x2="{x:.1f}" y2="{bottom}" stroke="{GRID}" stroke-width="1"/>')
        out.append(f'<text x="{x:.1f}" y="{bottom + 20}" font-size="12" text-anchor="middle" fill="{MUTED}">{t:g}{unit}</text>')
    one = left + 1 * scale
    out.append(f'<line x1="{one:.1f}" y1="{top - 6}" x2="{one:.1f}" y2="{bottom}" stroke="{MUTED}" stroke-width="1.5" stroke-dasharray="4 3"/>')
    out.append(f'<text x="{one + 6:.1f}" y="{top - 10}" font-size="12" fill="{MUTED}">same speed as Boa</text>')
    for i, (name, v) in enumerate(rows):
        y = top + i * row_h
        out.append(f'<text x="{left - 12}" y="{y + 14}" font-size="13" text-anchor="end" fill="{INK}">{name}</text>')
        w = min(v, max_x) * scale
        out.append(bar(left, y + 1, w, 17) + f' fill="{BAR if v >= 1 else SLOW}"/>')
        out.append(f'<text x="{max(left + w, one + 2) + 8:.1f}" y="{y + 14}" font-size="12" fill="{MUTED}">{v:.2f}×</text>')
    out.append(f'<text x="32" y="{bottom + 52}" font-size="13" fill="{MUTED}">{note}</text>')
    out.append('</svg>')
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(out) + "\n")


def geomean(xs):
    return math.exp(sum(math.log(x) for x in xs) / len(xs))


def main():
    with open(os.path.join(ROOT, "bench", "results.json"), encoding="utf-8") as f:
        eng = json.load(f)
    rows = [(r["name"].split("_", 1)[1].replace("_", " "), r["boa"] / r["priti12"]) for r in eng if r["boa"]]
    rows.sort(key=lambda r: -r[1])
    g = geomean([v for _, v in rows])
    top_name, top_ratio = rows[0]
    v8_slowdown = geomean([r["v8"] / r["priti12"] for r in eng if r.get("v8")])
    chart(os.path.join(ROOT, "docs", "assets", "chart-js-engine.svg"),
          "priti12 speed compared with Boa",
          f"Boa time ÷ priti12 time per workload (higher is better). Geometric mean {g:.2f}×.",
          rows, 10, [0, 2, 4, 6, 8, 10], "×",
          f"Axis capped at 10× ({top_name} reaches {top_ratio:.2f}×). Release builds, best of 3. Full V8 is ~{1.0 / v8_slowdown:.1f}× faster.")

    with open(os.path.join(ROOT, "bench", "dom_results.json"), encoding="utf-8") as f:
        dom = json.load(f)
    rows = [(r["name"].replace("_", " "), r["boa"] / r["priti12"]) for r in dom]
    g = geomean([v for _, v in rows])
    chart(os.path.join(ROOT, "docs", "assets", "chart-js-dom.svg"),
          "DOM scripts: priti12 build vs Boa build",
          f"Same nirvana_js DOM bindings, two engines. Boa time ÷ priti12 time (higher is better). Geomean {g:.2f}×.",
          rows, 4, [0, 1, 2, 3, 4], "×",
          "examples/dom_bench.rs, best of 5, release builds on the same machine.")


if __name__ == "__main__":
    main()
