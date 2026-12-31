#!/usr/bin/env python3
"""Packs priti12's big generated data tables so the library carries them compressed.

The Intl generators (gen_intl_*.js / .mjs) write Rust files with tables such as

    pub static NUMBER_DATA: &str = "\\
    ...
    ";

Run this script on such a file after generating it. Each table named on the command line
(or every table above --min-size bytes) is compressed with LZMA into
`src/intl/packed/<name>.plz` and its literal is replaced by

    pub static NUMBER_DATA: PackedStr = PackedStr::new(include_bytes!("packed/number_data.plz"));

which `intl::packed` unpacks on first use (decoder: `intl::lzma`). Tables made of
per-locale sections (lines starting with `@locale`), listed in SECTIONED below, become a
`PackedSections` blob instead: each section is compressed on its own, so the first use of
a locale unpacks only that locale. Binary files, such as the word-break dictionaries, are
packed with --bytes.

Usage:
    pack_intl_data.py FILE.rs [--min-size N] [--only NAME ...]   pack tables in place
    pack_intl_data.py --unpack FILE.rs                           put the text back
    pack_intl_data.py --bytes IN OUT.plz                         pack a binary file
    pack_intl_data.py --show BLOB.plz                            print a blob's header

The blob format (header + raw LZMA1 stream) is described in src/intl/lzma.rs.
"""

import lzma
import os
import re
import struct
import sys

LC, LP, PB = 3, 0, 2
MAGIC = b"PLZ1"
STATIC_RE = re.compile(r'^pub static (\w+): &str = "\\\n', re.M)
PACKED_RE = re.compile(r'^pub static (\w+): PackedStr = PackedStr::new\(include_bytes!\("([^"]+)"\)\);\n', re.M)
USE_LINE = "use super::packed::PackedStr;\n"
USE_LINE_SECTIONS = "use super::packed::PackedSections;\n"
SECTIONS_RE = re.compile(r'^pub static (\w+): PackedSections = PackedSections::new\(include_bytes!\("([^"]+)"\)\);\n', re.M)
SECTIONS_MAGIC = b"PLZS"
# Tables whose readers look up one locale section at a time (`intl::dt_data`,
# `intl::number_data`).
SECTIONED = {"DATETIME_DATA", "NUMBER_DATA"}
# Tables left as text although they are big: every first `Intl` call reads LIKELY_SUBTAGS,
# and unpacking it would add about 1.5 ms to that call for 100 KB saved.
KEEP_TEXT = {"LIKELY_SUBTAGS"}
INVISIBLE = re.compile("[\u00ad\u061c\u180e\u200b-\u200f\u202a-\u202e\u2060-\u206f\ufeff]")


def fnv1a64(data):
    h = 0xCBF29CE484222325
    for b in data:
        h ^= b
        h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def pack_blob(data):
    filters = [{"id": lzma.FILTER_LZMA1, "preset": 9 | lzma.PRESET_EXTREME,
                "lc": LC, "lp": LP, "pb": PB, "dict_size": 1 << 26}]
    body = lzma.compress(data, format=lzma.FORMAT_RAW, filters=filters)
    props = (PB * 5 + LP) * 9 + LC
    if len(data) >= 1 << 32:
        raise SystemExit("table too large for a PLZ1 blob")
    return MAGIC + bytes([props]) + struct.pack("<IQ", len(data), fnv1a64(data)) + body


def unpack_blob(blob):
    if blob[:4] != MAGIC:
        raise SystemExit("not a PLZ1 blob")
    props = blob[4]
    n, h = struct.unpack("<IQ", blob[5:17])
    lc, rest = props % 9, props // 9
    lp, pb = rest % 5, rest // 5
    filters = [{"id": lzma.FILTER_LZMA1, "lc": lc, "lp": lp, "pb": pb, "dict_size": 1 << 26}]
    data = lzma.LZMADecompressor(format=lzma.FORMAT_RAW, filters=filters).decompress(blob[17:], max_length=n)
    if len(data) != n or fnv1a64(data) != h:
        raise SystemExit("blob does not unpack to its recorded length and hash")
    return data


def split_sections(text):
    """Splits a sectioned table at each line that starts with `@`. Returns (id, text)
    pairs whose texts concatenate back to `text`."""
    if not text.startswith("@"):
        raise SystemExit("a sectioned table must start with an `@id` line")
    starts = [0] + [m.start() + 1 for m in re.finditer(r"\n@", text)]
    out = []
    for k, a in enumerate(starts):
        b = starts[k + 1] if k + 1 < len(starts) else len(text)
        part = text[a:b]
        sid = re.match(r"@([^\t\n]*)", part).group(1)
        out.append((sid, part))
    return out


def pack_sections(text):
    """PLZS blob: magic, u32 count, then per section u16 id length, id, u32 offset and
    u32 length of its PLZ1 blob (offsets from the blob's start), then the PLZ1 blobs."""
    parts = split_sections(text)
    head = bytearray(SECTIONS_MAGIC + struct.pack("<I", len(parts)))
    blobs = [pack_blob(t.encode("utf-8")) for _, t in parts]
    index_len = len(head) + sum(2 + len(sid.encode()) + 8 for sid, _ in parts)
    off = index_len
    for (sid, _), b in zip(parts, blobs):
        e = sid.encode("utf-8")
        head += struct.pack("<H", len(e)) + e + struct.pack("<II", off, len(b))
        off += len(b)
    assert len(head) == index_len
    return bytes(head) + b"".join(blobs)


def unpack_sections(blob):
    if blob[:4] != SECTIONS_MAGIC:
        raise SystemExit("not a PLZS blob")
    (n,) = struct.unpack("<I", blob[4:8])
    i = 8
    out = []
    for _ in range(n):
        (l,) = struct.unpack("<H", blob[i:i + 2])
        i += 2 + l
        off, ln = struct.unpack("<II", blob[i:i + 8])
        i += 8
        out.append(unpack_blob(blob[off:off + ln]))
    return b"".join(out)


def parse_literal(src, i):
    """Reads a Rust string literal body starting at src[i] (after the opening quote).
    Returns (text, index after the closing quote)."""
    out = []
    n = len(src)
    while i < n:
        c = src[i]
        if c == '"':
            return "".join(out), i + 1
        if c != "\\":
            out.append(c)
            i += 1
            continue
        e = src[i + 1]
        if e == "\n":
            i += 2
            while i < n and src[i] in " \t\n\r":
                i += 1
            continue
        simple = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", "\\": "\\", '"': '"', "'": "'"}
        if e in simple:
            out.append(simple[e])
            i += 2
        elif e == "x":
            out.append(chr(int(src[i + 2:i + 4], 16)))
            i += 4
        elif e == "u":
            j = src.index("}", i)
            out.append(chr(int(src[i + 3:j], 16)))
            i = j + 1
        else:
            raise SystemExit(f"unknown escape \\{e}")
    raise SystemExit("unterminated string literal")


def rust_literal(text):
    """The generators' layout: one source line per text line, each ending in \\n\\."""
    def esc(s):
        s = s.replace("\\", "\\\\").replace('"', '\\"').replace("\t", "\\t")
        return INVISIBLE.sub(lambda m: "\\u{%x}" % ord(m.group(0)), s)
    lines = text.split("\n")
    body = ['"\\']
    for k, line in enumerate(lines):
        last = k == len(lines) - 1
        if last:
            if line:
                body.append(esc(line) + "\\")
        else:
            body.append(esc(line) + "\\n\\")
    body.append('"')
    return "\n".join(body)


def add_use(src, line):
    if line in src:
        return src
    # After the leading `//!` and `#![...]` lines.
    lines = src.split("\n")
    k = 0
    while k < len(lines) and (lines[k].startswith("//!") or lines[k].startswith("#![")):
        k += 1
    if k < len(lines) and lines[k] == "" and k + 1 < len(lines) and lines[k + 1].startswith("use "):
        lines.insert(k + 1, line.rstrip("\n"))
    else:
        lines.insert(k, "\n" + line.rstrip("\n"))
    return "\n".join(lines)


def pack_file(path, min_size, only):
    src = open(path, encoding="utf-8").read()
    here = os.path.dirname(os.path.abspath(path))
    os.makedirs(os.path.join(here, "packed"), exist_ok=True)
    out = []
    pos = 0
    total_in = total_out = 0
    uses = set()
    for m in STATIC_RE.finditer(src):
        name = m.group(1)
        text, end = parse_literal(src, m.end() - 2)
        if src[end] != ";":
            raise SystemExit(f"{name}: expected `;` after the literal")
        data = text.encode("utf-8")
        if (only and name not in only) or (not only and (len(data) < min_size or name in KEEP_TEXT)):
            continue
        sectioned = name in SECTIONED
        blob = pack_sections(text) if sectioned else pack_blob(data)
        rel = f"packed/{name.lower()}.plz"
        with open(os.path.join(here, rel), "wb") as f:
            f.write(blob)
        out.append(src[pos:m.start()])
        kind = "PackedSections" if sectioned else "PackedStr"
        uses.add(USE_LINE_SECTIONS if sectioned else USE_LINE)
        out.append(f'pub static {name}: {kind} = {kind}::new(include_bytes!("{rel}"));\n')
        pos = end + 1
        if src[pos:pos + 1] == "\n":
            pos += 1
        total_in += len(data)
        total_out += len(blob)
        print(f"{name}: {len(data):,} -> {len(blob):,} bytes", file=sys.stderr)
    out.append(src[pos:])
    new = "".join(out)
    for u in sorted(uses, reverse=True):
        new = add_use(new, u)
    with open(path, "w", encoding="utf-8") as f:
        f.write(new)
    print(f"{path}: {total_in:,} -> {total_out:,} bytes", file=sys.stderr)


def unpack_file(path):
    src = open(path, encoding="utf-8").read()
    here = os.path.dirname(os.path.abspath(path))

    def repl(m):
        blob = open(os.path.join(here, m.group(2)), "rb").read()
        text = unpack_blob(blob).decode("utf-8")
        return f"pub static {m.group(1)}: &str = {rust_literal(text)};\n"

    def repl_sections(m):
        blob = open(os.path.join(here, m.group(2)), "rb").read()
        text = unpack_sections(blob).decode("utf-8")
        return f"pub static {m.group(1)}: &str = {rust_literal(text)};\n"

    new = PACKED_RE.sub(repl, src)
    new = SECTIONS_RE.sub(repl_sections, new)
    for u in (USE_LINE, USE_LINE_SECTIONS):
        new = new.replace(u, "")
    new = re.sub(r"\n\n\n+", "\n\n", new, count=1)
    with open(path, "w", encoding="utf-8") as f:
        f.write(new)


def main(argv):
    if not argv or argv[0] in ("-h", "--help"):
        print(__doc__)
        return
    if argv[0] == "--unpack":
        unpack_file(argv[1])
    elif argv[0] == "--bytes":
        data = open(argv[1], "rb").read()
        blob = pack_blob(data)
        with open(argv[2], "wb") as f:
            f.write(blob)
        print(f"{argv[1]}: {len(data):,} -> {len(blob):,} bytes", file=sys.stderr)
    elif argv[0] == "--show":
        blob = open(argv[1], "rb").read()
        n, h = struct.unpack("<IQ", blob[5:17])
        print(f"props={blob[4]} len={n} fnv={h:016x} packed={len(blob)}")
        unpack_blob(blob)
        print("unpacks and matches its hash")
    else:
        min_size = 16384
        only = []
        args = argv[1:]
        while args:
            a = args.pop(0)
            if a == "--min-size":
                min_size = int(args.pop(0))
            elif a == "--only":
                only.extend(args)
                args = []
        pack_file(argv[0], min_size, only)


if __name__ == "__main__":
    main(sys.argv[1:])
