// Standard library pieces of priti12 written in JavaScript. Evaluated once per realm by
// `Vm::new`, after the native built-ins. Everything is defined non-enumerable, like the
// native built-ins, and only where nothing is defined yet.
(function () {
  'use strict';
  var g = globalThis;
  var O = Object;
  var defProp = O.defineProperty;
  function def(target, name, value) {
    if (target && !O.prototype.hasOwnProperty.call(target, name)) {
      defProp(target, name, { value: value, writable: true, configurable: true, enumerable: false });
    }
  }
  function defAll(target, methods) {
    for (var k in methods) def(target, k, methods[k]);
  }
  function toObj(v) {
    if (v == null) throw new TypeError('Cannot convert undefined or null to object');
    return O(v);
  }
  function toLen(v) {
    var n = Math.trunc(Number(v)) || 0;
    return n <= 0 ? 0 : Math.min(n, 9007199254740991);
  }
  function relIndex(v, len, dflt) {
    if (v === undefined) return dflt;
    var n = Math.trunc(Number(v)) || 0;
    return n < 0 ? Math.max(len + n, 0) : Math.min(n, len);
  }
  function isCallable(f) { return typeof f === 'function'; }

  // ---- Symbols ------------------------------------------------------------------------
  ['isConcatSpreadable', 'match', 'matchAll', 'replace', 'search', 'split', 'unscopables'].forEach(function (n) {
    if (!(n in Symbol)) defProp(Symbol, n, { value: Symbol('Symbol.' + n) });
  });

  // ---- Object -------------------------------------------------------------------------
  defAll(O, {
    getOwnPropertyDescriptors: function getOwnPropertyDescriptors(o) {
      var obj = toObj(o), out = {};
      Reflect.ownKeys(obj).forEach(function (k) {
        var d = O.getOwnPropertyDescriptor(obj, k);
        if (d !== undefined) out[k] = d;
      });
      return out;
    },
    seal: function seal(o) {
      if (o === null || (typeof o !== 'object' && typeof o !== 'function')) return o;
      Reflect.ownKeys(o).forEach(function (k) {
        var d = O.getOwnPropertyDescriptor(o, k);
        if (d && d.configurable) defProp(o, k, { configurable: false });
      });
      O.preventExtensions(o);
      return o;
    },
    isSealed: function isSealed(o) {
      if (o === null || (typeof o !== 'object' && typeof o !== 'function')) return true;
      if (O.isExtensible(o)) return false;
      return Reflect.ownKeys(o).every(function (k) { return !O.getOwnPropertyDescriptor(o, k).configurable; });
    },
    groupBy: function groupBy(items, fn) {
      var out = O.create(null), i = 0;
      for (var v of items) {
        var k = fn(v, i++);
        k = typeof k === 'symbol' ? k : String(k);
        (out[k] || (out[k] = [])).push(v);
      }
      return out;
    }
  });
  defAll(O.prototype, {
    __defineGetter__: function __defineGetter__(k, f) { defProp(toObj(this), k, { get: f, enumerable: true, configurable: true }); },
    __defineSetter__: function __defineSetter__(k, f) { defProp(toObj(this), k, { set: f, enumerable: true, configurable: true }); },
    __lookupGetter__: function __lookupGetter__(k) {
      for (var o = toObj(this); o; o = O.getPrototypeOf(o)) {
        var d = O.getOwnPropertyDescriptor(o, k);
        if (d) return d.get;
      }
      return undefined;
    },
    __lookupSetter__: function __lookupSetter__(k) {
      for (var o = toObj(this); o; o = O.getPrototypeOf(o)) {
        var d = O.getOwnPropertyDescriptor(o, k);
        if (d) return d.set;
      }
      return undefined;
    }
  });

  // ---- Array --------------------------------------------------------------------------
  var AP = Array.prototype;
  defAll(AP, {
    toReversed: function toReversed() {
      var o = toObj(this), len = toLen(o.length), out = new Array(len);
      for (var i = 0; i < len; i++) out[i] = o[len - 1 - i];
      return out;
    },
    toSorted: function toSorted(cmp) {
      if (cmp !== undefined && !isCallable(cmp)) throw new TypeError('The comparison function must be either a function or undefined');
      return AP.slice.call(toObj(this)).sort(cmp);
    },
    toSpliced: function toSpliced(start, skip) {
      var copy = AP.slice.call(toObj(this));
      AP.splice.apply(copy, arguments.length === 0 ? [] : arguments.length === 1 ? [start] : [start, skip].concat(AP.slice.call(arguments, 2)));
      return copy;
    },
    with: function (index, value) {
      var o = toObj(this), len = toLen(o.length);
      var i = Math.trunc(Number(index)) || 0;
      if (i < 0) i += len;
      if (i < 0 || i >= len) throw new RangeError('Invalid index : ' + index);
      var out = AP.slice.call(o);
      out[i] = value;
      return out;
    }
  });

  // ---- String -------------------------------------------------------------------------
  var SP = String.prototype;
  defAll(SP, { trimLeft: SP.trimStart, trimRight: SP.trimEnd });
  // B.2.2.2 CreateHTML: the string first, then the attribute value; each method has its
  // own name, and length 1 with an attribute and 0 without.
  function html(name, tag, attr) {
    function open(self) {
      if (self == null) throw new TypeError('String.prototype.' + name + ' called on null or undefined');
      return String(self);
    }
    var f = attr
      ? function (v) { var s = open(this); return '<' + tag + ' ' + attr + '="' + String(v).replace(/"/g, '&quot;') + '">' + s + '</' + tag + '>'; }
      : function () { var s = open(this); return '<' + tag + '>' + s + '</' + tag + '>'; };
    Object.defineProperty(f, 'name', { value: name });
    return f;
  }
  defAll(SP, {
    anchor: html('anchor', 'a', 'name'), big: html('big', 'big'), blink: html('blink', 'blink'), bold: html('bold', 'b'),
    fixed: html('fixed', 'tt'), fontcolor: html('fontcolor', 'font', 'color'), fontsize: html('fontsize', 'font', 'size'),
    italics: html('italics', 'i'), link: html('link', 'a', 'href'), small: html('small', 'small'), strike: html('strike', 'strike'),
    sub: html('sub', 'sub'), sup: html('sup', 'sup')
  });

  // ---- Number formatting (en-US) ------------------------------------------------------
  function group(intPart, sep) {
    return intPart.replace(/\B(?=(\d{3})+(?!\d))/g, sep);
  }
  function formatNumber(x, opts) {
    opts = opts || {};
    x = Number(x);
    if (x !== x) return 'NaN';
    if (!isFinite(x)) return x < 0 ? '-∞' : '∞';
    var style = opts.style || 'decimal';
    if (style === 'percent') x = x * 100;
    var minF = opts.minimumFractionDigits, maxF = opts.maximumFractionDigits;
    if (style === 'currency') { if (minF === undefined) minF = 2; if (maxF === undefined) maxF = Math.max(2, minF); }
    if (minF === undefined) minF = 0;
    if (maxF === undefined) maxF = Math.max(minF, style === 'percent' ? 0 : 3);
    var neg = x < 0 || (x === 0 && 1 / x < 0 && opts.signDisplay === 'negative');
    var s = Math.abs(x).toFixed(Math.min(Math.max(maxF, 0), 100));
    if (s.indexOf('.') >= 0) {
      s = s.replace(/0+$/, '');
      var dot = s.indexOf('.'), frac = s.length - dot - 1;
      if (frac < minF) s += new Array(minF - frac + 1).join('0');
      if (s[s.length - 1] === '.') s = s.slice(0, -1);
    } else if (minF > 0) {
      s += '.' + new Array(minF + 1).join('0');
    }
    var parts = s.split('.');
    if (opts.minimumIntegerDigits) while (parts[0].length < opts.minimumIntegerDigits) parts[0] = '0' + parts[0];
    if (opts.useGrouping !== false) parts[0] = group(parts[0], ',');
    s = parts.join('.');
    if (style === 'percent') s += '%';
    if (style === 'currency') {
      var sym = { USD: '$', EUR: '€', GBP: '£', INR: '₹', JPY: '¥', CNY: 'CN¥' }[String(opts.currency).toUpperCase()];
      s = (sym || (String(opts.currency).toUpperCase() + ' ')) + s;
    }
    return (neg && x !== 0 ? '-' : '') + s;
  }
  defProp(Number.prototype, 'toLocaleString', {
    value: function toLocaleString(locales, opts) { return formatNumber(Number.prototype.valueOf.call(this), opts); },
    writable: true, configurable: true
  });

  // ---- RegExp -------------------------------------------------------------------------

  // ---- Errors ---------------------------------------------------------------------------
  def(Error, 'captureStackTrace', function captureStackTrace(target) {
    if (target !== null && typeof target === 'object') {
      // Drop the first frame: it is this function.
      var frames = String(new Error().stack).split('\n').slice(2).join('\n');
      var head = String(target.name || 'Error') + (target.message ? ': ' + target.message : '');
      defProp(target, 'stack', { value: frames ? head + '\n' + frames : head, writable: true, configurable: true });
    }
  });
  if (!('stackTraceLimit' in Error)) Error.stackTraceLimit = 10;

  // ---- escape / unescape (Annex B) ------------------------------------------------------
  // Plain loops (no RegExp use, so the legacy RegExp.lastMatch statics stay untouched).
  // A template literal is ToString, which throws for a Symbol.
  def(g, 'escape', function escape(s) {
    s = `${s}`;
    var out = '';
    for (var i = 0; i < s.length; i++) {
      var c = s.charCodeAt(i);
      if ((c >= 65 && c <= 90) || (c >= 97 && c <= 122) || (c >= 48 && c <= 57) ||
          c === 64 || c === 42 || c === 95 || c === 43 || c === 45 || c === 46 || c === 47) out += s[i];
      else if (c < 256) out += '%' + (c < 16 ? '0' : '') + c.toString(16).toUpperCase();
      else out += '%u' + ('000' + c.toString(16).toUpperCase()).slice(-4);
    }
    return out;
  });
  function hexv(c) {
    return c >= 48 && c <= 57 ? c - 48 : c >= 65 && c <= 70 ? c - 55 : c >= 97 && c <= 102 ? c - 87 : -1;
  }
  def(g, 'unescape', function unescape(s) {
    s = `${s}`;
    var out = '', n = s.length;
    for (var i = 0; i < n; i++) {
      var ch = s[i];
      if (ch === '%') {
        if (i + 5 < n && s[i + 1] === 'u') {
          var a = hexv(s.charCodeAt(i + 2)), b = hexv(s.charCodeAt(i + 3)), c = hexv(s.charCodeAt(i + 4)), d = hexv(s.charCodeAt(i + 5));
          if ((a | b | c | d) >= 0) { out += String.fromCharCode((a << 12) | (b << 8) | (c << 4) | d); i += 5; continue; }
        }
        if (i + 2 < n) {
          var h = hexv(s.charCodeAt(i + 1)), l = hexv(s.charCodeAt(i + 2));
          if ((h | l) >= 0) { out += String.fromCharCode((h << 4) | l); i += 2; continue; }
        }
      }
      out += ch;
    }
    return out;
  });

  // ---- Intl (Multi-Locale CLDR engine backed by native Rust hooks) -----------------------
  // Built lazily on first globalThis.Intl access; delegates all formatting, collation,
  // pluralization, display names, and UAX #29 segmentation to priti12::intl (18 CLDR locales).
  function makeIntl() {
    var Intl = {};
    var _nfFmt = g.__pritiIntlNfFormat, _nfParts = g.__pritiIntlNfParts;
    var _dtfFmt = g.__pritiIntlDtfFormat, _dtfParts = g.__pritiIntlDtfParts;
    var _prSel = g.__pritiIntlPluralSelect, _colCmp = g.__pritiIntlColCompare;
    var _rtfFmt = g.__pritiIntlRtfFormat, _lfParts = g.__pritiIntlListParts;
    var _dnOf = g.__pritiIntlDisplayName, _segRun = g.__pritiIntlSegment;
    var _locParse = g.__pritiIntlLocaleParse, _supported = g.__pritiIntlSupported;
    var _resolveLoc = g.__pritiIntlResolve;

    function resolveLoc(locales) {
      return _resolveLoc(locales);
    }
    function defIntl(C, methods) {
      C.supportedLocalesOf = function (l) { return _supported(l); };
      var ks = O.keys(methods);
      for (var i = 0; i < ks.length; i++) {
        O.defineProperty(C.prototype, ks[i], { value: methods[ks[i]], writable: true, enumerable: false, configurable: true });
      }
      return C;
    }

    var NumberFormat = defIntl(function NumberFormat(locales, opts) {
      if (!(this instanceof NumberFormat)) return new NumberFormat(locales, opts);
      this._rawLocale = locales === undefined ? 'en-US' : locales;
      this._locale = resolveLoc(locales);
      this._o = O.assign({}, opts || {});
      // Eagerly validate options (e.g. style:'currency' without currency throws TypeError).
      _nfFmt(this._rawLocale, this._o, 0);
    }, {
      format: function (x) { return _nfFmt(this._rawLocale, this._o, x); },
      formatToParts: function (x) { return _nfParts(this._rawLocale, this._o, x); },
      formatRange: function (a, b) { return this.format(a) + ' – ' + this.format(b); },
      resolvedOptions: function () {
        return O.assign({ locale: this._locale, numberingSystem: 'latn', style: 'decimal', notation: 'standard' }, this._o);
      }
    });

    var DateTimeFormat = defIntl(function DateTimeFormat(locales, opts) {
      if (!(this instanceof DateTimeFormat)) return new DateTimeFormat(locales, opts);
      this._rawLocale = locales === undefined ? 'en-US' : locales;
      this._locale = resolveLoc(locales);
      this._o = O.assign({}, opts || {});
    }, {
      format: function (d) {
        var ms = d === undefined ? Date.now() : (typeof d === 'number' ? d : +new Date(d));
        return _dtfFmt(this._rawLocale, this._o, ms);
      },
      formatToParts: function (d) {
        var ms = d === undefined ? Date.now() : (typeof d === 'number' ? d : +new Date(d));
        return _dtfParts(this._rawLocale, this._o, ms);
      },
      formatRange: function (a, b) { return this.format(a) + ' – ' + this.format(b); },
      resolvedOptions: function () {
        return O.assign({ locale: this._locale, calendar: 'gregory', numberingSystem: 'latn', timeZone: this._o.timeZone || 'UTC' }, this._o);
      }
    });

    var Collator = defIntl(function Collator(locales, opts) {
      if (!(this instanceof Collator)) return new Collator(locales, opts);
      this._rawLocale = locales === undefined ? 'en-US' : locales;
      this._locale = resolveLoc(locales);
      this._o = O.assign({}, opts || {});
    }, {
      compare: function (a, b) { return _colCmp(this._rawLocale, this._o, a, b); },
      resolvedOptions: function () {
        return O.assign({ locale: this._locale, usage: 'sort', sensitivity: 'variant', numeric: false, ignorePunctuation: false, caseFirst: 'false' }, this._o);
      }
    });

    class PluralRules {
      constructor(locales, opts) {
        this._rawLocale = locales === undefined ? 'en-US' : locales;
        this._locale = resolveLoc(locales);
        this._o = O.assign({}, opts || {});
      }
      select(n) { return _prSel(this._rawLocale, this._o, n); }
      resolvedOptions() { return O.assign({ locale: this._locale, type: 'cardinal' }, this._o); }
      static supportedLocalesOf(l) { return _supported(l); }
    }

    class RelativeTimeFormat {
      constructor(locales, opts) {
        this._rawLocale = locales === undefined ? 'en-US' : locales;
        this._locale = resolveLoc(locales);
        this._o = O.assign({}, opts || {});
      }
      format(v, unit) { return _rtfFmt(this._rawLocale, this._o, v, unit); }
      formatToParts(v, unit) { return [{ type: 'literal', value: this.format(v, unit) }]; }
      resolvedOptions() { return O.assign({ locale: this._locale, style: 'long', numeric: 'always' }, this._o); }
      static supportedLocalesOf(l) { return _supported(l); }
    }

    class ListFormat {
      constructor(locales, opts) {
        this._rawLocale = locales === undefined ? 'en-US' : locales;
        this._locale = resolveLoc(locales);
        this._o = O.assign({}, opts || {});
      }
      formatToParts(list) { return _lfParts(this._rawLocale, this._o, Array.from(list, String)); }
      format(list) {
        var parts = this.formatToParts(list), s = '';
        for (var i = 0; i < parts.length; i++) s += parts[i].value;
        return s;
      }
      resolvedOptions() { return O.assign({ locale: this._locale, type: 'conjunction', style: 'long' }, this._o); }
      static supportedLocalesOf(l) { return _supported(l); }
    }

    class DisplayNames {
      constructor(locales, opts) {
        if (!opts || !opts.type) throw new TypeError('Intl.DisplayNames requires options.type');
        this._rawLocale = locales === undefined ? 'en-US' : locales;
        this._locale = resolveLoc(locales);
        this._o = O.assign({}, opts);
      }
      of(code) { return _dnOf(this._rawLocale, this._o.type, String(code), this._o); }
      resolvedOptions() { return O.assign({ locale: this._locale, style: 'long', fallback: 'code' }, this._o); }
      static supportedLocalesOf(l) { return _supported(l); }
    }

    class Segmenter {
      constructor(locales, opts) {
        this._rawLocale = locales === undefined ? 'en-US' : locales;
        this._locale = resolveLoc(locales);
        this._o = O.assign({ granularity: 'grapheme' }, opts || {});
      }
      segment(input) {
        var s = String(input), segs = _segRun(this._o.granularity, s);
        var out = {
          containing: function (idx) {
            idx = Number(idx);
            if (isNaN(idx) || idx < 0 || idx >= s.length) return undefined;
            for (var i = 0; i < segs.length; i++) {
              if (idx >= segs[i].index && idx < segs[i].index + segs[i].segment.length) return segs[i];
            }
            return undefined;
          }
        };
        out[Symbol.iterator] = function () { return segs[Symbol.iterator](); };
        return out;
      }
      resolvedOptions() { return { locale: this._locale, granularity: this._o.granularity }; }
      static supportedLocalesOf(l) { return _supported(l); }
    }

    class Locale {
      constructor(tag, opts) {
        var info = _locParse(String(tag), opts || {});
        this._tag = info.tag;
        this.baseName = info.baseName;
        this.language = info.language;
        this.script = info.script;
        this.region = info.region;
        this.calendar = info.calendar;
        this.numberingSystem = info.numberingSystem;
        this.hourCycle = info.hourCycle;
      }
      toString() { return this._tag; }
      maximize() { return new Locale(this._tag, { mode: 'maximize' }); }
      minimize() { return new Locale(this._tag, { mode: 'minimize' }); }
    }

    defAll(Intl, {
      NumberFormat: NumberFormat, DateTimeFormat: DateTimeFormat, Collator: Collator, PluralRules: PluralRules,
      RelativeTimeFormat: RelativeTimeFormat, ListFormat: ListFormat, DisplayNames: DisplayNames,
      Segmenter: Segmenter, Locale: Locale,
      getCanonicalLocales: function getCanonicalLocales(l) {
        if (l === undefined) return [];
        var list = Array.isArray(l) ? l : [l], out = [];
        for (var i = 0; i < list.length; i++) {
          var tag = _locParse(String(list[i]), {}).tag;
          if (out.indexOf(tag) < 0) out.push(tag);
        }
        return out;
      },
      supportedValuesOf: function supportedValuesOf(key) {
        if (key === 'calendar') return ['gregory', 'iso8601', 'indian'];
        if (key === 'numberingSystem') return ['latn', 'deva', 'beng', 'gujr', 'guru', 'knda', 'mlym', 'taml', 'telu', 'arab', 'arabext'];
        if (key === 'currency') return ['INR', 'USD', 'EUR', 'GBP', 'JPY', 'CNY', 'KRW', 'RUB', 'BRL', 'AED', 'SAR'];
        if (key === 'timeZone') return ['UTC', 'Asia/Kolkata', 'Asia/Dubai', 'Asia/Tokyo', 'Asia/Shanghai', 'Europe/London', 'Europe/Paris', 'America/New_York', 'America/Los_Angeles'];
        if (key === 'unit') return ['kilometer', 'meter', 'centimeter', 'millimeter', 'mile', 'kilogram', 'gram', 'liter', 'celsius', 'fahrenheit', 'percent', 'byte', 'kilobyte', 'megabyte', 'gigabyte', 'terabyte', 'second', 'minute', 'hour', 'day'];
        throw new RangeError('Invalid key for Intl.supportedValuesOf: ' + key);
      }
    });
    defProp(Intl, Symbol.toStringTag, { value: 'Intl', configurable: true });
    return Intl;
  }
  if (!O.prototype.hasOwnProperty.call(g, 'Intl')) {
    var settle = function (v) { defProp(g, 'Intl', { value: v, writable: true, configurable: true, enumerable: false }); };
    defProp(g, 'Intl', {
      get: function () { var v = makeIntl(); settle(v); return v; },
      set: settle,
      configurable: true,
      enumerable: false
    });
  }
})();
