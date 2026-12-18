// Generates the data for dictionary-based word breaking (ICU's dictionary break engines):
//
//   src/intl/dict/{thai,lao,khmer,burmese,cj}.dict   word lists, front-coded (binary)
//   src/intl/dict_data.rs                             Unicode classes the engines need
//
// Word lists come from ICU's `data/brkitr/dictionaries/*.txt` (Unicode license); the classes
// from Unicode 17.0 (Script, Line_Break=Complex_Context, General_Category=Mark, Ideographic).
//
// Usage: node tools/gen_intl_dict_data.mjs <@unicode/unicode-17.0.0 dir> <ICU dictionaries dir> <src/intl dir>
//
// Dictionary file format (all integers little endian):
//   u32 word count, u32 block count, u8 flags (1 = each word carries a one-byte value),
//   u32 offset of every block (from the start of the block area), then the blocks.
// A block holds up to BLOCK words in ascending byte order: the first word in full
// (`u8 len, bytes`), the others as `u8 shared prefix, u8 suffix len, suffix bytes`, each
// followed by its value byte when the flag is set.
// Words are byte strings: Thai, Lao, Khmer and Burmese words use ICU's byte transform (code
// point minus the script's offset; U+200D → 0xFF, U+200C → 0xFE), Chinese/Japanese words are
// UTF-8. Words that ICU's UTF-16 trie can never match (with supplementary characters) are
// dropped.
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const [ucd, icu, out] = process.argv.slice(2);
if (!ucd || !icu || !out) {
  console.error('usage: gen_intl_dict_data.mjs <unicode-17.0.0 dir> <ICU dictionaries dir> <src/intl dir>');
  process.exit(1);
}

const BLOCK = 16;

function readWords(file, withValues) {
  const text = fs.readFileSync(file, 'utf8').replace(/^\uFEFF/, '');
  const seen = new Set();
  const words = [];
  for (let line of text.split('\n')) {
    const hash = line.indexOf('#');
    if (hash >= 0) line = line.slice(0, hash);
    line = line.trim();
    if (!line) continue;
    let word = line;
    let value = 0;
    if (withValues) {
      const parts = line.split(/\s+/);
      word = parts[0];
      value = Number(parts[1]);
      if (!Number.isInteger(value) || value < 0 || value > 255) throw new Error(`bad value in ${file}: ${line}`);
    }
    if (seen.has(word)) continue;
    seen.add(word);
    words.push([word, value]);
  }
  return words;
}

function transformBytes(word, offset) {
  const bytes = [];
  for (const ch of word) {
    const c = ch.codePointAt(0);
    if (c === 0x200d) bytes.push(0xff);
    else if (c === 0x200c) bytes.push(0xfe);
    else {
      const d = c - offset;
      if (d < 0 || d > 0xfd) throw new Error(`U+${c.toString(16)} out of the transform range in ${word}`);
      bytes.push(d);
    }
  }
  return Buffer.from(bytes);
}

function cmp(a, b) {
  return Buffer.compare(a, b);
}

function build(entries, withValues) {
  entries.sort((x, y) => cmp(x[0], y[0]));
  const blocks = [];
  for (let i = 0; i < entries.length; i += BLOCK) {
    const parts = [];
    let prev = null;
    for (const [bytes, value] of entries.slice(i, i + BLOCK)) {
      if (bytes.length > 255) throw new Error('word too long');
      if (prev === null) {
        parts.push(Buffer.from([bytes.length]), bytes);
      } else {
        let shared = 0;
        while (shared < prev.length && shared < bytes.length && shared < 255 && prev[shared] === bytes[shared]) shared++;
        parts.push(Buffer.from([shared, bytes.length - shared]), bytes.subarray(shared));
      }
      if (withValues) parts.push(Buffer.from([value]));
      prev = bytes;
    }
    blocks.push(Buffer.concat(parts));
  }
  const head = Buffer.alloc(9 + 4 * blocks.length);
  head.writeUInt32LE(entries.length, 0);
  head.writeUInt32LE(blocks.length, 4);
  head.writeUInt8(withValues ? 1 : 0, 8);
  let off = 0;
  blocks.forEach((b, i) => {
    head.writeUInt32LE(off, 9 + 4 * i);
    off += b.length;
  });
  return Buffer.concat([head, ...blocks]);
}

const SEA = [
  ['thai', 'thaidict.txt', 0x0e00],
  ['lao', 'laodict.txt', 0x0e80],
  ['khmer', 'khmerdict.txt', 0x1780],
  ['burmese', 'burmesedict.txt', 0x1000],
];
fs.mkdirSync(path.join(out, 'dict'), { recursive: true });
for (const [name, file, offset] of SEA) {
  const words = readWords(path.join(icu, file), false);
  const entries = words.map(([w]) => [transformBytes(w, offset), 0]);
  const data = build(entries, false);
  fs.writeFileSync(path.join(out, 'dict', `${name}.dict`), data);
  console.error(`${name}: ${entries.length} words, ${data.length} bytes`);
}
{
  const words = readWords(path.join(icu, 'cjdict.txt'), true);
  const entries = [];
  let dropped = 0;
  for (const [w, v] of words) {
    if ([...w].some((ch) => ch.codePointAt(0) > 0xffff)) {
      dropped++;
      continue;
    }
    entries.push([Buffer.from(w, 'utf8'), v]);
  }
  const data = build(entries, true);
  fs.writeFileSync(path.join(out, 'dict', 'cj.dict'), data);
  console.error(`cj: ${entries.length} words (${dropped} unmatchable dropped), ${data.length} bytes`);
}

// ---------------------------------------------------------------------------------------
// Character classes

async function cps(prop, value) {
  const mod = await import(pathToFileURL(path.join(ucd, prop, value, 'code-points.mjs')).href);
  return mod.default;
}

// Common and Inherited matter because ICU's "unhandled" engine takes a character's whole
// script, and Word_Break=Katakana characters of those scripts count as kana.
const SCRIPTS = ['Han', 'Hiragana', 'Katakana', 'Hangul', 'Thai', 'Lao', 'Myanmar', 'Khmer', 'Tai_Le', 'New_Tai_Lue',
  'Tai_Tham', 'Tai_Viet', 'Ahom', 'Common', 'Inherited'];
const SA = 0x10;
const MARK = 0x20;
const IDEO = 0x40;
const WB_KATAKANA = 0x80;
const cls = new Map();
const set = (c, v) => cls.set(c, (cls.get(c) || 0) | v);
for (let i = 0; i < SCRIPTS.length; i++) for (const c of await cps('Script', SCRIPTS[i])) set(c, i + 1);
const marks = new Set(await cps('General_Category', 'Mark'));
for (const c of await cps('Line_Break', 'Complex_Context')) set(c, SA | (marks.has(c) ? MARK : 0));
for (const c of await cps('Binary_Property', 'Ideographic')) set(c, IDEO);
for (const c of await cps('Word_Break', 'Katakana')) set(c, WB_KATAKANA);
const keys = [...cls.keys()].sort((a, b) => a - b);
const ranges = [];
for (const c of keys) {
  const v = cls.get(c);
  const last = ranges[ranges.length - 1];
  if (last && last[2] === v && last[1] + 1 === c) last[1] = c;
  else ranges.push([c, c, v]);
}
const hex = (n) => '0x' + n.toString(16).toUpperCase();
let rs = '';
rs += '//! Unicode 17.0 character classes for dictionary-based word breaking: the script (for the\n';
rs += '//! scripts the break engines care about), Line_Break=Complex_Context, marks among those,\n';
rs += '//! Ideographic and Word_Break=Katakana.\n//!\n';
rs += '//! Generated by `tools/gen_intl_dict_data.mjs`. Do not edit by hand.\n';
rs += '#![allow(clippy::unreadable_literal)]\n\n';
rs += `/// Script ids in the low four bits, in this order from 1 (0 = another script).\n`;
rs += `pub static SCRIPT_NAMES: &[&str] = &[${SCRIPTS.map((s) => JSON.stringify(s)).join(', ')}];\n\n`;
rs += `/// Line_Break=Complex_Context.\npub const SA: u8 = ${hex(SA)};\n`;
rs += `/// A mark (General_Category=M) with Line_Break=Complex_Context.\npub const MARK: u8 = ${hex(MARK)};\n`;
rs += `/// Ideographic.\npub const IDEO: u8 = ${hex(IDEO)};\n`;
rs += `/// Word_Break=Katakana.\npub const WB_KATAKANA: u8 = ${hex(WB_KATAKANA)};\n\n`;
rs += '/// `(first, last, class)`, sorted.\n';
rs += 'pub static CLASSES: &[(u32, u32, u8)] = &[\n';
for (const [a, b, v] of ranges) rs += `    (${hex(a)}, ${hex(b)}, ${hex(v)}),\n`;
rs += '];\n';
fs.writeFileSync(path.join(out, 'dict_data.rs'), rs);
console.error(`dict_data.rs: ${ranges.length} ranges`);
