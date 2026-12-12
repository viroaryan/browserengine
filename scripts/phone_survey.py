"""Live phone survey: the same sites, at the same moment, in Chrome and in Nirvana on a
connected Android phone. Screenshots are cropped to the page area and scored with the
harness metric (`nirvana-harness compare`), so the numbers reflect today's sites, not
saved references.

    python scripts/phone_survey.py --label <name> [--sites FILE] [--only SUBSTR]

Writes harness/phone/<label>/{<slug>-chrome.png,<slug>-nirvana.png,results.json} and
appends one line per run to harness/phone/history.csv.
"""

import argparse
import csv
import json
import os
import re
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ADB = os.environ.get("ADB", r"C:\Users\aryan\.mozbuild\android-sdk-windows\platform-tools\adb.exe")
HARNESS = os.path.join(ROOT, "target", "release", "nirvana-harness.exe")

SITES = [
    "https://example.com", "http://info.cern.ch", "https://www.gnu.org", "https://www.rfc-editor.org",
    "https://www.sqlite.org", "https://lite.cnn.com", "https://www.rust-lang.org", "https://doc.rust-lang.org/book/",
    "https://www.python.org", "https://go.dev", "https://developer.mozilla.org/en-US/", "https://git-scm.com",
    "https://kubernetes.io", "https://en.m.wikipedia.org/wiki/Rust_(programming_language)", "https://hi.wikipedia.org",
    "https://html.duckduckgo.com/html/?q=rust+programming", "https://www.bing.com/search?q=rust+programming",
    "https://archive.org", "https://news.ycombinator.com", "https://lobste.rs", "https://www.bbc.com/news",
    "https://www.theguardian.com/international", "https://old.reddit.com", "https://github.com",
    "https://www.flipkart.com", "https://m.youtube.com", "https://www.google.com/search?q=rust+programming",
    "https://www.reddit.com", "https://x.com", "https://www.instagram.com", "https://www.ndtv.com",
    "https://timesofindia.indiatimes.com", "https://www.cricbuzz.com", "https://medium.com", "https://www.quora.com",
    "https://www.amazon.in", "https://stackoverflow.com/questions", "https://www.w3schools.com",
    "https://www.npmjs.com", "https://www.apple.com",
]

# The 20-site set: documentation, news, Indian sites, and two script-heavy apps
# (Reddit, Bing) so the mean is not only easy pages. No site Chrome is signed in to.
SITES_20 = [
    "https://example.com", "https://www.gnu.org", "https://www.rfc-editor.org", "https://www.sqlite.org",
    "https://lite.cnn.com", "https://www.rust-lang.org", "https://doc.rust-lang.org/book/", "https://go.dev",
    "https://developer.mozilla.org/en-US/", "https://git-scm.com", "https://kubernetes.io",
    "https://en.m.wikipedia.org/wiki/Rust_(programming_language)", "https://hi.wikipedia.org",
    "https://news.ycombinator.com", "https://lobste.rs", "https://www.bbc.com/news", "https://www.ndtv.com",
    "https://www.w3schools.com", "https://www.reddit.com", "https://www.bing.com/search?q=rust+programming",
]


def adb(*args, binary=False):
    out = subprocess.run([ADB, *args], capture_output=True, timeout=60)
    return out.stdout if binary else out.stdout.decode("utf-8", "replace")


def screencap(path):
    data = adb("exec-out", "screencap", "-p", binary=True)
    with open(path, "wb") as f:
        f.write(data)


def slug(url):
    s = re.sub(r"^https?://(www\.)?", "", url)
    return re.sub(r"[^a-zA-Z0-9]+", "_", s).strip("_")[:60]


def page_area(path, out_path, top, bottom):
    """Crops the status bar + browser toolbar and the gesture bar; resizes to 412 px wide
    (the harness viewport) so blocks line up with desktop runs."""
    from PIL import Image

    im = Image.open(path).convert("RGB")
    w, h = im.size
    page = im.crop((0, top, w, h - bottom))
    scale = 412 / w
    page = page.resize((412, round(page.height * scale)), Image.LANCZOS)
    page.save(out_path)


def toolbar_bottom(path, from_y=100, to_y=420):
    """First row below the toolbar: where the toolbar's flat colour ends (found by the
    run of rows with the toolbar colour)."""
    from PIL import Image

    im = Image.open(path).convert("RGB")
    w, _ = im.size
    px = im.load()

    def row_color(y):
        xs = [int(w * f) for f in (0.02, 0.5, 0.98)]
        return [px[x, y] for x in xs]

    ref = row_color(from_y)[0]
    y = from_y
    while y < to_y:
        c = row_color(y)
        if any(max(abs(a - b) for a, b in zip(ref, k)) > 18 for k in (c[0], c[2])):
            break
        y += 1
    return y


def score(ref, act, heat):
    out = subprocess.run([HARNESS, "compare", ref, act, heat], capture_output=True, text=True)
    m = re.search(r"content=([\d.]+) blocks=([\d.]+) pixels=([\d.]+)", out.stdout)
    return tuple(float(v) for v in m.groups()) if m else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--label", required=True)
    ap.add_argument("--only")
    ap.add_argument("--chrome-top", type=int, default=0, help="page starts at this y in Chrome shots (0 = detect)")
    ap.add_argument("--nirvana-top", type=int, default=0)
    ap.add_argument("--bottom", type=int, default=80)
    ap.add_argument("--sites", type=int, default=40, help="20 = the SITES_20 set")
    ap.add_argument("--chrome-wait", type=int, default=12, help="seconds before the Chrome screenshot")
    ap.add_argument("--nirvana-wait", type=int, default=25, help="seconds before the Nirvana screenshot")
    args = ap.parse_args()

    out_dir = os.path.join(ROOT, "harness", "phone", args.label)
    os.makedirs(out_dir, exist_ok=True)
    base = SITES_20 if args.sites == 20 else SITES
    sites = [s for s in base if not args.only or args.only in s]
    model = adb("shell", "getprop", "ro.product.model").strip()
    version = re.search(r"versionName=(\S+)", adb("shell", "dumpsys", "package", "com.nirvana.browser"))
    results = []
    for i, url in enumerate(sites):
        s = slug(url)
        raw_c, raw_n = os.path.join(out_dir, s + "-chrome-raw.png"), os.path.join(out_dir, s + "-nirvana-raw.png")
        adb("shell", "input", "keyevent", "KEYCODE_WAKEUP")
        adb("shell", "am", "start", "-a", "android.intent.action.VIEW", "-d", url,
            "-e", "com.android.browser.application_id", "nirvana-survey", "com.android.chrome")
        time.sleep(args.chrome_wait)
        screencap(raw_c)
        t0 = time.time()
        adb("logcat", "-c")
        adb("shell", "am", "start", "-a", "android.intent.action.VIEW", "-d", url, "-n", "com.nirvana.browser/.MainActivity")
        time.sleep(args.nirvana_wait)
        loads = re.findall(r"NirvanaLoad.*?ms=(\d+)", adb("logcat", "-d", "-s", "NirvanaLoad:I"))
        load_ms = int(loads[-1]) if loads else None
        screencap(raw_n)
        ct = args.chrome_top or toolbar_bottom(raw_c)
        nt = args.nirvana_top or toolbar_bottom(raw_n)
        pc, pn = os.path.join(out_dir, s + "-chrome.png"), os.path.join(out_dir, s + "-nirvana.png")
        page_area(raw_c, pc, ct, args.bottom)
        page_area(raw_n, pn, nt, args.bottom)
        os.remove(raw_c)
        os.remove(raw_n)
        sc = score(pc, pn, os.path.join(out_dir, s + "-diff.png"))
        row = {"url": url, "slug": s, "content": sc[0] if sc else None, "blocks": sc[1] if sc else None,
               "pixels": sc[2] if sc else None, "nirvana_load_ms": load_ms}
        results.append(row)
        print(f"[{i + 1}/{len(sites)}] {url}: {sc} load={load_ms} ms", flush=True)

    ok = [r for r in results if r["content"] is not None]
    mean = lambda k: round(sum(r[k] for r in ok) / len(ok), 2) if ok else 0
    summary = {"label": args.label, "time": int(time.time()), "device": model,
               "app_version": version.group(1) if version else "?", "sites": len(ok),
               "content": mean("content"), "blocks": mean("blocks"), "pixels": mean("pixels"), "results": results}
    with open(os.path.join(out_dir, "results.json"), "w", encoding="utf-8") as f:
        json.dump(summary, f, indent=1)
    hist = os.path.join(ROOT, "harness", "phone", "history.csv")
    new = not os.path.exists(hist)
    with open(hist, "a", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        if new:
            w.writerow(["time", "label", "device", "app_version", "sites", "content", "blocks", "pixels"])
        w.writerow([summary["time"], args.label, model, summary["app_version"], len(ok),
                    summary["content"], summary["blocks"], summary["pixels"]])
    print(f"overall content {summary['content']} | blocks {summary['blocks']} | pixels {summary['pixels']} | {len(ok)} sites")


if __name__ == "__main__":
    sys.exit(main())
