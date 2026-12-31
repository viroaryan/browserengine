// Generates crates/priti12/src/intl/datetime_data.rs, the date and time formatting data of
// Intl.DateTimeFormat, from the Unicode CLDR JSON packages.
//
//   npm install --no-save --legacy-peer-deps cldr-core@48.0.0 cldr-dates-full@48.0.0
//     cldr-numbers-full@48.0.0 cldr-cal-buddhist-full@48.0.0 cldr-cal-chinese-full@48.0.0
//     cldr-cal-coptic-full@48.0.0 cldr-cal-dangi-full@48.0.0 cldr-cal-ethiopic-full@48.0.0
//     cldr-cal-hebrew-full@48.0.0 cldr-cal-indian-full@48.0.0 cldr-cal-islamic-full@48.0.0
//     cldr-cal-japanese-full@48.0.0 cldr-cal-persian-full@48.0.0 cldr-cal-roc-full@48.0.0
//   (in a scratch folder that already holds the packages of gen_intl_locale_data.js; always
//   with --no-save, or npm removes the packages it was not asked for)
//   node tools/gen_intl_datetime_data.js <that folder>/node_modules > src/intl/datetime_data.rs
//   python3 tools/pack_intl_data.py src/intl/datetime_data.rs
//   (the packer stores the big tables compressed in src/intl/packed/; `--unpack` puts the
//   text back into the .rs file for reading or diffing)
//
// DATETIME_DATA has one section per locale (`@de`). A section holds the time zone names of
// the locale, then one block per calendar (`#gregorian`, `#generic`, `#chinese`, ...). The
// `generic` block holds the patterns that every non-Gregorian calendar inherits, and the
// block of such a calendar only holds what differs from `generic`. Each line is
// `key<TAB>value`; lists are joined with `|`.
//
// Keys of a calendar block:
//   m:<ctx>:<w>    month names (ctx f = format, s = stand-alone; w a/n/w), 1..12 or 1..13
//   ml:<ctx>:<w>   the Hebrew name of month 7 in a leap year (Adar II)
//   d:<ctx>:<w>    weekday names, Sunday first (w a/n/s/w)
//   p:<ctx>:<w>    day periods, `am=AM|pm=PM|noon=noon|morning1=...`
//   e:<w>          eras (w n = names, a = abbreviated, r = narrow), `0=BC|1=AD|0v=BCE|...`
//   df:<style>, tf:<style>, dt:<style>, dta:<style>  date, time, date-time and "at" patterns
//   af:<skeleton>  available formats
//   ai:<field>     append items
//   iv:<skeleton>  interval formats `<greatest difference>=<pattern>|...`; `ivf` the fallback
//   mp:<ctx>:<w>   leap month pattern of the lunisolar calendars
//   cy:<w>         the 60 cyclic year names of the lunisolar calendars
// Keys of the time zone names (before the first calendar block):
//   z:hour, z:gmt, z:gmt0, z:region, z:regionD, z:regionS, z:fallback
//   mz:<metazone>  `long generic|long standard|long daylight|short generic|short standard|short daylight`
//   zn:<zone>      zone-specific names in the same layout
//   ec:<zone>      exemplar city, where it is not the zone id's last part with `_` as space
'use strict';
const path = require('path');
const root = process.argv[2];
if (!root) {
  console.error('usage: node gen_intl_datetime_data.js <node_modules folder>');
  process.exit(1);
}
const req = (p) => require(path.join(root, p));
const coreVersion = req('cldr-core/package.json').version;

// The same locales as NUMBER_DATA in gen_intl_locale_data.js.
const LOCALES = ['en', 'en-GB', 'en-IN', 'en-AU', 'en-CA', 'hi', 'bn', 'ta', 'te', 'mr', 'gu', 'kn', 'ml',
  'pa', 'ur', 'or', 'as', 'ne', 'fr', 'fr-CA', 'de', 'de-CH', 'es', 'es-MX', 'pt', 'pt-PT', 'it', 'nl', 'sv', 'da',
  'nb', 'fi', 'pl', 'cs', 'ru', 'uk', 'tr', 'el', 'he', 'ar', 'fa', 'ja', 'ko', 'zh', 'zh-Hant', 'th', 'vi', 'id',
  'ms', 'ro', 'hu', 'sw', 'fil', 'sr', 'hr', 'bg', 'sk', 'sl', 'ca'];
const CALENDARS = ['gregorian', 'generic', 'buddhist', 'chinese', 'coptic', 'dangi', 'ethiopic', 'hebrew', 'indian',
  'islamic', 'japanese', 'persian', 'roc'];

const INVISIBLE = /[\u00ad\u061c\u180e\u200b-\u200f\u202a-\u202e\u2060-\u206f\ufeff]/g;
function rustStr(s) {
  return s
    .replace(/\\/g, '\\\\')
    .replace(/"/g, '\\"')
    .replace(INVISIBLE, (c) => `\\u{${c.charCodeAt(0).toString(16)}}`);
}
const out = [];
function emitRows(name, doc, rows) {
  out.push(`/// ${doc} (${rows.length} lines).`);
  out.push(`pub static ${name}: &str = "\\`);
  for (const [k, v] of rows) {
    if (/[\t\n]/.test(k) || /[\t\n]/.test(v)) throw new Error(`tab or newline in ${k}`);
    out.push(`${rustStr(k)}\\t${rustStr(v)}\\n\\`);
  }
  out.push('";');
  out.push('');
}
const join = (list) => {
  list = list.map((s) => (s === undefined ? '' : s));
  for (const s of list) if (s.includes('|')) throw new Error(`'|' in ${s}`);
  return list.join('|');
};

function calendarData(loc, cal) {
  const pkg = cal === 'gregorian' || cal === 'generic' ? 'cldr-dates-full' : `cldr-cal-${cal}-full`;
  return req(`${pkg}/main/${loc}/ca-${cal}.json`).main[loc].dates.calendars[cal];
}

const CTX = { format: 'f', 'stand-alone': 's' };
const W = { abbreviated: 'a', narrow: 'n', wide: 'w', short: 's' };
const DAYS = ['sun', 'mon', 'tue', 'wed', 'thu', 'fri', 'sat'];

function calendarRows(c) {
  const rows = new Map();
  const put = (k, v) => {
    if (v !== undefined && v !== null && v !== '') rows.set(k, v);
  };
  for (const [ctx, cx] of Object.entries(CTX)) {
    for (const [w, wx] of Object.entries(W)) {
      const months = c.months && c.months[ctx] && c.months[ctx][w];
      if (months) {
        const nums = Object.keys(months).filter((k) => /^\d+$/.test(k)).map(Number).sort((a, b) => a - b);
        put(`m:${cx}:${wx}`, join(nums.map((n) => months[n])));
        if (months['7-yeartype-leap']) put(`ml:${cx}:${wx}`, months['7-yeartype-leap']);
      }
      const days = c.days && c.days[ctx] && c.days[ctx][w];
      if (days) put(`d:${cx}:${wx}`, join(DAYS.map((d) => days[d])));
      const dp = c.dayPeriods && c.dayPeriods[ctx] && c.dayPeriods[ctx][w];
      if (dp) {
        const items = Object.keys(dp).filter((k) => !k.includes('-alt-')).sort().map((k) => `${k}=${dp[k]}`);
        put(`p:${cx}:${wx}`, join(items));
      }
      const mp = c.monthPatterns && c.monthPatterns[ctx] && c.monthPatterns[ctx][w];
      if (mp && mp.leap) put(`mp:${cx}:${wx}`, mp.leap);
    }
  }
  if (c.monthPatterns && c.monthPatterns.numeric) put('mp:num', c.monthPatterns.numeric.all.leap);
  if (c.cyclicNameSets && c.cyclicNameSets.years) {
    const ys = c.cyclicNameSets.years.format;
    for (const [w, wx] of Object.entries(W)) {
      if (ys[w]) put(`cy:${wx}`, join(Array.from({ length: 60 }, (_, i) => ys[w][i + 1])));
    }
  }
  if (c.eras) {
    for (const [k, wx] of [['eraNames', 'n'], ['eraAbbr', 'a'], ['eraNarrow', 'r']]) {
      const e = c.eras[k];
      if (!e) continue;
      const items = Object.keys(e).map((i) => `${i.replace('-alt-variant', 'v')}=${e[i]}`);
      put(`e:${wx}`, join(items));
    }
  }
  for (const s of ['full', 'long', 'medium', 'short']) {
    const pat = (x) => (typeof x === 'string' ? x : x && x._value);
    put(`df:${s}`, pat(c.dateFormats && c.dateFormats[s]));
    put(`tf:${s}`, pat(c.timeFormats && c.timeFormats[s]));
    put(`dt:${s}`, pat(c.dateTimeFormats && c.dateTimeFormats[s]));
    const at = c['dateTimeFormats-atTime'];
    put(`dta:${s}`, pat(at && at.standard && at.standard[s]));
  }
  const dtf = c.dateTimeFormats || {};
  for (const [k, v] of Object.entries(dtf.availableFormats || {})) {
    if (k.includes('-alt-') || k.includes('-count-')) continue;
    put(`af:${k}`, v);
  }
  for (const [k, v] of Object.entries(dtf.appendItems || {})) put(`ai:${k}`, v);
  for (const [k, v] of Object.entries(dtf.intervalFormats || {})) {
    if (k === 'intervalFormatFallback') {
      put('ivf', v);
      continue;
    }
    if (k.includes('-alt-')) continue;
    put(`iv:${k}`, join(Object.keys(v).filter((x) => !x.includes('-alt-')).map((x) => `${x}=${v[x]}`)));
  }
  return rows;
}

function zoneRows(loc) {
  const tz = req(`cldr-dates-full/main/${loc}/timeZoneNames.json`).main[loc].dates.timeZoneNames;
  const rows = [];
  rows.push(['z:hour', tz.hourFormat]);
  rows.push(['z:gmt', tz.gmtFormat]);
  rows.push(['z:gmt0', tz.gmtZeroFormat]);
  rows.push(['z:region', tz.regionFormat]);
  rows.push(['z:regionD', tz['regionFormat-type-daylight']]);
  rows.push(['z:regionS', tz['regionFormat-type-standard']]);
  rows.push(['z:fallback', tz.fallbackFormat]);
  const names = (n) => {
    const g = (w, t) => (n[w] && n[w][t]) || '';
    return join([g('long', 'generic'), g('long', 'standard'), g('long', 'daylight'),
      g('short', 'generic'), g('short', 'standard'), g('short', 'daylight')]);
  };
  for (const id of Object.keys(tz.metazone || {}).sort()) rows.push([`mz:${id}`, names(tz.metazone[id])]);
  const walk = (obj, prefix) => {
    for (const k of Object.keys(obj).sort()) {
      const v = obj[k];
      if (!v || typeof v !== 'object') continue;
      const id = prefix ? `${prefix}/${k}` : k;
      const leaf = v.exemplarCity !== undefined || v.long || v.short || v._type === 'zone';
      if (leaf) {
        if (v.long || v.short) rows.push([`zn:${id}`, names(v)]);
        const derived = k.replace(/_/g, ' ');
        // Exemplar cities only feed the generic location format ("Los Angeles Time"), the
        // last fallback before the GMT format; they are kept for English only.
        if (loc === 'en' && v.exemplarCity && v.exemplarCity !== derived) rows.push([`ec:${id}`, v.exemplarCity]);
      } else {
        walk(v, id);
      }
    }
  };
  walk(tz.zone || {}, '');
  return rows;
}

out.push('//! Date and time formatting data of `Intl.DateTimeFormat`, generated by');
out.push(`//! \`tools/gen_intl_datetime_data.js\` from the Unicode CLDR JSON packages (cldr-core ${coreVersion}).`);
out.push('//! Do not edit by hand. See the generator for the layout of the tables.');
out.push('');

// A regional locale (`en-GB`, `fr-CA`, `zh-Hant`) only keeps what differs from its base
// language; `datetime_data.rs` looks a missing key up in the base section.
const baseOf = (loc) => (loc.includes('-') ? loc.split('-')[0] : null);
function localeBlocks(loc) {
  const blocks = new Map();
  blocks.set('', new Map(zoneRows(loc)));
  const generic = calendarRows(calendarData(loc, 'generic'));
  for (const cal of CALENDARS) {
    const own = cal === 'generic' ? generic : calendarRows(calendarData(loc, cal));
    const kept = new Map();
    for (const [k, v] of own) {
      if (cal !== 'gregorian' && cal !== 'generic' && generic.get(k) === v) continue;
      kept.set(k, v);
    }
    blocks.set(cal, kept);
  }
  return blocks;
}
const rows = [];
const cache = new Map();
const blocksOf = (loc) => {
  if (!cache.has(loc)) cache.set(loc, localeBlocks(loc));
  return cache.get(loc);
};
for (const loc of LOCALES) {
  rows.push([`@${loc.toLowerCase()}`, '']);
  const own = blocksOf(loc);
  const base = baseOf(loc) ? blocksOf(baseOf(loc)) : null;
  for (const [cal, entries] of own) {
    if (cal) rows.push([`#${cal}`, '']);
    const b = base && base.get(cal);
    for (const [k, v] of entries) {
      if (b && b.get(k) === v) continue;
      rows.push([k, v]);
    }
    // A key the base has and the regional locale lacks is marked absent with `-`.
    if (b) for (const k of b.keys()) if (!entries.has(k)) rows.push([k, '-']);
  }
}
emitRows('DATETIME_DATA', 'CLDR date and time formatting data per locale (sections start with `@locale`)', rows);

// Day period rules (`B`): `locale<TAB>name=from-before|name@at|...` in minutes of the day.
const dpr = req('cldr-core/supplemental/dayPeriods.json').supplemental.dayPeriodRuleSet;
const minutes = (s) => {
  const [h, m] = s.split(':').map(Number);
  return h * 60 + m;
};
const ruleRows = [];
for (const loc of Object.keys(dpr).sort()) {
  const items = [];
  for (const [name, r] of Object.entries(dpr[loc])) {
    if (r._at !== undefined) items.push(`${name}@${minutes(r._at)}`);
    else items.push(`${name}=${minutes(r._from)}-${minutes(r._before)}`);
  }
  ruleRows.push([loc.toLowerCase().replace(/_/g, '-'), join(items)]);
}
emitRows('DAY_PERIOD_RULES', 'CLDR day period rules per language', ruleRows);

// Metazones: `zone<TAB>metazone@from@to|...` (from and to as `yyyy-MM-dd HH:mm`, empty
// for open ends), then `@golden<TAB>metazone=zone|...` the golden zone of each metazone.
const mz = req('cldr-core/supplemental/metaZones.json').supplemental.metaZones;
const mzRows = [];
const walkMz = (obj, prefix) => {
  for (const k of Object.keys(obj).sort()) {
    const v = obj[k];
    const id = prefix ? `${prefix}/${k}` : k;
    if (Array.isArray(v)) {
      const items = v.map((u) => {
        const x = u.usesMetazone;
        return `${x._mzone}@${x._from || ''}@${x._to || ''}`;
      });
      mzRows.push([id, join(items)]);
    } else {
      walkMz(v, id);
    }
  }
};
walkMz(mz.metazoneInfo.timezone, '');
const golden = [];
for (const m of mz.metazones) {
  const z = m.mapZone;
  if (z._territory === '001') golden.push(`${z._other}=${z._type}`);
}
mzRows.push(['@golden', join(golden)]);
emitRows('META_ZONES', 'CLDR metazone usage per time zone', mzRows);

process.stdout.write(out.join('\n'));
