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
})();
