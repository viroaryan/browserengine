"""Shared look for every README chart: flat, light, minimal, black text.

One hue does the data's job (#257de0); a neutral grey marks the earlier run when a chart
compares two. No gradients, no shadows, no traffic-light colours. Each mark carries a
<title> so hovering it in a browser shows the exact value.
"""

from html import escape

FONT = "'Inter','Segoe UI',system-ui,-apple-system,Helvetica,Arial,sans-serif"
SURFACE = "#ffffff"
BORDER = "#e6e6e6"
INK = "#000000"
INK2 = "#4d4d4d"
GRID = "#eeeeee"
AXIS = "#bdbdbd"
SERIES = "#257de0"
BEFORE = "#b8b8b8"


def doc(width, height, title, body):
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
        f'viewBox="0 0 {width} {height}" role="img" aria-label="{escape(title)}" font-family="{FONT}">\n'
        f"<title>{escape(title)}</title>\n"
        f'<rect x="0.5" y="0.5" width="{width - 1}" height="{height - 1}" rx="12" fill="{SURFACE}" stroke="{BORDER}"/>\n'
        f"{body}\n</svg>\n"
    )


def heading(title, subtitle, x=32):
    return (
        f'<text x="{x}" y="44" font-size="20" font-weight="650" fill="{INK}">{escape(title)}</text>\n'
        f'<text x="{x}" y="68" font-size="13" fill="{INK2}">{escape(subtitle)}</text>'
    )


def footnote(text, y, x=32):
    return f'<text x="{x}" y="{y}" font-size="11.5" fill="{INK2}">{escape(text)}</text>'


def hbar(x, y, w, h, fill, tip):
    """Horizontal bar anchored on the baseline, 4px rounded at the data end."""
    if w <= 0.5:
        return ""
    r = min(4.0, w / 2, h / 2)
    return (
        f'<path d="M{x:.1f},{y:.1f} H{x + w - r:.1f} Q{x + w:.1f},{y:.1f} {x + w:.1f},{y + r:.1f} '
        f'V{y + h - r:.1f} Q{x + w:.1f},{y + h:.1f} {x + w - r:.1f},{y + h:.1f} H{x:.1f} Z" fill="{fill}">'
        f"<title>{escape(tip)}</title></path>"
    )


def legend(items, x, y):
    """[(label, colour)] as small squares with black labels."""
    out = []
    for label, colour in items:
        out.append(f'<rect x="{x}" y="{y - 9}" width="10" height="10" rx="2" fill="{colour}"/>')
        out.append(f'<text x="{x + 16}" y="{y}" font-size="12" fill="{INK}">{escape(label)}</text>')
        x += 26 + len(label) * 6.8
    return "\n".join(out)


def x_ticks(ticks, left, scale, top, bottom, fmt=lambda t: f"{t:g}"):
    out = []
    for t in ticks:
        x = left + t * scale
        out.append(
            f'<line x1="{x:.1f}" y1="{top}" x2="{x:.1f}" y2="{bottom}" stroke="{AXIS if t == 0 else GRID}" stroke-width="1"/>'
        )
        out.append(f'<text x="{x:.1f}" y="{bottom + 18}" font-size="11.5" text-anchor="middle" fill="{INK2}">{escape(fmt(t))}</text>')
    return "\n".join(out)


def bar_chart(title, subtitle, rows, max_x, ticks, note, fmt_value, fmt_tick=lambda t: f"{t:g}", ref=None, label_w=230):
    """rows: [(label, value, tip)] sorted as they should be drawn."""
    width, left, row_h, top = 920, label_w, 26, 104
    right = width - 110
    scale = (right - left) / max_x
    bottom = top + row_h * len(rows)
    height = bottom + 64
    out = [heading(title, subtitle), x_ticks(ticks, left, scale, top - 6, bottom, fmt_tick)]
    if ref is not None:
        rx = left + ref[0] * scale
        out.append(f'<line x1="{rx:.1f}" y1="{top - 10}" x2="{rx:.1f}" y2="{bottom}" stroke="{INK}" stroke-width="1" stroke-dasharray="3 3"/>')
        out.append(f'<text x="{rx + 5:.1f}" y="{top - 12}" font-size="11.5" fill="{INK}">{escape(ref[1])}</text>')
    for i, (label, value, tip) in enumerate(rows):
        y = top + i * row_h
        w = min(value, max_x) * scale
        out.append(f'<text x="{left - 12}" y="{y + 15}" font-size="12.5" text-anchor="end" fill="{INK}">{escape(label)}</text>')
        out.append(hbar(left, y + 4, w, 15, SERIES, tip))
        more = " ›" if value > max_x else ""
        out.append(f'<text x="{left + w + 8:.1f}" y="{y + 15}" font-size="12" font-weight="600" fill="{INK}">{escape(fmt_value(value))}{more}</text>')
    out.append(footnote(note, height - 22))
    return doc(width, height, title, "\n".join(out))
