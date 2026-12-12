"""Draws the README hero and architecture diagram: flat, light, black text, no numbers that
could go stale. Third-party crates are named on the diagram (read from Cargo metadata) so
the picture never claims more than the code does.

Run from the repository root:  python scripts/gen_readme_art.py
"""

import json
import os
import subprocess
import sys
from html import escape

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from chart_style import BORDER, FONT, INK, INK2, SERIES  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "docs", "assets")
WASH = "#f2f7fd"


def svg(width, height, title, body):
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" '
        f'role="img" aria-label="{escape(title)}" font-family="{FONT}">\n<title>{escape(title)}</title>\n'
        f'<defs><marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto">'
        f'<path d="M0,0 L10,5 L0,10 z" fill="{INK2}"/></marker></defs>\n'
        f'<rect x="0.5" y="0.5" width="{width - 1}" height="{height - 1}" rx="14" fill="#ffffff" stroke="{BORDER}"/>\n'
        f"{body}\n</svg>\n"
    )


def hero():
    w, h = 1200, 380
    stages = [
        ("bytes", "nirvana_net"), ("HTML", "nirvana_html"), ("DOM", "nirvana_dom"), ("CSS", "nirvana_style"),
        ("JS", "priti12"), ("layout", "nirvana_layout"), ("paint", "nirvana_gfx"), ("pixels", "nirvana_gpu"),
    ]
    out = [
        f'<text x="64" y="118" font-size="72" font-weight="700" letter-spacing="-2" fill="{INK}">Nirvana</text>',
        f'<text x="64" y="166" font-size="24" fill="{INK}">A browser engine written from scratch in Rust.</text>',
        f'<text x="64" y="198" font-size="17" fill="{INK2}">Its own HTML parser, CSS engine, layout, JavaScript VM and Vulkan renderer, '
        f'in an Android app. No WebView, no Chromium.</text>',
    ]
    x0, y, box_w, gap = 64, 262, 118, 16
    for i, (stage, crate) in enumerate(stages):
        x = x0 + i * (box_w + gap)
        out.append(f'<rect x="{x}" y="{y}" width="{box_w}" height="52" rx="8" fill="{WASH}" stroke="{SERIES}" stroke-width="1.2"/>')
        out.append(f'<text x="{x + box_w / 2}" y="{y + 32}" font-size="17" font-weight="600" text-anchor="middle" fill="{INK}">{escape(stage)}</text>')
        out.append(f'<text x="{x + box_w / 2}" y="{y + 76}" font-size="12.5" text-anchor="middle" fill="{INK2}">{escape(crate)}</text>')
        if i + 1 < len(stages):
            out.append(f'<line x1="{x + box_w + 2}" y1="{y + 26}" x2="{x + box_w + gap - 2}" y2="{y + 26}" stroke="{INK2}" stroke-width="1.4" marker-end="url(#arrow)"/>')
    return svg(w, h, "Nirvana: a browser engine written from scratch in Rust", "\n".join(out))


def third_party():
    meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT,
                                     capture_output=True, text=True, check=True).stdout)
    deps = {}
    for p in meta["packages"]:
        names = sorted({d.get("rename") or d["name"] for d in p["dependencies"] if d.get("path") is None and d["kind"] is None})
        deps[p["name"]] = [n.replace("sqzer-", "") for n in names]
    return deps


def architecture():
    deps = third_party()
    columns = [
        ("Network", [
            ("nirvana_net", "HTTP/1.1, HTTP/2, WebSocket, cookies"),
            ("nirvana_url", "WHATWG URL parsing"),
            ("nirvana_core", "Brotli + DEFLATE decoders, geometry, colour"),
            ("nirvana_adblock", "ABP/uBlock network + cosmetic filters"),
        ]),
        ("Parse and style", [
            ("nirvana_html", "WHATWG tokenizer + tree builder"),
            ("nirvana_dom", "arena DOM, shadow DOM, slots"),
            ("nirvana_css", "CSS syntax, selectors, media queries"),
            ("nirvana_style", "cascade, var(), calc(), @layer"),
        ]),
        ("Layout and script", [
            ("nirvana_layout", "block, inline, flex, grid, table, RTL"),
            ("priti12", "own ECMAScript bytecode VM + GC"),
            ("nirvana_js", "DOM + Web API bindings for priti12"),
            ("nirvana_font", "font matching, WOFF/WOFF2, fallback"),
        ]),
        ("Paint and app", [
            ("nirvana_gfx", "display list, SVG, PNG/JPEG/WebP/GIF"),
            ("nirvana_gpu", "Vulkan renderer, offscreen layers"),
            ("nirvana_shader", "GLSL → SPIR-V build step"),
            ("nirvana_android", "JNI bridge, tabs, input; Kotlin app"),
        ]),
    ]
    w, col_w, gap, top, box_h = 1200, 264, 24, 116, 104
    h = top + 4 * (box_h + 14) + 64
    out = [
        f'<text x="48" y="52" font-size="24" font-weight="700" fill="{INK}">How a page moves through the engine</text>',
        f'<text x="48" y="80" font-size="14" fill="{INK2}">17 Rust crates and a Kotlin Android app. Grey lines name the outside libraries each crate uses at runtime.</text>',
    ]
    for c, (name, crates) in enumerate(columns):
        x = 48 + c * (col_w + gap)
        out.append(f'<text x="{x}" y="{top - 8}" font-size="14" font-weight="650" fill="{SERIES}">{escape(name)}</text>')
        for r, (crate, what) in enumerate(crates):
            y = top + r * (box_h + 14)
            out.append(f'<rect x="{x}" y="{y}" width="{col_w}" height="{box_h}" rx="8" fill="{WASH}" stroke="#d5e3f5"/>')
            out.append(f'<text x="{x + 14}" y="{y + 26}" font-size="15" font-weight="650" fill="{INK}">{escape(crate)}</text>')
            out.append(f'<text x="{x + 14}" y="{y + 50}" font-size="12.5" fill="{INK}">{escape(what)}</text>')
            used = deps.get(crate, [])
            text = ("uses " + ", ".join(used)) if used else "no outside runtime crates"
            lines, line = [], ""
            for word in text.split(" "):
                if len(line) + len(word) > 42:
                    lines.append(line)
                    line = ""
                line = f"{line} {word}".strip()
            lines.append(line)
            for k, part in enumerate(lines[:2]):
                out.append(f'<text x="{x + 14}" y="{y + 74 + k * 15}" font-size="11.5" fill="{INK2}">{escape(part)}</text>')
        if c < 3:
            ax = x + col_w + 3
            out.append(f'<line x1="{ax}" y1="{top + 2 * (box_h + 14) - 7}" x2="{ax + gap - 6}" y2="{top + 2 * (box_h + 14) - 7}" '
                       f'stroke="{INK2}" stroke-width="1.4" marker-end="url(#arrow)"/>')
    out.append(f'<text x="48" y="{h - 26}" font-size="12" fill="{INK2}">AVIF, JPEG XL and TIFF decoding use rav1d, jxl-oxide and tiff; '
               f'shaping uses rustybuzz; tiny-skia rasterises the CPU path. Everything else above is this repository.</text>')
    return svg(w, h, "Nirvana engine architecture", "\n".join(out))


def main():
    open(os.path.join(OUT, "nirvana-hero.svg"), "w", encoding="utf-8").write(hero())
    open(os.path.join(OUT, "nirvana-architecture.svg"), "w", encoding="utf-8").write(architecture())
    print("wrote hero + architecture")


if __name__ == "__main__":
    main()
