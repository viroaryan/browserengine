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
    copyWithin: function copyWithin(target, start, end) {
      var o = toObj(this), len = toLen(o.length);
      var to = relIndex(target, len, 0), from = relIndex(start, len, 0), fin = relIndex(end, len, len);
      var count = Math.min(fin - from, len - to);
      if (from < to && to < from + count) {
        for (var i = count - 1; i >= 0; i--) {
          if (from + i in o) o[to + i] = o[from + i]; else delete o[to + i];
        }
      } else {
        for (var j = 0; j < count; j++) {
          if (from + j in o) o[to + j] = o[from + j]; else delete o[to + j];
        }
      }
      return o;
    },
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
  def(Array, 'fromAsync', async function fromAsync(items, mapFn, thisArg) {
    var out = [], i = 0;
    if (items != null && (items[Symbol.asyncIterator] || items[Symbol.iterator])) {
      for await (var v of items) out.push(mapFn ? await mapFn.call(thisArg, v, i++) : v);
    } else {
      var o = toObj(items), len = toLen(o.length);
      for (; i < len; i++) { var x = await o[i]; out.push(mapFn ? await mapFn.call(thisArg, x, i) : x); }
    }
    return out;
  });

  // ---- String -------------------------------------------------------------------------
  var SP = String.prototype;
  def(String, 'raw', function raw(strings) {
    var r = toObj(toObj(strings).raw), len = toLen(r.length), out = '';
    for (var i = 0; i < len; i++) {
      out += String(r[i]);
      if (i + 1 < len && i + 1 < arguments.length) out += String(arguments[i + 1]);
    }
    return out;
  });
  defAll(SP, {
    trimLeft: SP.trimStart,
    trimRight: SP.trimEnd,
    // Unicode normalization tables are not built in yet: strings are returned unchanged,
    // which is already correct for text that is in NFC (nearly all web text).
    normalize: function normalize(form) {
      var f = form === undefined ? 'NFC' : String(form);
      if (['NFC', 'NFD', 'NFKC', 'NFKD'].indexOf(f) < 0) throw new RangeError('The normalization form should be one of NFC, NFD, NFKC, NFKD.');
      return String(this);
    },
    isWellFormed: function isWellFormed() {
      var s = String(this);
      for (var i = 0; i < s.length; i++) {
        var c = s.charCodeAt(i);
        if (c >= 0xD800 && c <= 0xDBFF) {
          var n = s.charCodeAt(i + 1);
          if (!(n >= 0xDC00 && n <= 0xDFFF)) return false;
          i++;
        } else if (c >= 0xDC00 && c <= 0xDFFF) return false;
      }
      return true;
    },
    toWellFormed: function toWellFormed() {
      var s = String(this), out = '';
      for (var i = 0; i < s.length; i++) {
        var c = s.charCodeAt(i);
        if (c >= 0xD800 && c <= 0xDBFF) {
          var n = s.charCodeAt(i + 1);
          if (n >= 0xDC00 && n <= 0xDFFF) { out += s[i] + s[i + 1]; i++; } else out += '�';
        } else if (c >= 0xDC00 && c <= 0xDFFF) out += '�';
        else out += s[i];
      }
      return out;
    }
  });
  function html(tag, attr) {
    return function (v) {
      var a = attr ? ' ' + attr + '="' + String(v).replace(/"/g, '&quot;') + '"' : '';
      return '<' + tag + a + '>' + String(this) + '</' + tag + '>';
    };
  }
  defAll(SP, {
    anchor: html('a', 'name'), big: html('big'), blink: html('blink'), bold: html('b'),
    fixed: html('tt'), fontcolor: html('font', 'color'), fontsize: html('font', 'size'),
    italics: html('i'), link: html('a', 'href'), small: html('small'), strike: html('strike'),
    sub: html('sub'), sup: html('sup')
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

  // ---- Date (the engine has no time-zone database: local time is UTC) -----------------
  var DP = Date.prototype;
  var DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
  var MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  var LONG_MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
  var LONG_DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
  function p2(n) { return (n < 10 ? '0' : '') + n; }
  function valid(d) { return !isNaN(DP.getTime.call(d)); }
  function yearStr(y) { return y < 0 ? '-' + String(-y).padStart(6, '0') : String(y).padStart(4, '0'); }
  function dateString(d) { return DAYS[d.getUTCDay()] + ' ' + MONTHS[d.getUTCMonth()] + ' ' + p2(d.getUTCDate()) + ' ' + yearStr(d.getUTCFullYear()); }
  function timeString(d) { return p2(d.getUTCHours()) + ':' + p2(d.getUTCMinutes()) + ':' + p2(d.getUTCSeconds()) + ' GMT+0000 (Coordinated Universal Time)'; }
  function localeDate(d) { return (d.getUTCMonth() + 1) + '/' + d.getUTCDate() + '/' + d.getUTCFullYear(); }
  function localeTime(d) {
    var h = d.getUTCHours();
    return ((h % 12) || 12) + ':' + p2(d.getUTCMinutes()) + ':' + p2(d.getUTCSeconds()) + ' ' + (h < 12 ? 'AM' : 'PM');
  }
  function replaceMethod(target, name, fn) { defProp(target, name, { value: fn, writable: true, configurable: true }); }
  replaceMethod(DP, 'toString', function toString() { return valid(this) ? dateString(this) + ' ' + timeString(this) : 'Invalid Date'; });
  replaceMethod(DP, 'toDateString', function toDateString() { return valid(this) ? dateString(this) : 'Invalid Date'; });
  replaceMethod(DP, 'toTimeString', function toTimeString() { return valid(this) ? timeString(this) : 'Invalid Date'; });
  replaceMethod(DP, 'toLocaleDateString', function toLocaleDateString(l, o) { return valid(this) ? (o ? formatDate(this, o) : localeDate(this)) : 'Invalid Date'; });
  replaceMethod(DP, 'toLocaleTimeString', function toLocaleTimeString() { return valid(this) ? localeTime(this) : 'Invalid Date'; });
  replaceMethod(DP, 'toLocaleString', function toLocaleString(l, o) { return valid(this) ? (o ? formatDate(this, o) : localeDate(this) + ', ' + localeTime(this)) : 'Invalid Date'; });
  def(DP, 'toGMTString', DP.toUTCString);
  def(DP, 'getYear', function getYear() { return this.getFullYear() - 1900; });
  def(DP, 'setYear', function setYear(y) {
    y = Number(y);
    if (y >= 0 && y <= 99) y += 1900;
    return this.setFullYear(y);
  });
  function formatDate(d, o) {
    var parts = [];
    var datePart = [];
    if (o.weekday) datePart.push(o.weekday === 'long' ? LONG_DAYS[d.getUTCDay()] : DAYS[d.getUTCDay()]);
    var m = d.getUTCMonth(), day = d.getUTCDate(), y = d.getUTCFullYear();
    if (o.month === 'long' || o.month === 'short') {
      var mn = o.month === 'long' ? LONG_MONTHS[m] : MONTHS[m];
      var md = mn + (o.day ? ' ' + day : '');
      datePart.push(o.year ? md + ', ' + (o.year === '2-digit' ? p2(y % 100) : y) : md);
    } else if (o.month || o.day || o.year) {
      var bits = [];
      if (o.month) bits.push(o.month === '2-digit' ? p2(m + 1) : m + 1);
      if (o.day) bits.push(o.day === '2-digit' ? p2(day) : day);
      if (o.year) bits.push(o.year === '2-digit' ? p2(y % 100) : y);
      datePart.push(bits.join('/'));
    }
    if (datePart.length) parts.push(datePart.join(', '));
    if (o.hour || o.minute || o.second) {
      var h = d.getUTCHours(), h12 = o.hour12 !== false && o.hourCycle !== 'h23';
      var t = [];
      if (o.hour) t.push(h12 ? String((h % 12) || 12) : (o.hour === '2-digit' ? p2(h) : String(h)));
      if (o.minute) t.push(p2(d.getUTCMinutes()));
      if (o.second) t.push(p2(d.getUTCSeconds()));
      parts.push(t.join(':') + (h12 && o.hour ? ' ' + (h < 12 ? 'AM' : 'PM') : ''));
    }
    return parts.length ? parts.join(', ') : localeDate(d);
  }

  // ---- RegExp -------------------------------------------------------------------------
  def(RegExp.prototype, 'compile', function compile() { return this; });

  // ---- Set methods (ES2025) -----------------------------------------------------------
  function setLike(o) {
    if (o == null || typeof o.has !== 'function' || typeof o.keys !== 'function') throw new TypeError('The argument must be set-like');
    return o;
  }
  function keysOf(o) { var out = []; var it = o.keys(); for (var r = it.next(); !r.done; r = it.next()) out.push(r.value); return out; }
  var SetP = Set.prototype;
  defAll(SetP, {
    union: function union(other) { var s = new Set(this); keysOf(setLike(other)).forEach(function (v) { s.add(v); }); return s; },
    intersection: function intersection(other) { setLike(other); var s = new Set(); this.forEach(function (v) { if (other.has(v)) s.add(v); }); return s; },
    difference: function difference(other) { setLike(other); var s = new Set(); this.forEach(function (v) { if (!other.has(v)) s.add(v); }); return s; },
    symmetricDifference: function symmetricDifference(other) {
      var self = this, s = new Set(this);
      keysOf(setLike(other)).forEach(function (v) { if (self.has(v)) s.delete(v); else s.add(v); });
      return s;
    },
    isSubsetOf: function isSubsetOf(other) { setLike(other); var ok = true; this.forEach(function (v) { if (!other.has(v)) ok = false; }); return ok; },
    isSupersetOf: function isSupersetOf(other) { var self = this; return keysOf(setLike(other)).every(function (v) { return self.has(v); }); },
    isDisjointFrom: function isDisjointFrom(other) { setLike(other); var ok = true; this.forEach(function (v) { if (other.has(v)) ok = false; }); return ok; }
  });

  // ---- Typed arrays --------------------------------------------------------------------
  var TAP = O.getPrototypeOf(Uint8Array.prototype);
  defAll(TAP, {
    with: function (index, value) {
      var len = this.length, i = Math.trunc(Number(index)) || 0;
      if (i < 0) i += len;
      if (i < 0 || i >= len) throw new RangeError('Invalid typed array index');
      var out = this.slice();
      out[i] = value;
      return out;
    },
    toReversed: function toReversed() { return this.slice().reverse(); },
    toSorted: function toSorted(cmp) { return this.slice().sort(cmp); }
  });

  // ---- Errors ---------------------------------------------------------------------------
  if (typeof g.AggregateError !== 'function') {
    var AggregateError = function AggregateError(errors, message) {
      if (!(this instanceof AggregateError)) return new AggregateError(errors, message);
      if (message !== undefined) defProp(this, 'message', { value: String(message), writable: true, configurable: true });
      defProp(this, 'errors', { value: Array.from(errors), writable: true, configurable: true });
    };
    AggregateError.prototype = O.create(Error.prototype, {
      constructor: { value: AggregateError, writable: true, configurable: true },
      name: { value: 'AggregateError', writable: true, configurable: true },
      message: { value: '', writable: true, configurable: true }
    });
    def(g, 'AggregateError', AggregateError);
  }
  if (typeof g.EvalError !== 'function') {
    var EvalError = function EvalError(message) {
      if (!(this instanceof EvalError)) return new EvalError(message);
      if (message !== undefined) defProp(this, 'message', { value: String(message), writable: true, configurable: true });
    };
    EvalError.prototype = O.create(Error.prototype, {
      constructor: { value: EvalError, writable: true, configurable: true },
      name: { value: 'EvalError', writable: true, configurable: true },
      message: { value: '', writable: true, configurable: true }
    });
    def(g, 'EvalError', EvalError);
  }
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
  def(g, 'escape', function escape(s) {
    s = String(s);
    var out = '';
    for (var i = 0; i < s.length; i++) {
      var c = s.charCodeAt(i);
      if (/[A-Za-z0-9@*_+\-./]/.test(s[i])) out += s[i];
      else if (c < 256) out += '%' + (c < 16 ? '0' : '') + c.toString(16).toUpperCase();
      else out += '%u' + ('000' + c.toString(16).toUpperCase()).slice(-4);
    }
    return out;
  });
  def(g, 'unescape', function unescape(s) {
    return String(s).replace(/%u([0-9a-fA-F]{4})|%([0-9a-fA-F]{2})/g, function (m, u, b) {
      return String.fromCharCode(parseInt(u || b, 16));
    });
  });

  // ---- WeakRef / FinalizationRegistry ---------------------------------------------------
  // A WeakRef here holds its target strongly and cleanup callbacks never run; the spec
  // allows both (collection is never guaranteed to be observable).
  if (typeof g.WeakRef !== 'function') {
    class WeakRef {
      #target;
      constructor(target) {
        if (target === null || (typeof target !== 'object' && typeof target !== 'function' && typeof target !== 'symbol')) throw new TypeError('WeakRef: target must be an object');
        this.#target = target;
      }
      deref() { return this.#target; }
      get [Symbol.toStringTag]() { return 'WeakRef'; }
    }
    def(g, 'WeakRef', WeakRef);
  }
  if (typeof g.FinalizationRegistry !== 'function') {
    class FinalizationRegistry {
      constructor(cb) { if (typeof cb !== 'function') throw new TypeError('FinalizationRegistry: cleanup must be callable'); }
      register() {}
      unregister() { return false; }
      get [Symbol.toStringTag]() { return 'FinalizationRegistry'; }
    }
    def(g, 'FinalizationRegistry', FinalizationRegistry);
  }

  // ---- Iterator helpers (ES2025) ---------------------------------------------------------
  var IterProto = O.getPrototypeOf(O.getPrototypeOf([][Symbol.iterator]()));
  if (typeof g.Iterator !== 'function') {
    var Iterator = function Iterator() {
      if (new.target === undefined || new.target === Iterator) throw new TypeError('Iterator is an abstract class');
    };
    Iterator.prototype = IterProto;
    defProp(IterProto, 'constructor', { value: Iterator, writable: true, configurable: true });
    def(g, 'Iterator', Iterator);
    function wrap(nextFn, base) {
      var it = O.create(IterProto);
      def(it, 'next', nextFn);
      def(it, 'return', function () { if (base && typeof base.return === 'function') base.return(); return { value: undefined, done: true }; });
      return it;
    }
    def(Iterator, 'from', function from(o) {
      var it = typeof o === 'string' || (o && o[Symbol.iterator]) ? o[Symbol.iterator]() : o;
      if (IterProto.isPrototypeOf(it)) return it;
      return wrap(function () { return it.next(); }, it);
    });
    defAll(IterProto, {
      map: function map(fn) { var it = this, i = 0; return wrap(function () { var r = it.next(); return r.done ? r : { value: fn(r.value, i++), done: false }; }, it); },
      filter: function filter(fn) { var it = this, i = 0; return wrap(function () { for (;;) { var r = it.next(); if (r.done || fn(r.value, i++)) return r; } }, it); },
      take: function take(n) {
        var it = this, left = Number(n);
        if (left !== left || left < 0) throw new RangeError('take: limit must be a non-negative number');
        return wrap(function () { if (left <= 0) { if (typeof it.return === 'function') it.return(); return { value: undefined, done: true }; } left--; return it.next(); }, it);
      },
      drop: function drop(n) {
        var it = this, skip = Number(n);
        if (skip !== skip || skip < 0) throw new RangeError('drop: limit must be a non-negative number');
        return wrap(function () { while (skip > 0) { skip--; var s = it.next(); if (s.done) return s; } return it.next(); }, it);
      },
      flatMap: function flatMap(fn) {
        var it = this, inner = null, i = 0;
        return wrap(function () {
          for (;;) {
            if (inner) { var r = inner.next(); if (!r.done) return r; inner = null; }
            var o = it.next();
            if (o.done) return o;
            inner = Iterator.from(fn(o.value, i++));
          }
        }, it);
      },
      toArray: function toArray() { var out = []; for (var r = this.next(); !r.done; r = this.next()) out.push(r.value); return out; },
      forEach: function forEach(fn) { var i = 0; for (var r = this.next(); !r.done; r = this.next()) fn(r.value, i++); },
      reduce: function reduce(fn, init) {
        var i = 0, acc = init, r;
        if (arguments.length < 2) { r = this.next(); if (r.done) throw new TypeError('Reduce of empty iterator with no initial value'); acc = r.value; i = 1; }
        for (r = this.next(); !r.done; r = this.next()) acc = fn(acc, r.value, i++);
        return acc;
      },
      some: function some(fn) { var i = 0; for (var r = this.next(); !r.done; r = this.next()) if (fn(r.value, i++)) { if (this.return) this.return(); return true; } return false; },
      every: function every(fn) { var i = 0; for (var r = this.next(); !r.done; r = this.next()) if (!fn(r.value, i++)) { if (this.return) this.return(); return false; } return true; },
      find: function find(fn) { var i = 0; for (var r = this.next(); !r.done; r = this.next()) if (fn(r.value, i++)) { if (this.return) this.return(); return r.value; } return undefined; }
    });
  }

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
        if (!valid(date)) throw new RangeError('Invalid time value');
        var o = this._o;
        if (o.dateStyle || o.timeStyle) {
          var ds = o.dateStyle, out = [];
          if (ds === 'full') out.push(formatDate(date, { weekday: 'long', month: 'long', day: 'numeric', year: 'numeric' }));
          else if (ds === 'long') out.push(formatDate(date, { month: 'long', day: 'numeric', year: 'numeric' }));
          else if (ds === 'medium') out.push(formatDate(date, { month: 'short', day: 'numeric', year: 'numeric' }));
          else if (ds === 'short') out.push(formatDate(date, { month: 'numeric', day: 'numeric', year: '2-digit' }));
          if (o.timeStyle) out.push(formatDate(date, { hour: 'numeric', minute: '2-digit', second: o.timeStyle === 'short' ? undefined : '2-digit' }));
          return out.join(', ');
        }
        var hasAny = o.weekday || o.year || o.month || o.day || o.hour || o.minute || o.second;
        return formatDate(date, hasAny ? o : { month: 'numeric', day: 'numeric', year: 'numeric' });
      },
      formatToParts: function (d) { return [{ type: 'literal', value: this.format(d) }]; },
      formatRange: function (a, b) { return this.format(a) + ' – ' + this.format(b); },
      resolvedOptions: function () { return O.assign({ locale: this._locale, calendar: 'gregory', numberingSystem: 'latn', timeZone: 'UTC' }, this._o); }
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
    replaceMethod(SP, 'localeCompare', function localeCompare(that) {
      var a = String(this), b = String(that);
      return a < b ? -1 : a > b ? 1 : 0;
    });
  }
})();
