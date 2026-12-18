// Generates crates/priti12/src/intl/collation_data.rs: the CLDR root collation (UCA 17
// allkeys_CLDR.txt), the reorder groups of its primary weights, and the CLDR 48 tailoring
// rules of every locale, for the collation engine in intl/collation.rs.
//
//   node tools/gen_intl_collation_data.mjs <allkeys_CLDR.txt> <collation-xml-dir> <@unicode/unicode-17.0.0 dir> > src/intl/collation_data.rs
//
// allkeys_CLDR.txt and the collation XML files come from the CLDR release-48 repository
// (common/uca, common/collation); the Unicode property data from the npm package
// @unicode/unicode-17.0.0 (install it with --no-save outside the repository).
import fs from 'node:fs';
import path from 'node:path';

const [allkeysPath, xmlDir, ucdDir] = process.argv.slice(2);
if (!allkeysPath || !xmlDir || !ucdDir) {
  console.error('usage: gen_intl_collation_data.mjs <allkeys_CLDR.txt> <xml dir> <unicode-17 dir>');
  process.exit(1);
}

// ---- Root collation elements ------------------------------------------------------------

const hex = (s) => parseInt(s, 16);
const CE_RE = /\[([.*])([0-9A-F]{4})\.([0-9A-F]{4})\.([0-9A-F]{4})\]/g;

// One collation element: pkey is the 32-bit primary (the UCA primary shifted left by 16, or
// both halves of an implicit weight pair), then secondary, tertiary and the variable flag.
function parseCes(text) {
  const raw = [];
  for (const m of text.matchAll(CE_RE)) {
    raw.push({ v: m[1] === '*', p: hex(m[2]), s: hex(m[3]), t: hex(m[4]) });
  }
  const out = [];
  for (let i = 0; i < raw.length; i++) {
    const c = raw[i];
    const n = raw[i + 1];
    if (c.p >= 0xfb00 && c.p <= 0xfbff && n && n.s === 0 && n.t === 0 && (n.p & 0x8000)) {
      out.push({ pkey: ((c.p << 16) | n.p) >>> 0, s: c.s, t: c.t, v: c.v });
      i++;
    } else {
      out.push({ pkey: (c.p << 16) >>> 0, s: c.s, t: c.t, v: c.v });
    }
  }
  return out;
}

const pack = (ce) => (BigInt(ce.pkey) << 32n) | (BigInt(ce.s) << 16n) | (BigInt(ce.t) << 8n) | (ce.v ? 1n : 0n);

const ceList = [];
const ceIndex = new Map(); // dedup identical CE sequences
const singles = [];
const contractions = [];
for (const line of fs.readFileSync(allkeysPath, 'utf8').split('\n')) {
  if (!line.trim() || line.startsWith('#') || line.startsWith('@')) continue;
  const [key, rest] = line.split(';');
  const cps = key.trim().split(/\s+/).map(hex);
  const ces = parseCes(rest.split('#')[0]);
  const sig = ces.map((c) => pack(c).toString(16)).join(',');
  let start = ceIndex.get(sig);
  if (start === undefined) {
    start = ceList.length;
    ceList.push(...ces);
    ceIndex.set(sig, start);
  }
  if (ces.length > 31) throw new Error('expansion too long: ' + line);
  const ref = (start << 5) | ces.length;
  if (cps.length === 1) singles.push([cps[0], ref, ces]);
  else contractions.push([String.fromCodePoint(...cps), ref]);
}
singles.sort((a, b) => a[0] - b[0]);
contractions.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));

// ---- Reorder groups ---------------------------------------------------------------------

async function rangesOf(dir, name) {
  const m = await import(path.join(ucdDir, dir, name, 'ranges.mjs'));
  return m.default.map((r) => [r.begin, r.end]);
}

const gcOf = new Map();
for (const [gc, group] of [
  ['Space_Separator', 'space'], ['Line_Separator', 'space'], ['Paragraph_Separator', 'space'], ['Control', 'space'],
  ['Punctuation', 'punct'],
  ['Currency_Symbol', 'currency'],
  ['Math_Symbol', 'symbol'], ['Modifier_Symbol', 'symbol'], ['Other_Symbol', 'symbol'],
  ['Decimal_Number', 'digit'],
]) {
  for (const [a, b] of await rangesOf('General_Category', gc)) for (let c = a; c < b; c++) gcOf.set(c, group);
}

// Long script names -> ISO 15924 codes, from the RegExp property tables.
const tables = fs.readFileSync(path.join(path.dirname(new URL(import.meta.url).pathname), '../src/unicode_tables.rs'), 'utf8');
const sv = tables.slice(tables.indexOf('pub static SCRIPT_VALUES'));
const byId = new Map();
for (const m of sv.slice(0, sv.indexOf('];')).matchAll(/\("([A-Za-z_]+)", (\d+)\)/g)) {
  if (!byId.has(m[2])) byId.set(m[2], []);
  byId.get(m[2]).push(m[1]);
}
const shortName = new Map();
for (const names of byId.values()) {
  const code = names.find((n) => /^[A-Z][a-z]{3}$/.test(n)) || names[0];
  for (const n of names) shortName.set(n, code);
}
const scriptOf = new Map();
for (const dir of fs.readdirSync(path.join(ucdDir, 'Script'))) {
  if (dir.includes('.')) continue;
  let code = shortName.get(dir);
  if (!code) throw new Error('no ISO code for script ' + dir);
  if (code === 'Hira') code = 'Kana';
  for (const [a, b] of await rangesOf('Script', dir)) for (let c = a; c < b; c++) scriptOf.set(c, code);
}

const votes = new Map(); // pkey -> Map(group -> count)
for (const [cp, , ces] of singles) {
  const ce = ces.find((c) => c.pkey !== 0);
  if (!ce || ce.pkey >= 0xfb000000) continue;
  let g = gcOf.get(cp);
  if (!g) {
    g = scriptOf.get(cp);
    if (!g || g === 'Zyyy' || g === 'Zinh') g = 'symbol';
  }
  if (!votes.has(ce.pkey)) votes.set(ce.pkey, new Map());
  const v = votes.get(ce.pkey);
  v.set(g, (v.get(g) || 0) + 1);
}
const groupRanges = [];
for (const pkey of [...votes.keys()].sort((a, b) => a - b)) {
  const g = [...votes.get(pkey)].sort((a, b) => b[1] - a[1])[0][0];
  const last = groupRanges[groupRanges.length - 1];
  if (last && last[2] === g) last[1] = pkey;
  else groupRanges.push([pkey, pkey, g]);
}
// The root order is space, punct, symbol, currency, digit, then the scripts. Letters among
// the symbols count as symbols, and symbols among the letters of a script belong to it.
const SPECIAL = new Set(['space', 'punct', 'symbol', 'currency', 'digit']);
const aPkey = singles.find((x) => x[0] === 0x61)[2][0].pkey;
const firstCurrency = groupRanges.findIndex((r) => r[2] === 'currency');
const firstDigit = groupRanges.findIndex((r) => r[2] === 'digit');
for (let i = 0; i < groupRanges.length; i++) {
  const r = groupRanges[i];
  if (r[2] === 'Zzzz') continue;
  if (r[0] >= aPkey) {
    if (SPECIAL.has(r[2])) r[2] = i > 0 ? groupRanges[i - 1][2] : r[2];
  } else if (i >= firstDigit) r[2] = 'digit';
  else if (i >= firstCurrency) r[2] = 'currency';
  else if (!SPECIAL.has(r[2])) r[2] = 'symbol';
}
for (let i = 1; i + 1 < groupRanges.length; i++) {
  const [p, r, n] = [groupRanges[i - 1], groupRanges[i], groupRanges[i + 1]];
  if (p[2] === n[2] && r[0] === r[1]) r[2] = p[2];
}
const merged = [];
for (const r of groupRanges) {
  const last = merged[merged.length - 1];
  if (last && last[2] === r[2]) last[1] = r[1];
  else merged.push([...r]);
}

// ---- Special reset positions ------------------------------------------------------------

let firstVar = null, lastVar = null, firstReg = null, lastReg = null;
let firstSecIg = null, lastSecIg = null, firstPrimIg = null, lastPrimIg = null;
const cmpCe = (a, b) => a.pkey - b.pkey || a.s - b.s || a.t - b.t;
const minCe = (cur, c) => (cur === null || cmpCe(c, cur) < 0 ? c : cur);
const maxCe = (cur, c) => (cur === null || cmpCe(c, cur) > 0 ? c : cur);
for (const c of ceList) {
  if (c.pkey === 0 && c.s === 0 && c.t !== 0) { firstSecIg = minCe(firstSecIg, c); lastSecIg = maxCe(lastSecIg, c); }
  else if (c.pkey === 0 && c.s !== 0) { firstPrimIg = minCe(firstPrimIg, c); lastPrimIg = maxCe(lastPrimIg, c); }
  else if (c.v) { firstVar = minCe(firstVar, c); lastVar = maxCe(lastVar, c); }
  else if (c.pkey !== 0 && c.pkey < 0xfb000000) { firstReg = minCe(firstReg, c); lastReg = maxCe(lastReg, c); }
}

// ---- Tailorings -------------------------------------------------------------------------

function stripComments(rules) {
  const lines = [];
  for (let line of rules.split('\n')) {
    let out = '';
    let quoted = false;
    for (let i = 0; i < line.length; i++) {
      const ch = line[i];
      if (ch === "'") quoted = !quoted;
      if (ch === '\\' && !quoted) { out += ch + (line[i + 1] || ''); i++; continue; }
      if (ch === '#' && !quoted) break;
      out += ch;
    }
    out = out.trim();
    if (out) lines.push(out);
  }
  return lines.join('\n');
}

const tailorings = [];
const defaults = [];
const SKIP = new Set(['unihan', 'private-unihan', 'big5han', 'gb2312han']);
for (const file of fs.readdirSync(xmlDir).filter((f) => f.endsWith('.xml')).sort()) {
  const tag = file.slice(0, -4).replace(/_/g, '-');
  const xml = fs.readFileSync(path.join(xmlDir, file), 'utf8');
  const dm = xml.match(/<defaultCollation>\s*([\w-]+)\s*<\/defaultCollation>/);
  if (dm) defaults.push([tag, dm[1]]);
  for (const m of xml.matchAll(/<collation\s+type=['"]([\w-]+)['"]([^>]*)>([\s\S]*?)<\/collation>/g)) {
    if (/\balt=/.test(m[2]) || SKIP.has(m[1])) continue;
    const cr = m[3].match(/<cr><!\[CDATA\[([\s\S]*?)\]\]><\/cr>/);
    tailorings.push([tag === 'root' ? 'und' : tag, m[1], cr ? stripComments(cr[1]) : '']);
  }
}

// ---- Output -----------------------------------------------------------------------------

// JSON escapes control characters as \uXXXX, which Rust spells \u{XXXX}; an escaped
// backslash (a rule's own `\u0041`) stays as it is.
const rs = (s) => JSON.stringify(s).replace(/\\(\\|u([0-9a-fA-F]{4}))/g, (m, _x, h) => (h ? `\\u{${h}}` : m))
  // Invisible, format and separator characters (bidi marks, ZWJ, soft hyphen) go out as
  // escapes: they can't be reviewed raw and clippy denies some of them in literals.
  .replace(/[\p{C}\p{Z}\u180E]/gu, (c) => (c === ' ' ? c : `\\u{${c.codePointAt(0).toString(16)}}`));
const ceHex = (c) => '0x' + pack(c).toString(16).toUpperCase();
const ceConst = (name, c) => `pub const ${name}: u64 = ${c ? ceHex(c) : "0"};\n`;
let out = '';
out += '//! CLDR 48 root collation (UCA 17.0 allkeys_CLDR.txt), the reorder groups of its primary\n';
out += '//! weights and the tailoring rules of every CLDR locale.\n//!\n';
out += '//! Generated by `tools/gen_intl_collation_data.mjs`. Do not edit by hand.\n';
out += '#![allow(clippy::unreadable_literal)]\n\n';
out += '/// Collation elements: `pkey << 32 | secondary << 16 | tertiary << 8 | variable`.\n';
out += 'pub static CES: &[u64] = &[\n';
for (let i = 0; i < ceList.length; i += 6) out += '    ' + ceList.slice(i, i + 6).map(ceHex).join(', ') + ',\n';
out += '];\n\n';
out += '/// Single code points: `(code point, start << 5 | length)` into `CES`, sorted.\n';
out += 'pub static SINGLES: &[(u32, u32)] = &[\n';
for (let i = 0; i < singles.length; i += 6) out += '    ' + singles.slice(i, i + 6).map(([c, r]) => `(0x${c.toString(16).toUpperCase()}, ${r})`).join(', ') + ',\n';
out += '];\n\n';
out += '/// Contractions: `(NFD string, start << 5 | length)`, sorted by string.\n';
out += 'pub static CONTRACTIONS: &[(&str, u32)] = &[\n';
for (const [s, r] of contractions) out += `    (${rs(s)}, ${r}),\n`;
out += '];\n\n';
out += '/// Reorder groups: `(first pkey, last pkey, group)` in root order.\n';
out += 'pub static GROUPS: &[(u32, u32, &str)] = &[\n';
for (const [a, b, g] of merged) out += `    (0x${a.toString(16).toUpperCase()}, 0x${b.toString(16).toUpperCase()}, ${rs(g)}),\n`;
out += '];\n\n';
out += ceConst('FIRST_SECONDARY_IGNORABLE', firstSecIg) + ceConst('LAST_SECONDARY_IGNORABLE', lastSecIg);
out += ceConst('FIRST_PRIMARY_IGNORABLE', firstPrimIg) + ceConst('LAST_PRIMARY_IGNORABLE', lastPrimIg);
out += ceConst('FIRST_VARIABLE', firstVar) + ceConst('LAST_VARIABLE', lastVar);
out += ceConst('FIRST_REGULAR', firstReg) + ceConst('LAST_REGULAR', lastReg);
out += '\n/// Default collation type per locale.\n';
out += 'pub static DEFAULT_TYPES: &[(&str, &str)] = &[\n';
for (const [t, d] of defaults) out += `    (${rs(t)}, ${rs(d)}),\n`;
out += '];\n\n';
out += '/// Tailoring rules: `(locale, collation type, rules)`, comments removed.\n';
out += 'pub static TAILORINGS: &[(&str, &str, &str)] = &[\n';
for (const [t, ty, r] of tailorings) out += `    (${rs(t)}, ${rs(ty)}, ${rs(r)}),\n`;
out += '];\n';
process.stdout.write(out);
