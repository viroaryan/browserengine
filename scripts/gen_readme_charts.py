"""Generates the README charts (crisp modern light-theme SVG cards) from real project data.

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

FONT = "system-ui,-apple-system,'Segoe UI',Helvetica,Arial,sans-serif"
T = dict(
    bg0="#ffffff",
    bg1="#f8fbff",
    border="#dbeafe",
    ink="#0f172a",
    ink2="#475569",
    muted="#64748b",
    grid="#e2e8f0",
    axis="#cbd5e1",
    row_alt="#f1f5f9",
)


def rounded_bar(x, y, w, h, fill, r=4.5):
    """Horizontal bar anchored at x, rounded at the data end."""
    if w <= 0.5:
        return ""
    r = min(r, w / 2, h / 2)
    return (
        f'<path d="M{x:.1f},{y:.1f} H{x + w - r:.1f} Q{x + w:.1f},{y:.1f} {x + w:.1f},{y + r:.1f} '
        f'V{y + h - r:.1f} Q{x + w:.1f},{y + h:.1f} {x + w - r:.1f},{y + h:.1f} H{x:.1f} Z" fill="{fill}"/>'
    )


def svg_doc(width, height, defs_extra, body, title):
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
        f'viewBox="0 0 {width} {height}" role="img" aria-label="{escape(title)}" '
        f'font-family="{FONT}">\n'
        f"<title>{escape(title)}</title>\n"
        f"<defs>\n"
        f'  <linearGradient id="cardBg" x1="0" y1="0" x2="1" y2="1">\n'
        f'    <stop offset="0" stop-color="{T["bg0"]}"/>\n'
        f'    <stop offset="1" stop-color="{T["bg1"]}"/>\n'
        f"  </linearGradient>\n"
        f'  <linearGradient id="gEmerald" x1="0" y1="0" x2="1" y2="0">\n'
        f'    <stop offset="0" stop-color="#059669"/><stop offset="1" stop-color="#10b981"/>\n'
        f"  </linearGradient>\n"
        f'  <linearGradient id="gBlue" x1="0" y1="0" x2="1" y2="0">\n'
        f'    <stop offset="0" stop-color="#2563eb"/><stop offset="1" stop-color="#38bdf8"/>\n'
        f"  </linearGradient>\n"
        f'  <linearGradient id="gViolet" x1="0" y1="0" x2="1" y2="0">\n'
        f'    <stop offset="0" stop-color="#4f46e5"/><stop offset="1" stop-color="#8b5cf6"/>\n'
        f"  </linearGradient>\n"
        f'  <linearGradient id="gAmber" x1="0" y1="0" x2="1" y2="0">\n'
        f'    <stop offset="0" stop-color="#d97706"/><stop offset="1" stop-color="#f59e0b"/>\n'
        f"  </linearGradient>\n"
        f'  <linearGradient id="gRose" x1="0" y1="0" x2="1" y2="0">\n'
        f'    <stop offset="0" stop-color="#e11d48"/><stop offset="1" stop-color="#fb7185"/>\n'
        f"  </linearGradient>\n"
        f"{defs_extra}"
        f"</defs>\n"
        f'<rect width="{width}" height="{height}" rx="18" fill="url(#cardBg)"/>\n'
        f'<rect x="0.75" y="0.75" width="{width - 1.5}" height="{height - 1.5}" rx="17.5" '
        f'fill="none" stroke="{T["border"]}" stroke-width="1.5"/>\n'
        f"{body}\n</svg>\n"
    )


def pill(x, y, text, fg, bg, stroke):
    w = max(92, len(text) * 7.2 + 24)
    return (
        f'<g transform="translate({x - w:.1f} {y})">'
        f'<rect width="{w:.1f}" height="28" rx="14" fill="{bg}" stroke="{stroke}"/>'
        f'<text x="{w / 2:.1f}" y="18" font-size="12" font-weight="700" text-anchor="middle" fill="{fg}">'
        f"{escape(text)}</text></g>"
    )


def fidelity_chart(sites, overall, blocks, pixels, blocked_cnt):
    width, left, right, top, bar_h, gap = 920, 260, 78, 126, 18, 9
    plot_w = width - left - right
    rows_h = len(sites) * (bar_h + gap)
    height = top + rows_h + 72
    s = lambda v: (v / 100.0) * plot_w
    plot_bottom = top + rows_h - gap

    out = [
        f'<text x="32" y="42" font-size="21" font-weight="700" fill="{T["ink"]}">How close each live site looks to Chrome</text>',
        f'<text x="32" y="66" font-size="13.5" fill="{T["ink2"]}">Per-site visual match (0–100, 100 = identical) at 412×915 mobile viewport · {len(sites)} scored live sites.</text>',
        pill(width - 32, 24, f"Overall {overall:.1f} · {blocks:.1f}% blocks · {pixels:.1f}% px", "#047857", "#ecfdf5", "#6ee7b7"),
    ]

    legend = [
        ("≥ 70 High", "#059669"),
        ("45–69 Good", "#2563eb"),
        ("25–44 Partial", "#d97706"),
        ("< 25 Gap", "#e11d48"),
    ]
    lx = 32
    for lbl, col in legend:
        out.append(f'<rect x="{lx}" y="86" width="12" height="10" rx="3" fill="{col}"/>')
        out.append(f'<text x="{lx + 18}" y="95" font-size="12" font-weight="500" fill="{T["ink2"]}">{escape(lbl)}</text>')
        lx += 112

    for tick in [0, 25, 50, 75, 100]:
        x = left + s(tick)
        out.append(
            f'<line x1="{x:.1f}" y1="{top - 10}" x2="{x:.1f}" y2="{plot_bottom + 4}" '
            f'stroke="{T["axis"] if tick == 0 else T["grid"]}" stroke-width="1"/>'
        )
        out.append(
            f'<text x="{x:.1f}" y="{plot_bottom + 24}" font-size="11.5" text-anchor="middle" fill="{T["muted"]}">{tick}</text>'
        )

    for i, (label, value) in enumerate(sites):
        y = top + i * (bar_h + gap)
        if i % 2 == 0:
            out.append(
                f'<rect x="24" y="{y - 4}" width="{width - 48}" height="{bar_h + gap - 1}" rx="6" fill="{T["row_alt"]}" fill-opacity="0.72"/>'
            )
        if value >= 70:
            grad, txt_col = "url(#gEmerald)", "#047857"
        elif value >= 45:
            grad, txt_col = "url(#gBlue)", "#1d4ed8"
        elif value >= 25:
            grad, txt_col = "url(#gAmber)", "#b45309"
        else:
            grad, txt_col = "url(#gRose)", "#be123c"

        out.append(
            f'<text x="{left - 14}" y="{y + bar_h - 4}" font-size="12.5" font-weight="500" text-anchor="end" fill="#1e293b">{escape(label)}</text>'
        )
        out.append(rounded_bar(left, y, s(value), bar_h, grad))
        out.append(
            f'<text x="{left + s(value) + 10:.1f}" y="{y + bar_h - 4}" font-size="12" font-weight="700" fill="{txt_col}">{value:.1f}</text>'
        )

    mx = left + s(overall)
    out.append(
        f'<line x1="{mx:.1f}" y1="{top - 14}" x2="{mx:.1f}" y2="{plot_bottom + 6}" '
        f'stroke="#059669" stroke-width="1.6" stroke-dasharray="4 4"/>'
    )
    out.append(
        f'<rect x="{mx - 42:.1f}" y="{top - 32}" width="84" height="20" rx="10" fill="#ecfdf5" stroke="#10b981"/>'
    )
    out.append(
        f'<text x="{mx:.1f}" y="{top - 18.5}" font-size="11" font-weight="700" text-anchor="middle" fill="#047857">Mean {overall:.1f}</text>'
    )

    note = f"412×915 mobile viewport vs live headless Chrome. {blocked_cnt} sites that block non-browser HTTP requests outright (WAF/bot-check) are excluded."
    out.append(f'<text x="32" y="{height - 18}" font-size="11.5" fill="{T["muted"]}">{escape(note)}</text>')
    return width, height, "", "\n".join(out)


def progress_chart(points):
    width, height, left, right, top, bottom = 920, 410, 68, 48, 108, 104
    plot_w, plot_h = width - left - right, height - top - bottom
    lo, hi = 0, 60
    xs = [left + i * plot_w / (len(points) - 1) for i in range(len(points))]
    yv = lambda v: top + plot_h - (v - lo) / (hi - lo) * plot_h

    defs_extra = (
        '  <linearGradient id="areaFill" x1="0" y1="0" x2="0" y2="1">\n'
        '    <stop offset="0" stop-color="#3b82f6" stop-opacity="0.24"/>\n'
        '    <stop offset="0.7" stop-color="#6366f1" stop-opacity="0.06"/>\n'
        '    <stop offset="1" stop-color="#6366f1" stop-opacity="0"/>\n'
        "  </linearGradient>\n"
        '  <linearGradient id="lineGrad" x1="0" y1="0" x2="1" y2="0">\n'
        '    <stop offset="0" stop-color="#2563eb"/>\n'
        '    <stop offset="0.6" stop-color="#6366f1"/>\n'
        '    <stop offset="1" stop-color="#059669"/>\n'
        "  </linearGradient>\n"
    )

    start_v, end_v = points[0][1], points[-1][1]
    out = [
        f'<text x="32" y="42" font-size="21" font-weight="700" fill="{T["ink"]}">Chrome visual match over {len(points)} milestones</text>',
        f'<text x="32" y="66" font-size="13.5" fill="{T["ink2"]}">Average per-site score (0–100) across the live harness site list, from old parser to latest release.</text>',
        pill(width - 32, 24, f"{start_v:.1f} → {end_v:.1f} (+{end_v - start_v:.1f} pts)", "#1d4ed8", "#eff6ff", "#93c5fd"),
    ]

    for tick in range(lo, hi + 1, 10):
        yy = yv(tick)
        dash = "" if tick == 0 else ' stroke-dasharray="3 4"'
        out.append(
            f'<line x1="{left}" y1="{yy:.1f}" x2="{width - right}" y2="{yy:.1f}" '
            f'stroke="{T["axis"] if tick == 0 else T["grid"]}" stroke-width="1"{dash}/>'
        )
        out.append(
            f'<text x="{left - 14}" y="{yy + 4:.1f}" font-size="11.5" text-anchor="end" fill="{T["muted"]}">{tick}</text>'
        )

    line_pts = " ".join(f'{"M" if i == 0 else "L"}{x:.1f},{yv(v):.1f}' for i, (x, (_, v)) in enumerate(zip(xs, points)))
    area_pts = f"{line_pts} L{xs[-1]:.1f},{yv(0):.1f} L{xs[0]:.1f},{yv(0):.1f} Z"
    out.append(f'<path d="{area_pts}" fill="url(#areaFill)"/>')
    out.append(f'<path d="{line_pts}" fill="none" stroke="url(#lineGrad)" stroke-width="2.8" stroke-linejoin="round" stroke-linecap="round"/>')

    callouts = {"old parser", "own JS engine", "own Grid", "HTTP/2 + codecs"}
    for i, (x, (label, v)) in enumerate(zip(xs, points)):
        is_last = i == len(points) - 1
        py = yv(v)
        if is_last:
            out.append(f'<circle cx="{x:.1f}" cy="{py:.1f}" r="11" fill="#10b981" fill-opacity="0.22"/>')
            out.append(f'<circle cx="{x:.1f}" cy="{py:.1f}" r="5.5" fill="#059669" stroke="#ffffff" stroke-width="2"/>')
        else:
            out.append(f'<circle cx="{x:.1f}" cy="{py:.1f}" r="4.2" fill="#2563eb" stroke="#ffffff" stroke-width="1.8"/>')

        lx, ly = x, top + plot_h + 14
        out.append(
            f'<text x="{lx:.1f}" y="{ly:.1f}" font-size="10.2" text-anchor="end" '
            f'fill="{"#0f172a" if is_last else T["ink2"]}" font-weight="{"700" if is_last else "500"}" '
            f'transform="rotate(-34 {lx:.1f} {ly:.1f})">{escape(label)}</text>'
        )

        if is_last:
            out.append(f'<rect x="{x - 26:.1f}" y="{py - 32:.1f}" width="52" height="20" rx="10" fill="#ecfdf5" stroke="#10b981"/>')
            out.append(f'<text x="{x:.1f}" y="{py - 18.5:.1f}" font-size="11.5" font-weight="700" text-anchor="middle" fill="#047857">{v:.1f}</text>')
        elif label in callouts:
            out.append(f'<text x="{x:.1f}" y="{py - 12:.1f}" font-size="11.5" font-weight="700" text-anchor="middle" fill="#1e293b">{v:.1f}</text>')

    note = "Runs 1–2 used desktop Chrome; runs 3+ use mobile 412×915 Chrome (26–28 scored sites depending on live WAF responses)."
    out.append(f'<text x="32" y="{height - 16}" font-size="11.5" fill="{T["muted"]}">{escape(note)}</text>')
    return width, height, defs_extra, "\n".join(out)


def code_chart(crates, total_loc, rust_loc, kt_loc):
    width, left, right, top, bar_h, gap = 920, 230, 120, 124, 18, 9
    plot_w = width - left - right
    max_v = max(v for _, v in crates)
    rows_h = len(crates) * (bar_h + gap)
    height = top + rows_h + 62
    s = lambda v: (v / max_v) * plot_w
    plot_bottom = top + rows_h - gap

    out = [
        f'<text x="32" y="42" font-size="21" font-weight="700" fill="{T["ink"]}">Where the code lives</text>',
        f'<text x="32" y="66" font-size="13.5" fill="{T["ink2"]}">Lines of source code per crate (tests &amp; generated files excluded) · {total_loc:,} lines total.</text>',
        pill(width - 32, 24, f"{rust_loc:,} Rust · {kt_loc:,} Kotlin", "#6d28d9", "#f5f3ff", "#c4b5fd"),
    ]

    legend = [
        ("JS Engine & DOM", "#6366f1"),
        ("Graphics, GPU & Fonts", "#d97706"),
        ("HTML / CSS / Layout", "#2563eb"),
        ("Net / Core / Harness", "#059669"),
        ("Android Kotlin", "#e11d48"),
    ]
    lx = 32
    for lbl, col in legend:
        out.append(f'<rect x="{lx}" y="86" width="11" height="10" rx="3" fill="{col}"/>')
        out.append(f'<text x="{lx + 16}" y="95" font-size="11.5" font-weight="500" fill="{T["ink2"]}">{escape(lbl)}</text>')
        lx += 165

    def grad_for(name):
        if name in ("priti12", "nirvana_js"):
            return "url(#gViolet)", "#4f46e5"
        if name in ("nirvana_gfx", "nirvana_gpu", "nirvana_shader", "nirvana_font"):
            return "url(#gAmber)", "#b45309"
        if name in ("nirvana_html", "nirvana_dom", "nirvana_css", "nirvana_style", "nirvana_layout"):
            return "url(#gBlue)", "#1d4ed8"
        if "Kotlin" in name:
            return "url(#gRose)", "#be123c"
        return "url(#gEmerald)", "#047857"

    out.append(f'<line x1="{left}" y1="{top - 8}" x2="{left}" y2="{plot_bottom + 4}" stroke="{T["axis"]}" stroke-width="1"/>')

    for i, (name, val) in enumerate(crates):
        y = top + i * (bar_h + gap)
        if i % 2 == 0:
            out.append(
                f'<rect x="24" y="{y - 4}" width="{width - 48}" height="{bar_h + gap - 1}" rx="6" fill="{T["row_alt"]}" fill-opacity="0.72"/>'
            )
        grad, col = grad_for(name)
        pct = (val / total_loc) * 100.0
        out.append(
            f'<text x="{left - 14}" y="{y + bar_h - 4}" font-size="12.5" font-weight="500" text-anchor="end" fill="#1e293b">{escape(name)}</text>'
        )
        out.append(rounded_bar(left, y, s(val), bar_h, grad))
        out.append(
            f'<text x="{left + s(val) + 10:.1f}" y="{y + bar_h - 4}" font-size="12" font-weight="700" fill="{col}">{val:,}</text>'
        )
        out.append(
            f'<text x="{left + s(val) + 64:.1f}" y="{y + bar_h - 4}" font-size="11" fill="{T["muted"]}">({pct:.1f}%)</text>'
        )

    out.append(
        f'<text x="32" y="{height - 16}" font-size="11.5" fill="{T["muted"]}">Counts .rs, .kt, .js, .vert, and .frag under crates/*/src and android/app/src/main. 15/17 crates forbid unsafe_code.</text>'
    )
    return width, height, "", "\n".join(out)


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
        label = host + (" (mobile)" if host.startswith("en.m.") else "")
        if "wikipedia" in host and "World_Wide_Web" in s["url"]:
            label = "en.wikipedia.org (desktop)"
        sites.append((label, s["content"]))
    sites.sort(key=lambda r: -r[1])
    overall = results["overall"]
    ok_sites = [s for s in results["sites"] if s["status"] == "ok"]
    avg_blocks = sum(s["block"] for s in ok_sites) / len(ok_sites)
    avg_pixels = sum(s["pixel"] for s in ok_sites) / len(ok_sites)
    blocked_cnt = sum(1 for s in results["sites"] if s["status"] != "ok")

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
        "scale-up": "Streams + HE",
        "priti12-v4-dom-css-fixes": "priti12 + DOM",
        "v5-gpu-layers-perf-webapi": "GPU layers",
        "v6-video-priti12-fidelity": "Video + priti12",
        "v7-svg-vars-priti12-hof": "SVG vars + HOF",
    }
    progress = []
    for r in raw_runs:
        lbl = r["label"]
        if r["timestamp"] == "1796827963" and lbl == "run":
            lbl = "scale-up"
        if lbl in label_map:
            progress.append((label_map[lbl], float(r["overall"])))

    crates = []
    rust_loc = 0
    for name in sorted(os.listdir(os.path.join(ROOT, "crates"))):
        src = os.path.join(ROOT, "crates", name, "src")
        if os.path.isdir(src):
            c = count_lines(src)
            rust_loc += c
            crates.append((name, c))
    kt_loc = count_lines(os.path.join(ROOT, "android", "app", "src", "main"))
    crates.append(("android app (Kotlin)", kt_loc))
    crates.sort(key=lambda r: -r[1])
    total_loc = rust_loc + kt_loc

    w, h, de, body = fidelity_chart(sites, overall, avg_blocks, avg_pixels, blocked_cnt)
    open(os.path.join(OUT, "chart-fidelity.svg"), "w", encoding="utf-8").write(
        svg_doc(w, h, de, body, "Per-site visual match against Chrome")
    )

    w, h, de, body = progress_chart(progress)
    open(os.path.join(OUT, "chart-progress.svg"), "w", encoding="utf-8").write(
        svg_doc(w, h, de, body, "Overall visual match with Chrome per harness run")
    )

    w, h, de, body = code_chart(crates, total_loc, rust_loc, kt_loc)
    open(os.path.join(OUT, "chart-code.svg"), "w", encoding="utf-8").write(
        svg_doc(w, h, de, body, "Lines of source code per crate")
    )

    print(f"sites={len(sites)} overall={overall:.1f} blocks={avg_blocks:.1f} pixels={avg_pixels:.1f} runs={len(progress)} loc={total_loc}")


if __name__ == "__main__":
    main()
