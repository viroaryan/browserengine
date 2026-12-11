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

  // ---- Intl (en-US only) -----------------------------------------------------------------
  // A small, English-only Intl so pages that format numbers and dates keep working.
  // Built on first use: most pages never touch Intl, and its classes are the costliest
  // part of this prelude to set up.
  function makeIntl() {
    var Intl = {};
    function resolved(locales) {
      var l = Array.isArray(locales) ? locales[0] : locales;
      return typeof l === 'string' && l ? l : 'en-US';
    }
    function defIntl(C, methods) {
      C.supportedLocalesOf = function (l) { return [].concat(l || []); };
      var ks = O.keys(methods);
      for (var i = 0; i < ks.length; i++) {
        O.defineProperty(C.prototype, ks[i], { value: methods[ks[i]], writable: true, enumerable: false, configurable: true });
      }
      return C;
    }
    var NumberFormat = defIntl(function NumberFormat(locales, opts) {
      if (!(this instanceof NumberFormat)) return new NumberFormat(locales, opts);
      this._locale = resolved(locales);
      this._o = O.assign({}, opts || {});
    }, {
      format: function (x) { return formatNumber(x, this._o); },
      formatToParts: function (x) { return [{ type: 'literal', value: this.format(x) }]; },
      resolvedOptions: function () { return O.assign({ locale: this._locale, numberingSystem: 'latn', style: 'decimal' }, this._o); }
    });
    var DateTimeFormat = defIntl(function DateTimeFormat(locales, opts) {
      if (!(this instanceof DateTimeFormat)) return new DateTimeFormat(locales, opts);
      this._locale = resolved(locales);
      this._o = opts || {};
    }, {
      format: function (d) {
        var date = d === undefined ? new Date() : new Date(typeof d === 'number' ? d : +d);
        if (isNaN(date.getTime())) throw new RangeError('Invalid time value');
        var o = this._o, any = false;
        for (var k in { weekday: 1, year: 1, month: 1, day: 1, hour: 1, minute: 1, second: 1, dateStyle: 1, timeStyle: 1, fractionalSecondDigits: 1 }) if (o[k] !== undefined) any = true;
        return any ? date.toLocaleString(this._locale, o) : date.toLocaleDateString(this._locale, o);
      },
      formatToParts: function (d) { return [{ type: 'literal', value: this.format(d) }]; },
      formatRange: function (a, b) { return this.format(a) + ' – ' + this.format(b); },
      resolvedOptions: function () { return O.assign({ locale: this._locale, calendar: 'gregory', numberingSystem: 'latn', timeZone: Temporal.Now.timeZoneId() }, this._o); }
    });
    var Collator = defIntl(function Collator(locales, opts) {
      if (!(this instanceof Collator)) return new Collator(locales, opts);
      this._o = opts || {};
    }, {
      compare: function (a, b) {
        a = String(a); b = String(b);
        if (this._o.sensitivity === 'base' || this._o.sensitivity === 'accent') { a = a.toLowerCase(); b = b.toLowerCase(); }
        if (this._o.numeric) {
          var na = parseFloat(a), nb = parseFloat(b);
          if (!isNaN(na) && !isNaN(nb) && na !== nb) return na < nb ? -1 : 1;
        }
        return a < b ? -1 : a > b ? 1 : 0;
      },
      resolvedOptions: function () { return O.assign({ locale: 'en-US', usage: 'sort', sensitivity: 'variant' }, this._o); }
    });
    class PluralRules {
      constructor(locales, opts) { this._o = opts || {}; }
      select(n) {
        n = Number(n);
        if (this._o.type === 'ordinal') {
          var m10 = n % 10, m100 = n % 100;
          if (m10 === 1 && m100 !== 11) return 'one';
          if (m10 === 2 && m100 !== 12) return 'two';
          if (m10 === 3 && m100 !== 13) return 'few';
          return 'other';
        }
        return n === 1 ? 'one' : 'other';
      }
      resolvedOptions() { return O.assign({ locale: 'en-US', type: 'cardinal' }, this._o); }
      static supportedLocalesOf(l) { return [].concat(l || []); }
    }
    class RelativeTimeFormat {
      constructor(locales, opts) { this._o = opts || {}; }
      format(v, unit) {
        v = Number(v);
        var u = String(unit).replace(/s$/, '');
        if (this._o.numeric === 'auto') {
          if (v === 0 && u === 'day') return 'today';
          if (v === 1 && u === 'day') return 'tomorrow';
          if (v === -1 && u === 'day') return 'yesterday';
          if (v === 0) return 'this ' + u;
        }
        var abs = Math.abs(v), label = abs === 1 ? u : u + 's';
        return v < 0 || (v === 0 && 1 / v < 0) ? abs + ' ' + label + ' ago' : 'in ' + abs + ' ' + label;
      }
      resolvedOptions() { return O.assign({ locale: 'en-US', style: 'long', numeric: 'always' }, this._o); }
      static supportedLocalesOf(l) { return [].concat(l || []); }
    }
    class ListFormat {
      constructor(locales, opts) { this._o = opts || {}; }
      format(list) {
        var a = Array.from(list, String), word = this._o.type === 'disjunction' ? 'or' : 'and';
        if (a.length < 2) return a.join('');
        if (a.length === 2) return a[0] + ' ' + word + ' ' + a[1];
        return a.slice(0, -1).join(', ') + ', ' + word + ' ' + a[a.length - 1];
      }
    }
    class Segmenter {
      constructor(locales, opts) { this._o = opts || {}; }
      segment(input) {
        var s = String(input), gran = this._o.granularity || 'grapheme', segs = [];
        if (gran === 'word') {
          var re = /\w+|\s+|[^\w\s]+/g, m;
          while ((m = re.exec(s))) segs.push({ segment: m[0], index: m.index, input: s, isWordLike: /\w/.test(m[0]) });
        } else if (gran === 'sentence') {
          var re2 = /[^.!?]+[.!?]*\s*/g, m2;
          while ((m2 = re2.exec(s))) segs.push({ segment: m2[0], index: m2.index, input: s });
        } else {
          var i = 0;
          for (var ch of s) { segs.push({ segment: ch, index: i, input: s }); i += ch.length; }
        }
        var out = { containing: function (idx) { return segs.find(function (x) { return idx >= x.index && idx < x.index + x.segment.length; }); } };
        out[Symbol.iterator] = function () { return segs[Symbol.iterator](); };
        return out;
      }
    }
    class Locale {
      constructor(tag) { var t = String(tag); this.baseName = t; this.language = t.split('-')[0]; this.region = t.split('-')[1]; }
      toString() { return this.baseName; }
      maximize() { return this; }
      minimize() { return this; }
    }
    defAll(Intl, {
      NumberFormat: NumberFormat, DateTimeFormat: DateTimeFormat, Collator: Collator, PluralRules: PluralRules,
      RelativeTimeFormat: RelativeTimeFormat, ListFormat: ListFormat, Segmenter: Segmenter, Locale: Locale,
      getCanonicalLocales: function getCanonicalLocales(l) { return [].concat(l || []); },
      supportedValuesOf: function supportedValuesOf() { return []; }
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
