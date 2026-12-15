"""Generates the Nirvana alpaca logo (a geometric side profile) for every place it appears.

One geometry (a 108x108 grid, the Android adaptive-icon canvas), written out as:
  - Android adaptive icon: foreground, background, monochrome (themed icons);
  - the legacy launcher icon and the in-app emblem (a full rounded tile);
  - the notification small icon (white silhouette);
  - logo.svg for the README and the website.

Run from the repository root: python tools/make_logo.py
"""

import os

RES = os.path.join("android", "app", "src", "main", "res")
DOCS = os.path.join("docs", "images")

TILE = ("#1B1F5C", "#070818")  # top-left, bottom-right
GLOW = "#6366F1"
# The mark: cyan at the ear tip, through indigo, to violet at the base of the neck.
MARK = [(0, "#A5F3FC"), (0.45, "#818CF8"), (1, "#A855F7")]
DX = -3.5  # the profile faces right; this centres its weight on the tile
SCALE = 1.1  # drawn on a smaller sketch grid, scaled about (54, 60)


def pt(x, y):
    return 54 + (x - 54) * SCALE + DX, 60 + (y - 60) * SCALE


# ---- geometry -----------------------------------------------------------------------

def ellipse(cx, cy, rx, ry=None):
    ry = rx if ry is None else ry
    return f"M{cx - rx:.2f},{cy:.2f}a{rx:.2f},{ry:.2f} 0,1 0,{2 * rx:.2f},0a{rx:.2f},{ry:.2f} 0,1 0,{-2 * rx:.2f},0z"


def tile_path(inset, radius):
    s, r = 108 - 2 * inset, radius
    return (
        f"M{inset + r:.2f},{inset:.2f}h{s - 2 * r:.2f}a{r:.2f},{r:.2f} 0,0 1,{r:.2f},{r:.2f}v{s - 2 * r:.2f}"
        f"a{r:.2f},{r:.2f} 0,0 1,{-r:.2f},{r:.2f}h{-(s - 2 * r):.2f}a{r:.2f},{r:.2f} 0,0 1,{-r:.2f},{-r:.2f}"
        f"v{-(s - 2 * r):.2f}a{r:.2f},{r:.2f} 0,0 1,{r:.2f},{-r:.2f}z"
    )


def path(cmds):
    """cmds: (letter, [(x, y), ...]); every point is shifted by DX."""
    out = []
    for letter, pts in cmds:
        out.append(letter + " ".join("{:.2f},{:.2f}".format(*pt(x, y)) for x, y in pts))
    return " ".join(out) + "Z"


def profile(bottom):
    """The alpaca in side profile: one closed outline, wool scallops down the back of the
    head and neck, the eye cut out of it."""
    outline = path([
        ("M", [(64, bottom)]),
        ("C", [(57, 94), (52.5, 88), (52.5, 78)]),      # chest
        ("C", [(52.5, 70), (54, 62), (58, 58)]),        # throat
        ("C", [(61, 55), (66, 55.5), (71, 55)]),        # jaw
        ("C", [(76, 54.5), (79, 51), (78, 47.5)]),      # muzzle
        ("C", [(77, 44.5), (73, 42.5), (68, 41.5)]),    # nose bridge
        ("C", [(64, 40.5), (61, 38.5), (60.5, 35)]),    # forehead
        ("C", [(60, 31), (59.5, 26), (61.5, 20.5)]),    # ear, front edge
        ("C", [(56.5, 23), (54.5, 28), (54, 33)]),      # ear, back edge
        ("Q", [(51, 28.5), (47.5, 32.5)]),              # topknot
        ("Q", [(42.5, 32), (42, 37.5)]),
        ("Q", [(37.5, 39.5), (39, 45)]),
        ("Q", [(35, 48), (37.5, 53)]),
        ("Q", [(34.5, 57), (37.5, 61.5)]),
        ("Q", [(35, 66), (37.5, 70)]),
        ("C", [(37, 80), (35, 92), (31, bottom)]),      # back of the neck
    ])
    ex, ey = pt(67.5, 46.5)
    return outline + ellipse(ex, ey, 1.7 * SCALE, 2.0 * SCALE)


def far_ear():
    return path([("M", [(51.5, 34)]), ("C", [(50.5, 29.5), (51.5, 25), (54.5, 22)]), ("C", [(56, 26), (56, 30), (55.5, 34.5)])])


def mark_gradient():
    return ("linear", (64 + DX, 16, 44 + DX, 104), [(o, c, 1.0) for o, c in MARK])


def alpaca(bottom):
    return [
        (far_ear(), ("linear", (*pt(54, 22), *pt(54, 34)), [(0, "#67E8F9", 0.55), (1, "#6366F1", 0.55)])),
        (profile(bottom), mark_gradient()),
    ]


def silhouette(bottom):
    """White, for monochrome uses: themed launcher icons and the notification icon."""
    return [(far_ear(), ("solid", "#FFFFFF", 0.6)), (profile(bottom), ("solid", "#FFFFFF", 1.0))]


def background(tile):
    return [
        (tile, ("linear", (0, 0, 108, 108), [(0, TILE[0], 1.0), (1, TILE[1], 1.0)])),
        (ellipse(54, 50, 40), ("radial", (54, 50, 40), [(0, GLOW, 0.55), (0.6, GLOW, 0.15), (1, GLOW, 0.0)])),
    ]


# ---- Android vector drawables ------------------------------------------------------

def argb(color, alpha):
    return f"#{round(alpha * 255):02X}{color[1:]}"


def android_shape(path, fill):
    kind = fill[0]
    if kind in ("solid", "evenodd"):
        return f'        <path android:fillColor="{argb(fill[1], fill[2])}" android:fillType="evenOdd" android:pathData="{path}" />'
    items = "".join(
        f'\n                    <item android:offset="{o}" android:color="{argb(c, a)}" />' for o, c, a in fill[2]
    )
    if kind == "linear":
        x0, y0, x1, y1 = fill[1]
        attrs = f'android:type="linear" android:startX="{x0}" android:startY="{y0}" android:endX="{x1}" android:endY="{y1}"'
    else:
        cx, cy, r = fill[1]
        attrs = f'android:type="radial" android:centerX="{cx}" android:centerY="{cy}" android:gradientRadius="{r}"'
    return f"""        <path android:fillType="evenOdd" android:pathData="{path}">
            <aapt:attr name="android:fillColor">
                <gradient {attrs}>{items}
                </gradient>
            </aapt:attr>
        </path>"""


def android_vector(shapes, size_dp=108, scale=1.0, dy=0.0, clip=None):
    body = "\n".join(android_shape(p, f) for p, f in shapes)
    if clip:
        body = f'        <clip-path android:pathData="{clip}" />\n' + body
    return f"""<?xml version="1.0" encoding="utf-8"?>
<!-- Generated by tools/make_logo.py: the Nirvana alpaca. Edit the script, not this file. -->
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:aapt="http://schemas.android.com/aapt"
    android:width="{size_dp}dp"
    android:height="{size_dp}dp"
    android:viewportWidth="108"
    android:viewportHeight="108">
    <group android:scaleX="{scale}" android:scaleY="{scale}" android:pivotX="54" android:pivotY="54" android:translateY="{dy}">
{body}
    </group>
</vector>
"""


# ---- SVG ----------------------------------------------------------------------------

def svg_shapes(shapes):
    defs, out = [], []
    for i, (path, fill) in enumerate(shapes):
        kind = fill[0]
        if kind in ("solid", "evenodd"):
            out.append(f'<path d="{path}" fill="{fill[1]}" fill-opacity="{fill[2]}" fill-rule="evenodd"/>')
            continue
        stops = "".join(f'<stop offset="{o}" stop-color="{c}" stop-opacity="{a}"/>' for o, c, a in fill[2])
        if kind == "linear":
            x0, y0, x1, y1 = fill[1]
            defs.append(f'<linearGradient id="g{i}" gradientUnits="userSpaceOnUse" x1="{x0}" y1="{y0}" x2="{x1}" y2="{y1}">{stops}</linearGradient>')
        else:
            cx, cy, r = fill[1]
            defs.append(f'<radialGradient id="g{i}" gradientUnits="userSpaceOnUse" cx="{cx}" cy="{cy}" r="{r}">{stops}</radialGradient>')
        out.append(f'<path d="{path}" fill="url(#g{i})" fill-rule="evenodd"/>')
    return defs, out


def svg(shapes, size=512, clip=None):
    defs, out = svg_shapes(shapes)
    if clip:
        defs.append(f'<clipPath id="clip"><path d="{clip}"/></clipPath>')
        out = ['<g clip-path="url(#clip)">'] + out + ["</g>"]
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108" width="{size}" height="{size}" role="img" aria-label="Nirvana">'
        f'<defs>{"".join(defs)}</defs>{"".join(out)}</svg>\n'
    )


# ---- output -------------------------------------------------------------------------

# The adaptive icon's mask keeps the middle 72dp, and launchers may crop to a 66dp circle:
# the alpaca is scaled into that and nudged down so the ears clear the top.
ADAPTIVE_SCALE, ADAPTIVE_DY = 0.84, 3.0


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    print("wrote", path)


def main():
    d = os.path.join(RES, "drawable")
    write(os.path.join(d, "ic_launcher_foreground.xml"), android_vector(alpaca(112), scale=ADAPTIVE_SCALE, dy=ADAPTIVE_DY))
    write(os.path.join(d, "ic_launcher_monochrome.xml"), android_vector(silhouette(112), scale=ADAPTIVE_SCALE, dy=ADAPTIVE_DY))
    write(os.path.join(d, "ic_launcher_background.xml"), android_vector(background("M0,0h108v108h-108z")))
    write(os.path.join(d, "ic_stat_nirvana.xml"), android_vector(silhouette(96), size_dp=24, scale=1.15, dy=-4))
    clip = tile_path(4, 24)
    tile = background(clip) + alpaca(112)
    for path in (os.path.join(d, "ic_launcher.xml"), os.path.join(RES, "mipmap", "ic_launcher.xml"),
                 os.path.join(RES, "mipmap", "ic_launcher_round.xml")):
        write(path, android_vector(tile, clip=clip))
    write(os.path.join(d, "ic_nirvana_emblem.xml"), android_vector(tile, size_dp=40, clip=clip))
    write(os.path.join(DOCS, "logo.svg"), svg(tile, clip=clip))



if __name__ == "__main__":
    main()
