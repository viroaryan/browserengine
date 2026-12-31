#!/usr/bin/env python3
"""Builds the fixed page-load benchmark corpus in bench/pageload/corpus/.

Real sites cannot be fetched from the build machines, so the corpus is a set of pages
shaped after real ones: the element counts, stylesheet sizes, script sizes and image
counts sit near the HTTP Archive mobile medians (about 1,000 to 2,500 elements, 50 to
150 KB of CSS, a few hundred KB of JavaScript, 20 to 60 images, a few web fonts). Every page
links its CSS, scripts and images as separate files so the network stage is measured
too when the corpus is served over HTTP (see run.sh).

The output is deterministic: the same script on the same Pillow version writes the same
bytes, and manifest.txt lists a SHA-256 per file so a changed corpus is easy to spot.

Usage: python3 bench/pageload/make_corpus.py
"""

import hashlib
import io
import os
import random
import shutil

from PIL import Image, ImageDraw

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "corpus")
REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
# Web fonts: the app's own Geist faces (OFL), served as the pages' @font-face files, as
# most real pages load three or four web font files.
FONT_DIR = os.path.join(REPO, "android", "app", "src", "main", "res", "font")


def web_fonts(site, weights):
    """Copies Geist faces into the site and returns the @font-face rules."""
    rules = []
    for w, name in weights:
        with open(os.path.join(FONT_DIR, f"geist_{name}.ttf"), "rb") as f:
            write(f"{site}/fonts/geist-{name}.ttf", f.read())
        rules.append(
            f"@font-face{{font-family:'Geist';font-weight:{w};font-style:normal;font-display:swap;"
            f"src:url(../fonts/geist-{name}.ttf) format('truetype')}}"
        )
    return "\n".join(rules) + "\nbody{font-family:Geist,Roboto,system-ui,sans-serif}\n"

WORDS = (
    "india market policy cricket weather launch review science health travel music video "
    "design system network future global report budget energy climate startup mobile "
    "android screen pixel stream series season player monsoon election festival railway "
    "metro city village farmer student teacher doctor engineer bank price phone camera "
    "battery charging update release feature privacy security cloud server browser engine"
).split()


def words(rng, n):
    return " ".join(rng.choice(WORDS) for _ in range(n))


def title(rng, n):
    w = words(rng, n)
    return w[:1].upper() + w[1:]


def write(path, data):
    full = os.path.join(ROOT, path)
    os.makedirs(os.path.dirname(full), exist_ok=True)
    mode = "wb" if isinstance(data, bytes) else "w"
    with open(full, mode, **({} if mode == "wb" else {"encoding": "utf-8"})) as f:
        f.write(data)


def jpeg(rng, w, h):
    """A small photo-like JPEG: a gradient sky, hills and a few blobs."""
    img = Image.new("RGB", (w, h))
    d = ImageDraw.Draw(img)
    top = (rng.randrange(60, 200), rng.randrange(60, 200), rng.randrange(120, 255))
    bot = (rng.randrange(0, 120), rng.randrange(40, 160), rng.randrange(0, 120))
    for y in range(h):
        t = y / max(1, h - 1)
        d.line([(0, y), (w, y)], fill=tuple(int(top[i] * (1 - t) + bot[i] * t) for i in range(3)))
    for _ in range(6):
        x, y, r = rng.randrange(w), rng.randrange(h), rng.randrange(8, max(9, h // 3))
        d.ellipse([x - r, y - r, x + r, y + r], fill=(rng.randrange(256), rng.randrange(256), rng.randrange(256)))
    buf = io.BytesIO()
    img.save(buf, "JPEG", quality=72, optimize=False, progressive=False)
    return buf.getvalue()


def png_icon(rng, s):
    img = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    c = (rng.randrange(256), rng.randrange(256), rng.randrange(256), 255)
    d.rounded_rectangle([1, 1, s - 2, s - 2], radius=s // 4, fill=c)
    d.ellipse([s // 4, s // 4, 3 * s // 4, 3 * s // 4], fill=(255, 255, 255, 230))
    buf = io.BytesIO()
    img.save(buf, "PNG", optimize=False)
    return buf.getvalue()


# ---------------------------------------------------------------- stylesheets


def utility_css(rng, extra_rules):
    """A design-system sheet: reset, custom properties, components, utilities in the
    style of Tailwind/Bootstrap builds, media queries and pseudo-classes."""
    out = [
        ":root{--brand:#1a73e8;--brand-dark:#174ea6;--ink:#202124;--muted:#5f6368;--line:#dadce0;"
        "--bg:#fff;--card:#fff;--gap:12px;--radius:10px;--shadow:0 1px 2px rgba(60,64,67,.3),0 1px 3px 1px rgba(60,64,67,.15);"
        "--font:Roboto,'Noto Sans',system-ui,-apple-system,sans-serif}",
        "*,*::before,*::after{box-sizing:border-box}",
        "html{-webkit-text-size-adjust:100%;line-height:1.5}",
        "body{margin:0;font-family:var(--font);color:var(--ink);background:var(--bg)}",
        "img,svg,video{display:block;max-width:100%;height:auto}",
        "a{color:var(--brand);text-decoration:none}a:hover{text-decoration:underline}",
        "button{font:inherit;cursor:pointer}",
        ".container{max-width:1200px;margin:0 auto;padding:0 16px}",
        ".site-header{position:sticky;top:0;z-index:50;display:flex;align-items:center;gap:var(--gap);"
        "height:56px;padding:0 16px;background:rgba(255,255,255,.95);border-bottom:1px solid var(--line)}",
        ".site-header .logo{font-weight:700;font-size:20px;letter-spacing:-.02em;color:var(--ink)}",
        ".site-nav{display:flex;gap:4px;overflow-x:auto;white-space:nowrap;scrollbar-width:none}",
        ".site-nav a{padding:6px 10px;border-radius:999px;color:var(--muted);font-size:14px}",
        ".site-nav a.active,.site-nav a:hover{background:#e8f0fe;color:var(--brand)}",
        ".btn{display:inline-flex;align-items:center;justify-content:center;gap:6px;padding:8px 16px;"
        "border:1px solid transparent;border-radius:999px;background:var(--brand);color:#fff;font-weight:500}",
        ".btn:hover{background:var(--brand-dark)}.btn-outline{background:transparent;color:var(--brand);border-color:var(--line)}",
        ".card{display:flex;flex-direction:column;background:var(--card);border-radius:var(--radius);"
        "box-shadow:var(--shadow);overflow:hidden}",
        ".card-media{aspect-ratio:16/9;object-fit:cover;width:100%;background:#eee}",
        ".card-body{padding:12px;display:flex;flex-direction:column;gap:6px}",
        ".card-title{margin:0;font-size:16px;line-height:1.35;font-weight:600;display:-webkit-box;"
        "-webkit-line-clamp:3;-webkit-box-orient:vertical;overflow:hidden}",
        ".card-meta{font-size:12px;color:var(--muted);display:flex;gap:8px;align-items:center}",
        ".badge{display:inline-block;padding:2px 8px;border-radius:4px;font-size:11px;font-weight:700;"
        "text-transform:uppercase;background:#fce8e6;color:#c5221f}",
        ".grid{display:grid;gap:16px;grid-template-columns:repeat(auto-fill,minmax(280px,1fr))}",
        ".row{display:flex;flex-wrap:wrap;margin:0 -8px}.col{flex:1 1 0;padding:0 8px}",
        ".sidebar{flex:0 0 300px}",
        ".footer{margin-top:48px;padding:32px 16px;background:#f1f3f4;color:var(--muted);font-size:13px}",
        ".footer ul{list-style:none;padding:0;columns:2}",
        ".avatar{width:40px;height:40px;border-radius:50%;object-fit:cover;flex:none}",
        ".visually-hidden{position:absolute!important;width:1px;height:1px;overflow:hidden;clip:rect(0 0 0 0)}",
        "@media (max-width:768px){.sidebar{display:none}.grid{grid-template-columns:1fr 1fr}.site-nav a{font-size:13px}}",
        "@media (max-width:480px){.grid{grid-template-columns:1fr}.card-title{font-size:15px}}",
        "@media (prefers-color-scheme:dark){:root{--x-dark:1}}",
    ]
    # Utility classes: spacing, colours, typography, flex helpers (most never match,
    # as in real builds where a page uses a small part of the framework).
    sides = {"": "", "t": "-top", "b": "-bottom", "l": "-left", "r": "-right"}
    for prop, p in (("m", "margin"), ("p", "padding")):
        for s, side in sides.items():
            for n in range(0, 13):
                out.append(f".{prop}{s}-{n}{{{p}{side}:{n * 4}px}}")
        for n in range(0, 13):
            out.append(f".{prop}x-{n}{{{p}-left:{n * 4}px;{p}-right:{n * 4}px}}")
            out.append(f".{prop}y-{n}{{{p}-top:{n * 4}px;{p}-bottom:{n * 4}px}}")
    palette = ["red", "orange", "amber", "yellow", "lime", "green", "teal", "cyan", "blue", "indigo", "violet", "pink", "gray"]
    for name in palette:
        for shade in (50, 100, 200, 300, 400, 500, 600, 700, 800, 900):
            c = f"#{rng.randrange(0x1000000):06x}"
            out.append(f".text-{name}-{shade}{{color:{c}}}")
            out.append(f".bg-{name}-{shade}{{background-color:{c}}}")
            out.append(f".border-{name}-{shade}{{border-color:{c}}}")
            out.append(f".hover\\:bg-{name}-{shade}:hover{{background-color:{c}}}")
    for n in (10, 11, 12, 13, 14, 15, 16, 18, 20, 24, 28, 32, 40, 48):
        out.append(f".text-{n}{{font-size:{n}px}}")
    for k, v in (("flex", "display:flex"), ("block", "display:block"), ("hidden", "display:none"),
                 ("inline-flex", "display:inline-flex"), ("items-center", "align-items:center"),
                 ("justify-between", "justify-content:space-between"), ("flex-col", "flex-direction:column"),
                 ("flex-wrap", "flex-wrap:wrap"), ("grow", "flex-grow:1"), ("truncate", "overflow:hidden;text-overflow:ellipsis;white-space:nowrap"),
                 ("font-bold", "font-weight:700"), ("font-medium", "font-weight:500"), ("rounded", "border-radius:6px"),
                 ("rounded-full", "border-radius:9999px"), ("shadow", "box-shadow:var(--shadow)"), ("relative", "position:relative"),
                 ("absolute", "position:absolute"), ("sticky", "position:sticky"), ("w-full", "width:100%"), ("h-full", "height:100%")):
        out.append(f".{k}{{{v}}}")
        for bp, w in (("sm", 640), ("md", 768), ("lg", 1024)):
            out.append(f"@media (min-width:{w}px){{.{bp}\\:{k}{{{v}}}}}")
    # Component rules with descendant and attribute selectors, like site-specific CSS.
    for i in range(extra_rules):
        a, b = rng.randrange(400), rng.randrange(400)
        kind = i % 6
        if kind == 0:
            sel = f".c{a} .c{b} > a"
        elif kind == 1:
            sel = f"[data-c{a}=\"v{b}\"] .t{b}"
        elif kind == 2:
            sel = f".c{a}:not(.c{b}) li:nth-child(2n+1)"
        elif kind == 3:
            sel = f"#m{a} .c{b}::before"
        elif kind == 4:
            sel = f".c{a}.is-open .c{b}:hover"
        else:
            sel = f"article.c{a} h3 + p"
        out.append(
            f"{sel}{{color:#{rng.randrange(0x1000000):06x};padding:{rng.randrange(20)}px {rng.randrange(20)}px;"
            f"border-radius:{rng.randrange(12)}px;transition:opacity .{rng.randrange(1, 9)}s ease}}"
        )
    return "\n".join(out) + "\n"


# ---------------------------------------------------------------- scripts


def bundle_js(rng, functions, name):
    """A large minified-looking bundle: many small module functions registered in a
    table, the way webpack/rollup output looks; only a few run at start-up."""
    out = [f"/* {name} bundle */", "(function(){'use strict';var M={},C={};"]
    for i in range(functions):
        a, b = rng.randrange(1000), rng.randrange(1000)
        k = i % 5
        if k == 0:
            body = f"var r=[];for(var i=0;i<n;i++){{r.push((i*{a})%{b + 1})}}return r"
        elif k == 1:
            body = f"return Object.keys(o||{{}}).map(function(k){{return k+'={a}'}}).join('&')"
        elif k == 2:
            body = f"var s='';for(var k in o){{if(o.hasOwnProperty(k))s+=k}}return s.length+{b}"
        elif k == 3:
            body = f"return String(n).replace(/(\\d)(?=(\\d{{3}})+$)/g,'$1,')+'{a}'"
        else:
            body = f"return typeof o==='object'&&o!==null?JSON.stringify(o).length:{a}"
        out.append(f"M[{i}]=function(n,o){{{body}}};")
    out.append(
        "function req(i){if(C[i])return C[i];var f=M[i];C[i]={v:f?f(8,{a:1,b:2}):0};return C[i]}"
        f"for(var i=0;i<{min(functions, 60)};i++)req(i);"
        f"window.__bundle_{name}=Object.keys(C).length;}})();"
    )
    return "\n".join(out) + "\n"


HYDRATE_JS = r"""
(function(){
  // Hydration-style start-up: walk the server-rendered cards, attach handlers,
  // compute relative times and mark lazy images, then update a few counters.
  var cards = document.querySelectorAll('.card');
  var now = Date.UTC(2026, 11, 31, 6, 0, 0);
  for (var i = 0; i < cards.length; i++) {
    var c = cards[i];
    c.addEventListener('click', function(){ this.classList.toggle('is-open'); });
    var t = c.querySelector('time');
    if (t) {
      var d = Date.parse(t.getAttribute('datetime'));
      var h = Math.max(1, Math.round((now - d) / 3600000));
      t.textContent = h < 24 ? h + 'h ago' : Math.round(h / 24) + 'd ago';
    }
    if (i > 8) { var img = c.querySelector('img'); if (img) img.setAttribute('loading', 'lazy'); }
  }
  var counter = document.getElementById('story-count');
  if (counter) counter.textContent = cards.length + ' stories';
  var nav = document.querySelector('.site-nav a');
  if (nav) nav.classList.add('active');
})();
"""

FEED_JS = r"""
(function(){
  // A social feed client: like buttons, "show more" on long posts, comment counters.
  var posts = document.querySelectorAll('.post');
  var total = 0;
  for (var i = 0; i < posts.length; i++) {
    var p = posts[i];
    var body = p.querySelector('.post-body');
    if (body && body.textContent.length > 280) {
      body.classList.add('clamped');
      var more = document.createElement('button');
      more.className = 'btn btn-outline more';
      more.textContent = 'Show more';
      p.appendChild(more);
    }
    var n = p.querySelectorAll('.comment').length;
    total += n;
    var cc = p.querySelector('.comment-count');
    if (cc) cc.textContent = n + ' comments';
  }
  document.title = 'Feed (' + total + ')';
})();
"""

SPA_JS = r"""
(function(){
  // A dashboard rendered entirely by script from embedded data, like a React SPA.
  var data = window.__DATA__;
  var root = document.getElementById('root');
  function el(tag, cls, text){ var e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; }
  var shell = el('div', 'app');
  var header = el('header', 'site-header');
  header.appendChild(el('span', 'logo', 'Analytics'));
  var nav = el('nav', 'site-nav');
  for (var i = 0; i < data.tabs.length; i++) { var a = el('a', i === 0 ? 'active' : '', data.tabs[i]); a.href = '#' + i; nav.appendChild(a); }
  header.appendChild(nav);
  shell.appendChild(header);
  var kpis = el('section', 'grid kpis');
  for (var k = 0; k < data.kpis.length; k++) {
    var card = el('div', 'card kpi');
    var body = el('div', 'card-body');
    body.appendChild(el('div', 'card-meta', data.kpis[k].label));
    body.appendChild(el('div', 'text-28 font-bold', data.kpis[k].value.toLocaleString('en-IN')));
    var bar = el('div', 'spark');
    for (var b = 0; b < data.kpis[k].spark.length; b++) { var s = el('i'); s.style.height = data.kpis[k].spark[b] + '%'; bar.appendChild(s); }
    body.appendChild(bar);
    card.appendChild(body);
    kpis.appendChild(card);
  }
  shell.appendChild(kpis);
  var table = el('table', 'data');
  var thead = el('thead'); var hr = el('tr');
  for (var c = 0; c < data.columns.length; c++) hr.appendChild(el('th', '', data.columns[c]));
  thead.appendChild(hr); table.appendChild(thead);
  var tbody = el('tbody');
  for (var r = 0; r < data.rows.length; r++) {
    var tr = el('tr', r % 2 ? 'odd' : '');
    var row = data.rows[r];
    for (var j = 0; j < row.length; j++) tr.appendChild(el('td', j > 1 ? 'num' : '', String(row[j])));
    tbody.appendChild(tr);
  }
  table.appendChild(tbody);
  var wrap = el('div', 'container'); wrap.appendChild(table);
  shell.appendChild(wrap);
  root.appendChild(shell);
})();
"""


# ---------------------------------------------------------------- pages


def head(title_text, css_files, extra=""):
    links = "".join(f'<link rel="stylesheet" href="{c}">' for c in css_files)
    return (
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">"
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">"
        f"<title>{title_text}</title>{links}{extra}</head>"
    )


def site_header(rng, logo, n_links):
    nav = "".join(f'<a href="/s/{i}">{title(rng, 1)}</a>' for i in range(n_links))
    return (
        f'<header class="site-header"><a class="logo" href="/">{logo}</a>'
        f'<nav class="site-nav">{nav}</nav><span class="grow"></span>'
        '<button class="btn btn-outline">Sign in</button></header>'
    )


def footer(rng):
    items = "".join(f'<li><a href="/f/{i}">{title(rng, 2)}</a></li>' for i in range(24))
    return f'<footer class="footer"><div class="container"><ul>{items}</ul><p>&copy; 2026 {title(rng, 2)}</p></div></footer>'


def news_page(rng):
    d = "news"
    write(f"{d}/css/site.css", utility_css(rng, 900) + web_fonts(d, [(400, "regular"), (600, "semibold"), (700, "bold")]))
    write(f"{d}/js/vendor.js", bundle_js(rng, 1800, "vendor"))
    write(f"{d}/js/app.js", HYDRATE_JS)
    for i in range(48):
        write(f"{d}/img/s{i}.jpg", jpeg(rng, 320, 180))
    h = [head("News - Top stories", ["css/site.css"], '<link rel="preload" as="font" type="font/ttf" crossorigin href="fonts/geist-regular.ttf">'), "<body>", site_header(rng, "Daily News", 18)]
    h.append('<main class="container"><div class="row"><div class="col">')
    h.append(f'<h1 class="text-28">Top stories</h1><p class="card-meta" id="story-count"></p>')
    h.append('<section class="card hero"><img class="card-media" src="img/s0.jpg" width="320" height="180" alt="">'
             f'<div class="card-body"><span class="badge">Live</span><h2 class="card-title text-24">{title(rng, 12)}</h2>'
             f'<p>{words(rng, 40)}</p></div></section>')
    h.append('<div class="grid">')
    for i in range(1, 48):
        h.append(
            f'<article class="card c{rng.randrange(400)}" data-c{rng.randrange(400)}="v{rng.randrange(400)}">'
            f'<a href="/a/{i}"><img class="card-media" src="img/s{i}.jpg" width="320" height="180" alt=""></a>'
            f'<div class="card-body"><h3 class="card-title"><a href="/a/{i}">{title(rng, rng.randrange(8, 16))}</a></h3>'
            f'<p class="text-14">{words(rng, rng.randrange(14, 30))}</p>'
            f'<div class="card-meta"><span>{title(rng, 1)}</span><time datetime="2026-12-{rng.randrange(20, 31)}T0{rng.randrange(10)}:00:00Z"></time></div>'
            "</div></article>"
        )
    h.append("</div></div><aside class=\"sidebar col\"><h2 class=\"text-20\">Most read</h2><ol>")
    for i in range(20):
        h.append(f'<li class="py-2"><a href="/m/{i}">{title(rng, 10)}</a></li>')
    h.append("</ol></aside></div></main>")
    h.append(footer(rng))
    h.append('<script src="js/vendor.js"></script><script src="js/app.js"></script></body></html>')
    write(f"{d}/index.html", "".join(h))


def wiki_page(rng):
    d = "wiki"
    write(f"{d}/css/site.css", utility_css(rng, 300)
          + ".infobox{float:right;width:22em;margin:0 0 1em 1em;border:1px solid #a2a9b1;background:#f8f9fa;font-size:88%;border-collapse:collapse}"
          ".infobox th,.infobox td{padding:3px 6px;vertical-align:top;text-align:left;border-top:1px solid #eaecf0}"
          ".toc{display:inline-block;border:1px solid #a2a9b1;background:#f8f9fa;padding:7px;font-size:95%}"
          ".toc ul{list-style:none;margin:.3em 0 0 1.5em;padding:0}"
          "sup.reference{line-height:0;font-size:75%}.references{font-size:90%;columns:2}"
          ".mw-body{max-width:960px;margin:0 auto;padding:16px}.mw-body h2{border-bottom:1px solid #a2a9b1;font-family:Georgia,serif;font-weight:400}"
          ".thumb{float:right;clear:right;margin:.5em 0 1em 1.4em;border:1px solid #c8ccd1;padding:3px;background:#f8f9fa;width:222px}"
          ".thumbcaption{font-size:88%;padding:3px}\n")
    write(f"{d}/js/startup.js", bundle_js(rng, 900, "startup"))
    for i in range(14):
        write(f"{d}/img/t{i}.jpg", jpeg(rng, 220, 160))
    h = [head("India - Encyclopedia", ["css/site.css"]), '<body><div class="mw-body">']
    h.append(f"<h1>India</h1><p><b>India</b> {words(rng, 60)}</p>")
    h.append('<table class="infobox"><tbody>')
    for _ in range(36):
        h.append(f"<tr><th>{title(rng, 2)}</th><td>{words(rng, rng.randrange(2, 9))}</td></tr>")
    h.append("</tbody></table>")
    h.append('<div class="toc"><b>Contents</b><ul>')
    for s in range(22):
        h.append(f'<li><a href="#s{s}">{s + 1} {title(rng, 3)}</a></li>')
    h.append("</ul></div>")
    ref = 0
    for s in range(22):
        h.append(f'<h2 id="s{s}">{title(rng, 3)}</h2>')
        if s < 14:
            h.append(f'<div class="thumb"><img src="img/t{s}.jpg" width="220" height="160" alt=""><div class="thumbcaption">{words(rng, 10)}</div></div>')
        for p in range(rng.randrange(4, 8)):
            parts = []
            for _ in range(rng.randrange(5, 10)):
                parts.append(words(rng, rng.randrange(6, 14)))
                parts.append(f'<a href="/wiki/{rng.choice(WORDS)}">{words(rng, 2)}</a>')
                if rng.random() < 0.3:
                    ref += 1
                    parts.append(f'<sup class="reference"><a href="#cite-{ref}">[{ref}]</a></sup>')
            h.append("<p>" + " ".join(parts) + ".</p>")
        if s % 4 == 1:
            h.append("<ul>" + "".join(f"<li>{words(rng, 12)}</li>" for _ in range(8)) + "</ul>")
    h.append('<h2>References</h2><ol class="references">')
    for r in range(1, ref + 1):
        h.append(f'<li id="cite-{r}"><cite>{title(rng, 6)}</cite>. <i>{title(rng, 2)}</i>. 2026. Retrieved 12 December 2026.</li>')
    h.append("</ol></div>")
    h.append(footer(rng))
    h.append('<script src="js/startup.js"></script></body></html>')
    write(f"{d}/index.html", "".join(h))


def shop_page(rng):
    d = "shop"
    write(f"{d}/css/site.css", utility_css(rng, 1400) + web_fonts(d, [(400, "regular"), (500, "medium"), (700, "bold")])
          + ".product .price{font-size:18px;font-weight:700}.product .mrp{color:var(--muted);text-decoration:line-through;font-size:13px}"
          ".product .off{color:#188038;font-size:13px;font-weight:600}.stars{display:flex;gap:1px}.stars svg{width:14px;height:14px}"
          ".filters{flex:0 0 260px;padding:12px;border-right:1px solid var(--line)}.filters label{display:flex;gap:8px;align-items:center;padding:4px 0;font-size:14px}"
          ".chip{display:inline-block;padding:4px 10px;border:1px solid var(--line);border-radius:999px;font-size:12px;margin:2px}\n")
    write(f"{d}/js/vendor.js", bundle_js(rng, 2400, "shopvendor"))
    for i in range(40):
        write(f"{d}/img/p{i}.jpg", jpeg(rng, 300, 300))
    for i in range(8):
        write(f"{d}/img/brand{i}.png", png_icon(rng, 48))
    star = '<svg viewBox="0 0 20 20"><path fill="#f4b400" d="M10 1l2.6 6.3 6.8.5-5.2 4.4 1.6 6.6L10 15.3 4.2 18.8l1.6-6.6L.6 7.8l6.8-.5z"/></svg>'
    h = [head("Smartphones - Shop", ["css/site.css"]), "<body>", site_header(rng, "ShopKart", 14)]
    h.append('<div class="container"><div class="flex"><aside class="filters">')
    for g in range(6):
        h.append(f"<h4>{title(rng, 1)}</h4>")
        for o in range(8):
            h.append(f'<label><input type="checkbox" name="f{g}" value="{o}"> {title(rng, 2)}</label>')
    h.append('</aside><main class="grow p-3"><div>')
    for i in range(8):
        h.append(f'<span class="chip"><img src="img/brand{i}.png" width="16" height="16" alt="" style="display:inline;vertical-align:middle"> {title(rng, 1)}</span>')
    h.append('</div><div class="grid">')
    for i in range(40):
        price = rng.randrange(6999, 89999)
        mrp = int(price * (1 + rng.randrange(5, 40) / 100))
        h.append(
            f'<div class="card product c{rng.randrange(400)}"><img class="card-media" style="aspect-ratio:1" src="img/p{i}.jpg" width="300" height="300" alt="">'
            f'<div class="card-body"><a class="card-title" href="/p/{i}">{title(rng, rng.randrange(6, 14))} ({rng.choice(["8GB", "12GB", "6GB"])} RAM, {rng.choice(["128GB", "256GB"])})</a>'
            f'<div class="flex items-center gap-1"><span class="stars">{star * 4}</span><span class="text-12">({rng.randrange(100, 90000):,})</span></div>'
            f'<div><span class="price">&#8377;{price:,}</span> <span class="mrp">&#8377;{mrp:,}</span> <span class="off">{round(100 - price * 100 / mrp)}% off</span></div>'
            f'<div class="text-12 text-gray-600">Free delivery by {rng.choice(["Fri", "Sat", "Mon"])}, Jan {rng.randrange(2, 9)}</div>'
            f'<button class="btn">Add to cart</button></div></div>'
        )
    h.append("</div></main></div></div>")
    h.append(footer(rng))
    h.append('<script src="js/vendor.js"></script></body></html>')
    write(f"{d}/index.html", "".join(h))


def docs_page(rng):
    d = "docs"
    write(f"{d}/css/site.css", utility_css(rng, 250) + web_fonts(d, [(400, "regular"), (600, "semibold")])
          + ".docs{display:flex}.docs nav{flex:0 0 260px;height:100vh;overflow:auto;position:sticky;top:56px;padding:12px;font-size:14px;border-right:1px solid var(--line)}"
          ".docs nav a{display:block;padding:3px 8px;color:var(--ink)}.docs article{flex:1;min-width:0;padding:16px 24px}"
          "pre{background:#0d1117;color:#c9d1d9;padding:12px;border-radius:8px;overflow:auto;font:13px/1.5 ui-monospace,Menlo,Consolas,monospace}"
          ".k{color:#ff7b72}.s{color:#a5d6ff}.n{color:#79c0ff}.c{color:#8b949e;font-style:italic}.f{color:#d2a8ff}"
          "code{font-family:ui-monospace,Menlo,monospace;background:#f6f8fa;padding:.1em .3em;border-radius:4px}"
          ".note{border-left:4px solid var(--brand);background:#e8f0fe;padding:8px 12px;margin:12px 0}\n")
    write(f"{d}/js/search.js", bundle_js(rng, 700, "search"))
    h = [head("Guide - Docs", ["css/site.css"]), "<body>", site_header(rng, "Docs", 8), '<div class="docs"><nav>']
    for i in range(240):
        h.append(f'<a href="#n{i}">{title(rng, rng.randrange(1, 4))}</a>')
    h.append("</nav><article>")
    for s in range(26):
        h.append(f'<h2 id="n{s}">{title(rng, 4)}</h2><p>{words(rng, 50)} <code>{rng.choice(WORDS)}()</code> {words(rng, 30)}</p>')
        lines = []
        for _ in range(rng.randrange(8, 22)):
            toks = []
            for _ in range(rng.randrange(3, 9)):
                kind = rng.choice(["k", "s", "n", "f", "", ""])
                w = rng.choice(["fn", "let", "match", "impl", "pub", "return"]) if kind == "k" else rng.choice(WORDS)
                if kind == "s":
                    w = f'"{w}"'
                if kind == "n":
                    w = str(rng.randrange(1000))
                toks.append(f'<span class="{kind}">{w}</span>' if kind else w)
            if rng.random() < 0.2:
                toks.append(f'<span class="c">// {words(rng, 5)}</span>')
            lines.append(" ".join(toks))
        h.append("<pre><code>" + "\n".join(lines) + "</code></pre>")
        if s % 3 == 0:
            h.append(f'<div class="note"><b>Note:</b> {words(rng, 30)}</div>')
    h.append("</article></div>")
    h.append(footer(rng))
    h.append('<script src="js/search.js"></script></body></html>')
    write(f"{d}/index.html", "".join(h))


def feed_page(rng):
    d = "feed"
    write(f"{d}/css/site.css", utility_css(rng, 700)
          + ".post{display:flex;gap:12px;padding:12px 16px;border-bottom:1px solid var(--line)}"
          ".post-main{flex:1;min-width:0}.post-head{display:flex;gap:6px;align-items:baseline;font-size:14px}"
          ".post-head .handle{color:var(--muted)}.post-body{margin:4px 0;white-space:pre-wrap;word-wrap:break-word}"
          ".post-body.clamped{display:-webkit-box;-webkit-line-clamp:6;-webkit-box-orient:vertical;overflow:hidden}"
          ".post-media{border-radius:16px;border:1px solid var(--line);margin-top:8px;width:100%}"
          ".actions{display:flex;justify-content:space-between;max-width:420px;color:var(--muted);font-size:13px;margin-top:8px}"
          ".comment{margin:8px 0 0 0;padding:8px 10px;background:#f7f9f9;border-radius:12px;font-size:14px}"
          ".comment .comment{margin-left:16px;background:#eef3f4}\n")
    write(f"{d}/js/vendor.js", bundle_js(rng, 1500, "feedvendor"))
    write(f"{d}/js/feed.js", FEED_JS)
    for i in range(24):
        write(f"{d}/img/a{i}.png", png_icon(rng, 80))
    for i in range(16):
        write(f"{d}/img/m{i}.jpg", jpeg(rng, 480, 270))
    h = [head("Home / Feed", ["css/site.css"]), "<body>", site_header(rng, "Feed", 6), '<main class="container" style="max-width:640px">']
    for i in range(70):
        a = rng.randrange(24)
        body = words(rng, rng.randrange(10, 80))
        h.append(
            f'<article class="post"><img class="avatar" src="img/a{a}.png" width="40" height="40" alt="">'
            f'<div class="post-main"><div class="post-head"><b>{title(rng, 2)}</b><span class="handle">@{rng.choice(WORDS)}{rng.randrange(999)}</span>'
            f'<span class="handle">&middot; {rng.randrange(1, 23)}h</span></div><div class="post-body">{body}</div>'
        )
        if i % 4 == 0:
            h.append(f'<img class="post-media" src="img/m{(i // 4) % 16}.jpg" width="480" height="270" alt="">')
        h.append('<div class="actions"><span class="comment-count"></span><span>&#8635; '
                 f'{rng.randrange(900)}</span><span>&#9829; {rng.randrange(9000)}</span><span>Share</span></div>')
        for _ in range(rng.randrange(0, 4)):
            h.append(f'<div class="comment"><b>{title(rng, 1)}</b> {words(rng, rng.randrange(5, 25))}')
            if rng.random() < 0.4:
                h.append(f'<div class="comment"><b>{title(rng, 1)}</b> {words(rng, 10)}</div>')
            h.append("</div>")
        h.append("</div></article>")
    h.append("</main>")
    h.append('<script src="js/vendor.js"></script><script src="js/feed.js"></script></body></html>')
    write(f"{d}/index.html", "".join(h))


def spa_page(rng):
    d = "spa"
    write(f"{d}/css/site.css", utility_css(rng, 500)
          + ".kpis{padding:16px}.spark{display:flex;align-items:flex-end;gap:2px;height:40px}.spark i{flex:1;background:var(--brand);opacity:.7;border-radius:2px 2px 0 0}"
          "table.data{width:100%;border-collapse:collapse;font-size:13px}table.data th{position:sticky;top:56px;background:#f8f9fa;text-align:left;padding:8px;border-bottom:2px solid var(--line)}"
          "table.data td{padding:6px 8px;border-bottom:1px solid var(--line)}table.data tr.odd td{background:#fafafa}table.data td.num{text-align:right;font-variant-numeric:tabular-nums}\n")
    write(f"{d}/js/vendor.js", bundle_js(rng, 3000, "spavendor"))
    data_rows = []
    for r in range(220):
        data_rows.append([f'"{title(rng, 2)}"', f'"{rng.choice(["Delhi", "Mumbai", "Pune", "Patna", "Kolkata"])}"']
                         + [str(rng.randrange(100000)) for _ in range(6)])
    kpis = ",".join(
        '{label:"%s",value:%d,spark:[%s]}' % (title(rng, 2), rng.randrange(10**7), ",".join(str(rng.randrange(5, 100)) for _ in range(24)))
        for _ in range(8)
    )
    data_js = ("window.__DATA__={tabs:[%s],kpis:[%s],columns:[%s],rows:[%s]};\n" % (
        ",".join(f'"{title(rng, 1)}"' for _ in range(7)),
        kpis,
        ",".join(f'"{title(rng, 1)}"' for _ in range(8)),
        ",".join("[" + ",".join(r) + "]" for r in data_rows),
    ))
    write(f"{d}/js/data.js", data_js)
    write(f"{d}/js/app.js", SPA_JS)
    h = [head("Dashboard", ["css/site.css"]), '<body><div id="root"></div>'
         '<script src="js/vendor.js"></script><script src="js/data.js"></script><script src="js/app.js"></script></body></html>']
    write(f"{d}/index.html", "".join(h))


def main():
    if os.path.isdir(ROOT):
        shutil.rmtree(ROOT)
    for i, fn in enumerate((news_page, wiki_page, shop_page, docs_page, feed_page, spa_page)):
        fn(random.Random(20261231 + i))
    lines = []
    for dirpath, _, files in os.walk(ROOT):
        for f in sorted(files):
            p = os.path.join(dirpath, f)
            with open(p, "rb") as fh:
                data = fh.read()
            lines.append(f"{hashlib.sha256(data).hexdigest()}  {len(data):>8}  {os.path.relpath(p, ROOT)}")
    lines.sort(key=lambda l: l.split()[-1])
    with open(os.path.join(os.path.dirname(ROOT), "manifest.txt"), "w") as f:
        f.write("\n".join(lines) + "\n")
    total = sum(int(l.split()[1]) for l in lines)
    print(f"corpus: {len(lines)} files, {total / 1024:.0f} KB")


if __name__ == "__main__":
    main()
