"""Generates the README charts (light SVG cards) from real project data.

Inputs: harness/out/results.json, harness/out/history.csv, and the crate sources.
Outputs: docs/assets/chart-{fidelity,progress,code}.svg

Run from the repository root:  python scripts/gen_readme_charts.py
"""

import csv
import json
import os
from html import escape

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "docs", "assets")

THEMES = {
    # A soft light card that reads well on GitHub's light and dark pages alike.
    "light": dict(surface="#f8fbff", border="#d6e6fb", ink="#1f2937", ink2="#5b6575",
                  grid="#e3ecf8", axis="#b9cbe4", bar="#338ced", muted="#9dc8f7"),
}
FONT = "system-ui,-apple-system,'Segoe UI',Helvetica,Arial,sans-serif"


def rounded_bar(x, y, w, h, color, r=4):
    """Horizontal bar anchored at the baseline (x), rounded only at the data end."""
    if w <= r:
        return f'<rect x="{x}" y="{y}" width="{max(w, 1):.1f}" height="{h}" fill="{color}"/>'
    return (f'<path d="M{x},{y} H{x + w - r:.1f} Q{x + w:.1f},{y} {x + w:.1f},{y + r} '
            f'V{y + h - r} Q{x + w:.1f},{y + h} {x + w - r:.1f},{y + h} H{x} Z" fill="{color}"/>')


def svg_doc(width, height, t, body, title):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
            f'viewBox="0 0 {width} {height}" role="img" aria-label="{escape(title)}" '
            f'font-family="{FONT}">\n<title>{escape(title)}</title>\n'
            f'<rect x="0.5" y="0.5" width="{width - 1}" height="{height - 1}" rx="14" '
            f'fill="{t["surface"]}" stroke="{t["border"]}"/>\n'
            f'{body}\n</svg>\n')


def hbar_chart(rows, title, subtitle, unit, t, max_value=None, ticks=None, note=None):
    """rows: list of (label, value). Single series: one hue, no legend, value labels."""
    width, left, right, top, bar_h, gap = 880, 250, 70, 92, 18, 8
    plot_w = width - left - right
    max_value = max_value or max(v for _, v in rows)
    height = top + len(rows) * (bar_h + gap) + (64 if note else 40)
    s = lambda v: v / max_value * plot_w
    out = [
        f'<text x="32" y="40" font-size="20" font-weight="600" fill="{t["ink"]}">{escape(title)}</text>',
        f'<text x="32" y="66" font-size="14" fill="{t["ink2"]}">{escape(subtitle)}</text>',
    ]
    plot_bottom = top + len(rows) * (bar_h + gap) - gap
    for tick in ticks or []:
        x = left + s(tick)
        out.append(f'<line x1="{x:.1f}" y1="{top - 6}" x2="{x:.1f}" y2="{plot_bottom}" '
                   f'stroke="{t["grid"]}" stroke-width="1"/>')
        out.append(f'<text x="{x:.1f}" y="{plot_bottom + 20}" font-size="12" text-anchor="middle" '
                   f'fill="{t["ink2"]}">{tick}{unit}</text>')
    for i, (label, value) in enumerate(rows):
        y = top + i * (bar_h + gap)
        out.append(f'<text x="{left - 12}" y="{y + bar_h - 4}" font-size="13" text-anchor="end" '
                   f'fill="{t["ink"]}">{escape(label)}</text>')
        out.append(rounded_bar(left, y, s(value), bar_h, t["bar"]))
        shown = f"{value:,.0f}" if value >= 100 else f"{value:.1f}"
        out.append(f'<text x="{left + s(value) + 8:.1f}" y="{y + bar_h - 4}" font-size="12" '
                   f'fill="{t["ink2"]}">{shown}{unit}</text>')
    out.append(f'<line x1="{left}" y1="{top - 6}" x2="{left}" y2="{plot_bottom}" '
               f'stroke="{t["axis"]}" stroke-width="1"/>')
    if note:
        out.append(f'<text x="32" y="{height - 20}" font-size="12" fill="{t["ink2"]}">'
                   f'{escape(note)}</text>')
    return width, height, "\n".join(out)


def line_chart(points, title, subtitle, t, note):
    """points: list of (label, value). One series, 2px line, 8px markers, end label."""
    width, height, left, right, top, bottom = 880, 340, 80, 70, 92, 70
    plot_w, plot_h = width - left - right, height - top - bottom
    lo, hi = 0, 60
    xs = [left + i * plot_w / (len(points) - 1) for i in range(len(points))]
    y = lambda v: top + plot_h - (v - lo) / (hi - lo) * plot_h
    out = [
        f'<text x="32" y="40" font-size="20" font-weight="600" fill="{t["ink"]}">{escape(title)}</text>',
        f'<text x="32" y="66" font-size="14" fill="{t["ink2"]}">{escape(subtitle)}</text>',
    ]
    for tick in range(lo, hi + 1, 10):
        yy = y(tick)
        out.append(f'<line x1="{left}" y1="{yy:.1f}" x2="{width - right}" y2="{yy:.1f}" '
                   f'stroke="{t["axis"] if tick == 0 else t["grid"]}" stroke-width="1"/>')
        out.append(f'<text x="{left - 40}" y="{yy + 4:.1f}" font-size="12" text-anchor="end" '
                   f'fill="{t["ink2"]}">{tick}</text>')
    path = " ".join(f'{"M" if i == 0 else "L"}{x:.1f},{y(v):.1f}' for i, (x, (_, v)) in
                    enumerate(zip(xs, points)))
    out.append(f'<path d="{path}" fill="none" stroke="{t["bar"]}" stroke-width="2" '
               f'stroke-linejoin="round"/>')
    for i, (x, (label, v)) in enumerate(zip(xs, points)):
        out.append(f'<circle cx="{x:.1f}" cy="{y(v):.1f}" r="5" fill="{t["bar"]}" '
                   f'stroke="{t["surface"]}" stroke-width="2"/>')
        ly = top + plot_h + (20 if i % 2 == 0 else 34)
        out.append(f'<text x="{x:.1f}" y="{ly}" font-size="10" text-anchor="middle" '
                   f'fill="{t["ink2"]}">{escape(label)}</text>')
        if i in (0, len(points) - 1) or label in ("own JS engine", "shadow + url()", "own Grid", "HTTP/2 + codecs"):
            out.append(f'<text x="{x:.1f}" y="{y(v) - 12:.1f}" font-size="12.5" font-weight="600" '
                       f'text-anchor="middle" fill="{t["ink"]}">{v:.1f}</text>')
    out.append(f'<text x="32" y="{height - 18}" font-size="12" fill="{t["ink2"]}">{escape(note)}</text>')
    return width, height, "\n".join(out)


def count_lines(path):
    total = 0
    for dirpath, _, files in os.walk(path):
        for f in files:
            if f.endswith((".rs", ".kt", ".js", ".vert", ".frag")):
                with open(os.path.join(dirpath, f), encoding="utf-8", errors="ignore") as fh:
                    total += sum(1 for _ in fh)
    return total


def main():
    results = json.load(open(os.path.join(ROOT, "harness", "out", "results.json"), encoding="utf-8"))
    sites = []
    for s in results["sites"]:
        if s["status"] != "ok":
            continue
        host = s["url"].split("//", 1)[1].split("/", 1)[0].removeprefix("www.")
        path = s["url"].split("//", 1)[1][len(s["url"].split("//", 1)[1].split("/", 1)[0]):]
        label = host + (" (mobile)" if host.startswith("en.m.") else "")
        if "wikipedia" in host and "World_Wide_Web" in s["url"]:
            label = "en.wikipedia.org (desktop)"
        sites.append((label, s["content"]))
    sites.sort(key=lambda r: -r[1])
    overall = results["overall"]

    with open(os.path.join(ROOT, "harness", "out", "history.csv"), encoding="utf-8") as fh:
        raw_runs = [r for r in csv.DictReader(fh) if int(r["sites"]) >= 20]
    label_map = {
        "before: old parser": "old parser",
        "after: WHATWG parser": "WHATWG parser",
        "css-fixes+cdp-ref": "CSS fixes",
        "ua-spec+viewport+pre": "UA + viewport",
        "margin-collapse": "margin collapse",
        "svg-fonts-calc": "SVG + fonts",
        "lazy-img+nowrap+clamp+flexmin": "lazy img",
        "js-bridge-fixed": "JS fetch + DOM",
        "handoff-batch1": "inline + RTL",
        "handoff-batch2": "grid + contents",
        "youtube-clip-fonts": "canvas + modules",
        "priti12-final": "own JS engine",
        "url-mask-fix": "shadow + url()",
        "unicode-range": "font subsets",
        "phase2": "own Grid",
        "phase3": "Phase 3 JS",
        "net-codecs-gpu": "HTTP/2 + codecs",
        "fx-fonts": "Fonts + floats",
        "scale-up": "Streams + HE + layout",
        "priti12-v4-dom-css-fixes": "priti12 3.4x + DOM/CSS",
        "v5-gpu-layers-perf-webapi": "GPU layers + perf/DOM",
        "v6-video-priti12-fidelity": "Video + priti12 + CSS",
    }
    progress = []
    for r in raw_runs:
        lbl = r["label"]
        if r["timestamp"] == "1796827963" and lbl == "run":
            lbl = "scale-up"
        if lbl in label_map:
            progress.append((label_map[lbl], float(r["overall"])))

    crates = []
    for name in sorted(os.listdir(os.path.join(ROOT, "crates"))):
        src = os.path.join(ROOT, "crates", name, "src")
        if os.path.isdir(src):
            crates.append((name, count_lines(src)))
    crates.append(("android app (Kotlin)", count_lines(os.path.join(ROOT, "android", "app", "src", "main"))))
    crates.sort(key=lambda r: -r[1])
    total_loc = sum(v for _, v in crates)

    for mode, t in THEMES.items():
        blocked_cnt = sum(1 for s in results["sites"] if s["status"] != "ok")
        w, h, body = hbar_chart(
            sites, "How close each site looks to Chrome",
            f"Visual match per site, 0–100 (100 = identical). Overall {overall:.1f} across {len(sites)} sites. Higher is better.",
            "", t, max_value=100, ticks=[0, 25, 50, 75, 100],
            note=f"412×915 mobile viewport. {blocked_cnt} sites that block HTTP requests outright (WAF/bot-check) are not scored.")
        open(os.path.join(OUT, "chart-fidelity.svg"), "w", encoding="utf-8").write(
            svg_doc(w, h, t, body, "Per-site visual match against Chrome"))

        w, h, body = line_chart(
            progress, "Overall match with Chrome, run by run",
            "Average per-site visual match (0–100) across the harness site list.", t,
            note="Runs 1–2 used desktop Chrome; later runs use mobile 412×915 Chrome (26–28 scored sites depending on WAF responses).")
        open(os.path.join(OUT, "chart-progress.svg"), "w", encoding="utf-8").write(
            svg_doc(w, h, t, body, "Overall visual match with Chrome per harness run"))

        w, h, body = hbar_chart(
            crates, "Where the code lives",
            f"Lines of source per crate (tests excluded). {total_loc:,} lines in total.",
            "", t, ticks=None)
        open(os.path.join(OUT, "chart-code.svg"), "w", encoding="utf-8").write(
            svg_doc(w, h, t, body, "Lines of source code per crate"))

    print("sites", len(sites), "overall", overall, "runs", len(progress), "loc", total_loc)


if __name__ == "__main__":
    main()
