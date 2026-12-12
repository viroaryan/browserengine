// Generates crates/priti12/src/unicode_tables.rs.
//
// Data sources:
//  * Code point sets for every General_Category, Script, Script_Extensions and binary
//    property, plus case-folding orbits, are computed from the ICU data of the Node.js
//    that runs this script (process.versions.unicode must be the target version).
//  * The list of property names and their aliases (ECMA-262 tables 67-69) and the
//    string sets of the seven emoji "properties of strings" (v flag) are read from the
//    test262 checkout's generated property-escape data, which is produced from the UCD.
//
// Usage: node tools/unicode/gen_tables.mjs <test262-dir> > crates/priti12/src/unicode_tables.rs
import fs from 'node:fs';
import path from 'node:path';

const t262 = process.argv[2];
if (!t262) throw new Error('usage: gen_tables.mjs <test262-dir>');
const dir = path.join(t262, 'test/built-ins/RegExp/property-escapes/generated');
const VERSION = process.versions.unicode;

// ---------------------------------------------------------------- names
const kinds = { binary: new Map(), gc: new Map(), sc: new Map(), scx: new Map() };
const lone = new Map(); // lone name -> [kind, canonical]
const valueAlias = { gc: new Map(), sc: new Map() };
for (const f of fs.readdirSync(dir).sort()) {
  if (!f.endsWith('.js')) continue;
  const src = fs.readFileSync(path.join(dir, f), 'utf8');
  const exprs = [...src.matchAll(/\/\^\\p\{([A-Za-z0-9_=]+)\}\+\$\/u/g)].map(m => m[1]);
  if (!exprs.length) continue;
  let kind, canon;
  if (f.startsWith('General_Category_-_')) { kind = 'gc'; canon = f.slice(19, -3); }
  else if (f.startsWith('Script_Extensions_-_')) { kind = 'scx'; canon = f.slice(20, -3); }
  else if (f.startsWith('Script_-_')) { kind = 'sc'; canon = f.slice(9, -3); }
  else { kind = 'binary'; canon = f.slice(0, -3); }
  kinds[kind].set(canon, exprs[0]);
  for (const e of exprs) {
    const eq = e.indexOf('=');
    if (eq < 0) { lone.set(e, [kind, canon]); continue; }
    const v = e.slice(eq + 1);
    if (kind === 'gc') valueAlias.gc.set(v, canon);
    else valueAlias.sc.set(v, canon);
  }
}
for (const k of kinds.sc.keys()) if (!kinds.scx.has(k)) throw new Error('scx missing ' + k);

// ---------------------------------------------------------------- sets
const cps = [];
for (let c = 0; c <= 0x10ffff; c++) if (c < 0xd800 || c > 0xdfff) cps.push(c);
const big = cps.map(c => String.fromCodePoint(c)).join('');
const unitIndex = new Int32Array(big.length + 1).fill(-1);
{ let i = 0; for (const c of cps) { unitIndex[i] = c; i += c > 0xffff ? 2 : 1; } }

function rangesOf(expr) {
  const out = [];
  const re = new RegExp('\\p{' + expr + '}+', 'gu');
  for (const m of big.matchAll(re)) {
    const first = unitIndex[m.index];
    const lastStr = m[0];
    const lastCp = lastStr.codePointAt(lastStr.length - (lastStr.length >= 2 && /[\udc00-\udfff]/.test(lastStr[lastStr.length - 1]) && /[\ud800-\udbff]/.test(lastStr[lastStr.length - 2]) ? 2 : 1));
    out.push([first, lastCp]);
  }
  // Surrogates are tested one by one: a lone surrogate is a code point in u-mode.
  const one = new RegExp('^\\p{' + expr + '}$', 'u');
  const sur = [];
  for (let c = 0xd800; c <= 0xdfff; c++) if (one.test(String.fromCharCode(c))) sur.push(c);
  for (const c of sur) out.push([c, c]);
  out.sort((a, b) => a[0] - b[0]);
  const merged = [];
  for (const r of out) {
    const last = merged[merged.length - 1];
    if (last && r[0] <= last[1] + 1) last[1] = Math.max(last[1], r[1]);
    else merged.push([r[0], r[1]]);
  }
  return merged;
}

// ---------------------------------------------------------------- case folding orbits
// Universe: code points with any case mapping, plus their single-code-point images.
function caseUniverse(maxCp) {
  const set = new Set();
  for (let c = 0; c <= maxCp; c++) {
    if (c >= 0xd800 && c <= 0xdfff) continue;
    const s = String.fromCodePoint(c);
    const lo = s.toLowerCase(), up = s.toUpperCase();
    if (lo !== s || up !== s) {
      set.add(c);
      for (const t of [lo, up]) { const cs = [...t]; if (cs.length === 1) set.add(cs[0].codePointAt(0)); }
    }
  }
  return [...set].sort((a, b) => a - b);
}
function orbits(universe, flags, toStr) {
  // Group by matching: build one pass per code point over the universe string.
  const str = universe.map(toStr).join('');
  const idx = [];
  { let i = 0; for (const c of universe) { idx[i] = c; i += toStr(c).length; } }
  const seen = new Set();
  const pairs = [];
  for (const c of universe) {
    if (seen.has(c)) continue;
    const esc = flags.includes('u') ? '\\u{' + c.toString(16) + '}' : '\\u' + c.toString(16).padStart(4, '0');
    const re = new RegExp(esc, 'g' + flags);
    const cls = [];
    for (const m of str.matchAll(re)) cls.push(idx[m.index]);
    if (!cls.includes(c)) cls.push(c);
    cls.sort((a, b) => a - b);
    for (const x of cls) seen.add(x);
    if (cls.length > 1) for (let i = 0; i < cls.length; i++) pairs.push([cls[i], cls[(i + 1) % cls.length]]);
  }
  pairs.sort((a, b) => a[0] - b[0]);
  return pairs;
}
const foldU = orbits(caseUniverse(0x10ffff), 'iu', c => String.fromCodePoint(c));
const foldLegacy = orbits(caseUniverse(0xffff).filter(c => c <= 0xffff), 'i', c => String.fromCharCode(c));

// ---------------------------------------------------------------- strings
const strProps = [];
for (const f of fs.readdirSync(path.join(dir, 'strings')).sort()) {
  if (f.includes('negative')) continue;
  const src = fs.readFileSync(path.join(dir, 'strings', f), 'utf8');
  const m = src.match(/matchStrings:\s*\[([\s\S]*?)\]/);
  const list = eval('[' + m[1] + ']');
  strProps.push([f.slice(0, -3), [...new Set(list)].sort()]);
}

// ---------------------------------------------------------------- emit
const lines = [];
const w = s => lines.push(s);
const rustStr = s => JSON.stringify(s);
function emitRanges(name, rs) {
  w(`static ${name}: &[(u32, u32)] = &[`);
  for (let i = 0; i < rs.length; i += 6) {
    w('    ' + rs.slice(i, i + 6).map(([a, b]) => `(0x${a.toString(16).toUpperCase()}, 0x${b.toString(16).toUpperCase()})`).join(', ') + ',');
  }
  w('];');
}
const ident = s => s.toUpperCase().replace(/[^A-Z0-9]/g, '_');
w('//! Unicode property and case-folding tables for the RegExp engine and the lexer.');
w('//!');
w(`//! Generated by \`tools/unicode/gen_tables.mjs\` for Unicode ${VERSION}. Do not edit by hand.`);
w('#![allow(clippy::unreadable_literal)]');
w('');
w(`pub const UNICODE_VERSION: &str = "${VERSION}";`);
w('');
const tables = {};
for (const kind of ['binary', 'gc', 'sc', 'scx']) {
  const names = [...kinds[kind].keys()].sort();
  tables[kind] = names;
  for (const n of names) emitRanges(`${kind.toUpperCase()}_${ident(n)}`, rangesOf(kinds[kind].get(n)));
  w('');
  w(`/// Canonical ${kind} property names (sorted) and their code point ranges.`);
  w(`pub static ${kind.toUpperCase()}: &[(&str, &[(u32, u32)])] = &[`);
  for (const n of names) w(`    (${rustStr(n)}, ${kind.toUpperCase()}_${ident(n)}),`);
  w('];');
  w('');
}
function emitAlias(name, map, idxOf) {
  const entries = [...map.entries()].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  w(`pub static ${name}: &[(&str, u16)] = &[`);
  for (const [a, canon] of entries) w(`    (${rustStr(a)}, ${idxOf(canon)}),`);
  w('];');
}
// Lone names: binary properties and General_Category values.
w('/// Lone property names: kind 0 = binary (index into BINARY), 1 = General_Category (index into GC).');
w('pub static LONE: &[(&str, u8, u16)] = &[');
for (const [a, [kind, canon]] of [...lone.entries()].sort((x, y) => (x[0] < y[0] ? -1 : 1))) {
  if (kind === 'binary') w(`    (${rustStr(a)}, 0, ${tables.binary.indexOf(canon)}),`);
  else if (kind === 'gc') w(`    (${rustStr(a)}, 1, ${tables.gc.indexOf(canon)}),`);
}
w('];');
w('');
emitAlias('GC_VALUES', valueAlias.gc, c => tables.gc.indexOf(c));
w('');
emitAlias('SCRIPT_VALUES', valueAlias.sc, c => tables.sc.indexOf(c));
w('');
w('/// Simple case folding orbits used with the `u`/`v` flags: each code point maps to the');
w('/// next member of its equivalence class (sorted by code point).');
emitRanges('FOLD_U_PAIRS', foldU);
w('pub static FOLD_U: &[(u32, u32)] = FOLD_U_PAIRS;');
w('');
w('/// Case-insensitive equivalence orbits without `u`/`v` (Canonicalize uses toUppercase).');
emitRanges('FOLD_LEGACY_PAIRS', foldLegacy);
w('pub static FOLD_LEGACY: &[(u32, u32)] = FOLD_LEGACY_PAIRS;');
w('');
w('/// Properties of strings (v flag only): every member string, sorted.');
w('pub static STRING_PROPS: &[(&str, &[&str])] = &[');
for (const [n, list] of strProps) {
  w(`    (${rustStr(n)}, &[`);
  for (let i = 0; i < list.length; i += 4) w('        ' + list.slice(i, i + 4).map(s => '"' + [...s].map(ch => '\\u{' + ch.codePointAt(0).toString(16).toUpperCase() + '}').join('') + '"').join(', ') + ',');
  w('    ]),');
}
w('];');
process.stdout.write(lines.join('\n') + '\n');
