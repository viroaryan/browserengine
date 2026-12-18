#!/usr/bin/env python3
"""A small static server for a web-platform-tests checkout, for the wpt_reftest runner.

It serves files as they are, and also makes the pages that wptserve generates for
script-only tests: `X.any.html` from `X.any.js` and `X.window.html` from `X.window.js`,
with the scripts their `// META: script=` lines name.

Usage: wpt_serve.py <wpt-root> [port]   (binds 127.0.0.1, default port 8765)
"""

import html
import http.server
import os
import re
import sys
import urllib.parse

META_RE = re.compile(r"^//\s*META:\s*(\w+)=(.*)$")


def meta_lines(source):
    """The `// META: key=value` lines at the top of a script test."""
    out = []
    for line in source.splitlines():
        line = line.strip()
        if not line:
            continue
        m = META_RE.match(line)
        if not m:
            if line.startswith("//"):
                continue
            break
        out.append((m.group(1), m.group(2).strip()))
    return out


def wrapper(js_url, source):
    """The HTML page wptserve would make for a `.any.js` or `.window.js` test."""
    meta = meta_lines(source)
    title = next((v for k, v in meta if k == "title"), None)
    timeout = next((v for k, v in meta if k == "timeout"), None)
    parts = ["<!doctype html>", "<meta charset=utf-8>"]
    if timeout == "long":
        parts.append('<meta name="timeout" content="long">')
    if title:
        parts.append("<title>%s</title>" % html.escape(title))
    parts.append(
        "<script>self.GLOBAL = { isWindow: function () { return true; }, "
        "isWorker: function () { return false; }, "
        "isShadowRealm: function () { return false; } };</script>"
    )
    parts.append('<script src="/resources/testharness.js"></script>')
    parts.append('<script src="/resources/testharnessreport.js"></script>')
    for key, value in meta:
        if key == "script":
            parts.append('<script src="%s"></script>' % html.escape(value, quote=True))
    parts.append('<div id="log"></div>')
    parts.append('<script src="%s"></script>' % html.escape(js_url, quote=True))
    return "\n".join(parts) + "\n"


# Paths that wptserve maps to another file in the checkout.
ALIASES = {
    "/resources/WebIDLParser.js": "/resources/webidl2/lib/webidl2.js",
}


class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        path = urllib.parse.urlsplit(self.path).path
        if path in ALIASES:
            self.path = ALIASES[path]
            path = self.path
        for page_ext, js_ext in ((".any.html", ".any.js"), (".window.html", ".window.js")):
            if path.endswith(page_ext):
                js_path = path[: -len(page_ext)] + js_ext
                local = os.path.join(self.directory, js_path.lstrip("/"))
                if os.path.isfile(local):
                    with open(local, encoding="utf-8", errors="replace") as f:
                        body = wrapper(os.path.basename(js_path), f.read()).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "text/html; charset=utf-8")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
        super().do_GET()


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    root = sys.argv[1]
    port = int(sys.argv[2]) if len(sys.argv) > 2 else 8765

    def handler(*args, **kwargs):
        return Handler(*args, directory=root, **kwargs)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), handler)
    server.serve_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main())
