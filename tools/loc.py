#!/usr/bin/env python3
"""Code lines of the repository (blank lines and comment-only lines excluded), over git-tracked files.

This is the one count the 600k target is measured with: python tools/loc.py
"""
import collections
import subprocess

SLASH = {".rs", ".kt", ".kts", ".js", ".cjs", ".java", ".c", ".h", ".wgsl", ".glsl", ".gradle"}
HASH = {".py", ".sh", ".toml", ".yml", ".yaml", ".properties", ".pro"}
MARKUP = {".xml", ".html", ".css", ".svg"}


def count(path, ext):
    n, block = 0, False
    with open(path, encoding="utf-8", errors="ignore") as f:
        for line in f:
            s = line.strip()
            if block:
                block = "*/" not in s and "-->" not in s
                continue
            if not s:
                continue
            if ext in SLASH and (s.startswith("//") or s.startswith("/*")):
                block = s.startswith("/*") and "*/" not in s
                continue
            if ext in HASH and s.startswith("#"):
                continue
            if ext in MARKUP and s.startswith("<!--"):
                block = "-->" not in s
                continue
            n += 1
    return n


def main():
    files = subprocess.run(["git", "ls-files"], capture_output=True, text=True, check=True).stdout.splitlines()
    by_kind = collections.Counter()
    for path in files:
        dot = path.rfind(".")
        ext = path[dot:].lower() if dot >= 0 else ""
        if ext not in SLASH | HASH | MARKUP or path.startswith((".claude/", "vendor/")):
            continue
        if ext == ".rs":
            kind = "rust tests" if "/tests/" in path or "/examples/" in path else "rust src"
        else:
            kind = ext[1:]
        try:
            by_kind[kind] += count(path, ext)
        except FileNotFoundError:
            continue
    for kind, n in by_kind.most_common():
        print(f"{kind:12s} {n:8,d}")
    print(f"{'TOTAL':12s} {sum(by_kind.values()):8,d}")


if __name__ == "__main__":
    main()
