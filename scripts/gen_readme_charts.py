"""Generates the README charts from the project's own measured data. Nothing is typed in.

Inputs
  harness/out/results.json, harness/out/history.csv   desktop harness vs headless Chrome
  harness/phone/history.csv, harness/phone/<label>/    real phone: Chrome app vs Nirvana app
  crates/*/src, android/app/src/main                   line counts
Outputs
  docs/assets/chart-{phone,fidelity,progress,code}.svg

Run from the repository root:  python scripts/gen_readme_charts.py
"""

import csv
import json
import os
import sys
from html import escape

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from chart_style import AXIS, BEFORE, GRID, INK, INK2, SERIES, bar_chart, doc, footnote, heading, legend, x_ticks  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "docs", "assets")


def host_label(url):
    rest = url.split("//", 1)[1]
    host, _, path = rest.partition("/")
    host = host.removeprefix("www.")
    if host in ("google.com", "bing.com") or host.startswith("html.duckduckgo"):
        return host + " search"
    if "wikipedia" in host and path.startswith("wiki/"):
        return host + " article"
    if host == "doc.rust-lang.org":
        return "Rust book"
    return host


# Chrome on the test phone is signed in to these; Nirvana shows their signed-out page, so
# their score says nothing about the engine. Drawn, but left out of the "fair" mean.
SIGNED_IN = ("github.com", "m.youtube.com", "google.com")


def signed_in(url):
    return host_label(url).split(" ")[0] in SIGNED_IN


def fair_mean(run, urls=None):
    vals = [r["content"] for r in run["results"] if r["content"] is not None and not signed_in(r["url"])
            and (urls is None or r["url"] in urls)]
    return sum(vals) / len(vals), len(vals)


def phone_chart(before, after):
    """Dumbbell per site: grey = earlier phone run, blue = latest, same phone and day's sites."""
    b = {r["url"]: r for r in before["results"] if r["content"] is not None}
    rows = [(host_label(r["url"]) + (" *" if signed_in(r["url"]) else ""), b.get(r["url"], {}).get("content"), r["content"])
            for r in after["results"] if r["content"] is not None]
    rows.sort(key=lambda r: -r[2])
    width, left, row_h, top = 920, 230, 24, 120
    right = width - 70
    scale = (right - left) / 100
    bottom = top + row_h * len(rows)
    height = bottom + 82
    same = before is after
    title = "Live sites on a real phone: Nirvana vs Chrome"
    sub = (f"Android phone ({after['device']}): each site opened in Chrome, then in Nirvana seconds later; "
           "screenshots scored 0–100 (100 = identical).")
    out = [heading(title, sub), x_ticks([0, 20, 40, 60, 80, 100], left, scale, top - 6, bottom)]
    fa, n = fair_mean(after)
    leg = [(f"after: Nirvana {after['app_version']} · mean {fa:.1f}", SERIES)]
    if not same:
        urls = {r["url"] for r in after["results"]}
        leg.insert(0, (f"before: Nirvana {before['app_version']} · mean {fair_mean(before, urls)[0]:.1f}", BEFORE))
    out.append(legend(leg, 32, 96))
    for i, (label, v0, v1) in enumerate(rows):
        y = top + i * row_h + 12
        out.append(f'<text x="{left - 12}" y="{y + 4}" font-size="12.5" text-anchor="end" fill="{INK}">{escape(label)}</text>')
        x1 = left + v1 * scale
        if not same and v0 is not None:
            x0 = left + v0 * scale
            out.append(f'<line x1="{x0:.1f}" y1="{y}" x2="{x1:.1f}" y2="{y}" stroke="{AXIS}" stroke-width="2"/>')
            out.append(f'<circle cx="{x0:.1f}" cy="{y}" r="5" fill="{BEFORE}" stroke="#fff" stroke-width="2"><title>{escape(label)}: {v0:.1f} before</title></circle>')
        out.append(f'<circle cx="{x1:.1f}" cy="{y}" r="5.5" fill="{SERIES}" stroke="#fff" stroke-width="2"><title>{escape(label)}: {v1:.1f}</title></circle>')
        tx = max(x1, left + (v0 or 0) * scale) + 10
        out.append(f'<text x="{tx:.1f}" y="{y + 4}" font-size="11.5" font-weight="600" fill="{INK}">{v1:.1f}</text>')
    starred = any(signed_in(r["url"]) for r in after["results"])
    note = (f"* Chrome is signed in on this phone, Nirvana is not: drawn, not in the mean ({n} sites). " if starred else "")
    out.append(footnote(note + "Phone in dark mode; toolbars cropped, page scaled to 412 px, 8×8-block match.", height - 40))
    out.append(footnote("Sites change daily, so every run takes fresh Chrome screenshots on the same phone — no stored references.", height - 22))
    return doc(width, height, title, "\n".join(out))


def progress_chart(points):
    width, height, left, right, top, bottom = 920, 380, 64, 48, 104, 76
    plot_w, plot_h = width - left - right, height - top - bottom
    hi = max(60, int(max(v for _, v in points) / 10 + 1) * 10)
    n = len(points)
    xs = [left + i * plot_w / max(1, n - 1) for i in range(n)]
    yv = lambda v: top + plot_h - v / hi * plot_h
    title = "Desktop harness score, run by run"
    out = [heading(title, f"Mean per-site match with headless Chrome at 412×915 over {n} recorded runs (harness/out/history.csv).")]
    for t in range(0, hi + 1, 10):
        y = yv(t)
        out.append(f'<line x1="{left}" y1="{y:.1f}" x2="{width - right}" y2="{y:.1f}" stroke="{AXIS if t == 0 else GRID}"/>')
        out.append(f'<text x="{left - 10}" y="{y + 4:.1f}" font-size="11.5" text-anchor="end" fill="{INK2}">{t}</text>')
    for i in sorted({0, n - 1, *range(9, n - 1, 10)}):
        out.append(f'<text x="{xs[i]:.1f}" y="{top + plot_h + 20}" font-size="11.5" text-anchor="middle" fill="{INK2}">run {i + 1}</text>')
    path = " ".join(f'{"M" if i == 0 else "L"}{x:.1f},{yv(v):.1f}' for i, (x, (_, v)) in enumerate(zip(xs, points)))
    out.append(f'<path d="{path}" fill="none" stroke="{SERIES}" stroke-width="2" stroke-linejoin="round"/>')
    for i, (x, (label, v)) in enumerate(zip(xs, points)):
        out.append(f'<circle cx="{x:.1f}" cy="{yv(v):.1f}" r="{5 if i == n - 1 else 3.5}" fill="{SERIES}" stroke="#fff" stroke-width="1.5">'
                   f'<title>run {i + 1} · {escape(label)}: {v:.1f}</title></circle>')
    (l0, v0), (l1, v1) = points[0], points[-1]
    out.append(f'<text x="{xs[0] + 10:.1f}" y="{yv(v0) + 22:.1f}" font-size="12" fill="{INK}"><tspan font-weight="600">{v0:.1f}</tspan> {escape(l0)}</text>')
    out.append(f'<text x="{xs[-1]:.1f}" y="{yv(v1) - 14:.1f}" font-size="12" text-anchor="end" fill="{INK}">{escape(l1)} <tspan font-weight="600">{v1:.1f}</tspan></text>')
    out.append(footnote("Runs 1–2 used desktop Chrome as reference; later runs use mobile 412×915 Chrome. Site count varies 26–28 with live WAF answers.", height - 20))
    return doc(width, height, title, "\n".join(out))


def count_lines(path):
    total = 0
    for dirpath, _, files in os.walk(path):
        for f in files:
            if f.endswith((".rs", ".kt", ".js", ".vert", ".frag")):
                with open(os.path.join(dirpath, f), encoding="utf-8", errors="ignore") as fh:
                    total += sum(1 for _ in fh)
    return total


def latest_phone_runs():
    hist = os.path.join(ROOT, "harness", "phone", "history.csv")
    if not os.path.exists(hist):
        return None, None
    with open(hist, encoding="utf-8") as fh:
        runs = [r for r in csv.DictReader(fh) if int(r["sites"]) >= 10]
    load = lambda r: json.load(open(os.path.join(ROOT, "harness", "phone", r["label"], "results.json"), encoding="utf-8"))
    if not runs:
        return None, None
    return load(runs[0]), load(runs[-1])


def main():
    results = json.load(open(os.path.join(ROOT, "harness", "out", "results.json"), encoding="utf-8"))
    ok = [s for s in results["sites"] if s["status"] == "ok"]
    sites = sorted(((host_label(s["url"]), s["content"], s) for s in ok), key=lambda r: -r[1])
    overall = results["overall"]
    blocks = sum(s["block"] for s in ok) / len(ok)
    pixels = sum(s["pixel"] for s in ok) / len(ok)
    blocked = len(results["sites"]) - len(ok)
    rows = [(lbl, v, f"{lbl}: {v:.1f} (blocks {s['block']:.1f}%, pixels {s['pixel']:.1f}%)") for lbl, v, s in sites]
    open(os.path.join(OUT, "chart-fidelity.svg"), "w", encoding="utf-8").write(bar_chart(
        "Desktop harness: each site vs headless Chrome",
        f"Match 0–100 at 412×915 · {len(ok)} live sites · mean {overall:.1f} (blocks {blocks:.1f}%, pixels {pixels:.1f}%).",
        rows, 100, [0, 20, 40, 60, 80, 100],
        f"Fresh Chrome references, same day. {blocked} sites refused non-browser requests (WAF) and are left out.",
        lambda v: f"{v:.1f}", ref=(overall, f"mean {overall:.1f}")))

    with open(os.path.join(ROOT, "harness", "out", "history.csv"), encoding="utf-8") as fh:
        runs = [r for r in csv.DictReader(fh) if int(r["sites"]) >= 20]
    progress = [(r["label"].replace("before: ", "").replace("after: ", ""), float(r["overall"])) for r in runs]
    open(os.path.join(OUT, "chart-progress.svg"), "w", encoding="utf-8").write(progress_chart(progress))

    crates, rust_loc = [], 0
    for name in sorted(os.listdir(os.path.join(ROOT, "crates"))):
        src = os.path.join(ROOT, "crates", name, "src")
        if os.path.isdir(src):
            c = count_lines(src)
            rust_loc += c
            crates.append((name, c))
    kt_loc = count_lines(os.path.join(ROOT, "android", "app", "src", "main"))
    crates.append(("android app (Kotlin)", kt_loc))
    crates.sort(key=lambda r: -r[1])
    total = rust_loc + kt_loc
    top = max(v for _, v in crates)
    step = 5000 if top < 40000 else 10000
    ticks = list(range(0, (top // step + 1) * step + 1, step))
    open(os.path.join(OUT, "chart-code.svg"), "w", encoding="utf-8").write(bar_chart(
        "Where the code lives",
        f"Lines per crate under src/ (tests excluded) · {total:,} total: {rust_loc:,} Rust + {kt_loc:,} Kotlin/JS.",
        [(n, v, f"{n}: {v:,} lines ({v / total * 100:.1f}%)") for n, v in crates], ticks[-1], ticks,
        "Counts .rs, .kt, .js, .vert and .frag files. Measured by scripts/gen_readme_charts.py.",
        lambda v: f"{v:,.0f}", fmt_tick=lambda t: f"{t / 1000:g}k"))

    before, after = latest_phone_runs()
    if after:
        open(os.path.join(OUT, "chart-phone.svg"), "w", encoding="utf-8").write(phone_chart(before, after))
        timed = [r for r in after["results"] if r.get("nirvana_load_ms")]
        if timed:
            timed.sort(key=lambda r: r["nirvana_load_ms"])
            rows = [(host_label(r["url"]), r["nirvana_load_ms"] / 1000, f"{host_label(r['url'])}: {r['nirvana_load_ms']} ms")
                    for r in timed]
            hi = int(max(v for _, v, _ in rows)) + 2
            med = sorted(v for _, v, _ in rows)[len(rows) // 2]
            open(os.path.join(OUT, "chart-load.svg"), "w", encoding="utf-8").write(bar_chart(
                "How long Nirvana takes to load each page on the phone",
                f"Seconds from opening the URL to the load finishing, Nirvana {after['app_version']} · median {med:.1f} s.",
                rows, hi, list(range(0, hi + 1, 2)),
                "Read from the app's own NirvanaLoad log line during the phone survey; pages without a finished load are left out.",
                lambda v: f"{v:.1f} s", fmt_tick=lambda t: f"{t:g} s", ref=(med, f"median {med:.1f} s")))
        print(f"phone: {before['label']} {before['content']} -> {after['label']} {after['content']} ({after['sites']} sites)")
    print(f"desktop sites={len(ok)} overall={overall:.1f} blocks={blocks:.1f} pixels={pixels:.1f} runs={len(progress)} loc={total}")


if __name__ == "__main__":
    main()
