// Performance Timeline 2, User Timing 3 and Resource Timing buffer methods: `performance`
// is a real Performance (an EventTarget), `mark` / `measure` take options and named start
// and end points, entries come back sorted by start time, and PerformanceObserver delivers
// entries to its callback. The earlier object was a plain stub: `measure(n, a, b)` was
// always 0 ms long, observers never fired, and `clearResourceTimings` did not exist, so
// GitHub's in-page navigation (it clears resource timings on each route change) threw and
// a tap on a folder went nowhere.
(function (g) {
  if (g.__nirvanaPerfReady || !g.performance) return;
  Object.defineProperty(g, '__nirvanaPerfReady', { value: true });
  var old = g.performance;
  var now = typeof old.now === 'function' ? old.now.bind(old) : function () { return Date.now() - origin; };
  var origin = Number(old.timeOrigin) || Date.now();
  var PE = g.PerformanceEntry;

  function entryClass(name, type, extraFields) {
    var C = class extends PE {
      constructor(n, start, dur, fields) {
        super(n, type, start, dur);
        if (fields) for (var k in fields) this[k] = fields[k];
      }
      toJSON() {
        var o = PE.prototype.toJSON.call(this);
        for (var i = 0; i < extraFields.length; i++) o[extraFields[i]] = this[extraFields[i]];
        return o;
      }
    };
    Object.defineProperty(C, 'name', { value: name });
    return C;
  }
  var NAV_FIELDS = ['initiatorType', 'nextHopProtocol', 'workerStart', 'redirectStart', 'redirectEnd', 'fetchStart',
    'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd', 'secureConnectionStart', 'requestStart',
    'responseStart', 'responseEnd', 'transferSize', 'encodedBodySize', 'decodedBodySize', 'unloadEventStart',
    'unloadEventEnd', 'domInteractive', 'domContentLoadedEventStart', 'domContentLoadedEventEnd', 'domComplete',
    'loadEventStart', 'loadEventEnd', 'type', 'redirectCount'];
  var RES_FIELDS = NAV_FIELDS.slice(0, 15).concat(['responseStatus', 'renderBlockingStatus', 'serverTiming']);
  g.PerformanceResourceTiming = entryClass('PerformanceResourceTiming', 'resource', RES_FIELDS);
  g.PerformanceNavigationTiming = class PerformanceNavigationTiming extends g.PerformanceResourceTiming {};
  g.PerformancePaintTiming = entryClass('PerformancePaintTiming', 'paint', []);

  // A navigation timing attribute name stands for that moment of the page load
  // (User Timing 3 §3.1.3 "convert a name to a timestamp").
  var navOld = (typeof old.getEntriesByType === 'function' && old.getEntriesByType('navigation')[0]) || {};
  var navFields = {};
  NAV_FIELDS.forEach(function (k) { navFields[k] = navOld[k] !== undefined ? navOld[k] : (k === 'type' ? 'navigate' : 0); });
  navFields.initiatorType = 'navigation';
  navFields.serverTiming = [];
  var navEntry = new g.PerformanceNavigationTiming(String(g.location && g.location.href || 'document'), 0, Number(navOld.duration) || 0, navFields);
  Object.defineProperty(navEntry, 'entryType', { value: 'navigation', enumerable: true });
  var TIMING_NAMES = ['navigationStart', 'unloadEventStart', 'unloadEventEnd', 'redirectStart', 'redirectEnd',
    'fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd', 'secureConnectionStart',
    'requestStart', 'responseStart', 'responseEnd', 'domLoading', 'domInteractive', 'domContentLoadedEventStart',
    'domContentLoadedEventEnd', 'domComplete', 'loadEventStart', 'loadEventEnd'];

  var marks = [], measures = [], resources = [], paints = [];
  var resourceLimit = 250;
  var observers = [];

  function syntaxError(msg) { return new g.DOMException(msg, 'SyntaxError'); }
  function typeError(msg) { return new TypeError(msg); }
  function byStart(a, b) { return a.startTime - b.startTime; }
  function toTimestamp(name) {
    if (typeof name === 'number') {
      if (name < 0) throw typeError("Failed to execute 'measure' on 'Performance': '" + name + "' is negative.");
      return name;
    }
    var s = String(name);
    for (var i = marks.length - 1; i >= 0; i--) if (marks[i].name === s) return marks[i].startTime;
    if (TIMING_NAMES.indexOf(s) >= 0) {
      if (s === 'navigationStart') return 0;
      var v = navEntry[s];
      if (v === undefined || v === 0) throw new g.DOMException("Failed to execute 'measure' on 'Performance': '" + s + "' is empty: either the event hasn't happened yet, or it would provide cross-origin timing information.", 'InvalidAccessError');
      return v;
    }
    throw syntaxError("Failed to execute 'measure' on 'Performance': The mark '" + s + "' does not exist.");
  }
  function queue(entry) {
    for (var i = 0; i < observers.length; i++) {
      var o = observers[i];
      if (o.types.indexOf(entry.entryType) >= 0) {
        o.buffer.push(entry);
        schedule(o);
      }
    }
  }
  function schedule(o) {
    if (o.pending) return;
    o.pending = true;
    // Observers are told in a later task (Performance Timeline §5.2).
    setTimeout(function () {
      o.pending = false;
      if (!o.active || !o.buffer.length) return;
      var list = new PerformanceObserverEntryList(o.buffer.splice(0));
      var dropped = o.dropped;
      o.dropped = undefined;
      try { o.callback.call(o.observer, list, o.observer, dropped !== undefined ? { droppedEntriesCount: dropped } : {}); }
      catch (e) { if (g.console) console.error(e && e.stack ? e.stack : String(e)); }
    }, 0);
  }

  function Performance() { throw typeError('Illegal constructor'); }
  var ET = g.EventTarget && g.EventTarget.prototype;
  Performance.prototype = Object.create(ET || Object.prototype, { constructor: { value: Performance, writable: true, configurable: true } });
  var P = Performance.prototype;
  function method(name, fn) { Object.defineProperty(P, name, { value: fn, writable: true, configurable: true, enumerable: true }); }
  method('now', function () { return now(); });
  Object.defineProperty(P, 'timeOrigin', { get: function () { return origin; }, configurable: true, enumerable: true });
  method('mark', function (name, options) {
    if (arguments.length < 1) throw typeError("Failed to execute 'mark' on 'Performance': 1 argument required, but only 0 present.");
    var n = String(name);
    if (TIMING_NAMES.indexOf(n) >= 0) throw syntaxError("Failed to execute 'mark' on 'Performance': '" + n + "' is part of the PerformanceTiming interface, and cannot be used as a mark name.");
    var o = options || {};
    if (o.startTime !== undefined && Number(o.startTime) < 0) throw typeError("Failed to execute 'mark' on 'Performance': '" + o.startTime + "' is negative.");
    var e = new g.PerformanceMark(n, { startTime: o.startTime !== undefined ? Number(o.startTime) : now(), detail: o.detail });
    marks.push(e);
    queue(e);
    return e;
  });
  method('measure', function (name, startOrOptions, endMark) {
    if (arguments.length < 1) throw typeError("Failed to execute 'measure' on 'Performance': 1 argument required, but only 0 present.");
    var start, end, detail = null;
    var opts = startOrOptions && typeof startOrOptions === 'object' ? startOrOptions : null;
    if (opts && ('start' in opts || 'end' in opts || 'duration' in opts || 'detail' in opts)) {
      if (endMark !== undefined) throw typeError("Failed to execute 'measure' on 'Performance': If a non-empty PerformanceMeasureOptions object was passed, |end_mark| must not be passed.");
      if (opts.start === undefined && opts.end === undefined) throw typeError("Failed to execute 'measure' on 'Performance': If a non-empty PerformanceMeasureOptions object was passed, at least one of its 'start' or 'end' properties must be present.");
      if (opts.start !== undefined && opts.end !== undefined && opts.duration !== undefined) throw typeError("Failed to execute 'measure' on 'Performance': If a non-empty PerformanceMeasureOptions object was passed, it must not have all of its 'start', 'duration', and 'end' properties present.");
      if (opts.end !== undefined) end = toTimestamp(opts.end);
      else if (opts.start !== undefined && opts.duration !== undefined) end = toTimestamp(opts.start) + Number(opts.duration);
      else end = now();
      if (opts.start !== undefined) start = toTimestamp(opts.start);
      else if (opts.duration !== undefined && opts.end !== undefined) start = end - Number(opts.duration);
      else start = 0;
      detail = opts.detail !== undefined ? opts.detail : null;
    } else {
      end = endMark !== undefined ? toTimestamp(endMark) : now();
      start = startOrOptions !== undefined && startOrOptions !== null ? toTimestamp(startOrOptions) : 0;
    }
    var e = new g.PerformanceMeasure(String(name), { startTime: start, duration: end - start, detail: detail });
    measures.push(e);
    queue(e);
    return e;
  });
  method('clearMarks', function (name) { marks = name === undefined ? [] : marks.filter(function (e) { return e.name !== String(name); }); });
  method('clearMeasures', function (name) { measures = name === undefined ? [] : measures.filter(function (e) { return e.name !== String(name); }); });
  method('clearResourceTimings', function () { resources = []; });
  method('setResourceTimingBufferSize', function (n) { resourceLimit = Math.max(0, n >>> 0); if (resources.length > resourceLimit) resources.length = resourceLimit; });
  function all() { return [navEntry].concat(resources, paints, marks, measures).sort(byStart); }
  method('getEntries', function () { return all(); });
  method('getEntriesByType', function (t) { t = String(t); return all().filter(function (e) { return e.entryType === t; }); });
  method('getEntriesByName', function (n, t) { n = String(n); return all().filter(function (e) { return e.name === n && (t === undefined || e.entryType === String(t)); }); });
  method('toJSON', function () { return { timeOrigin: origin, timing: this.timing, navigation: this.navigation, eventCounts: {} }; });
  ['timing', 'navigation'].forEach(function (k) {
    var v = old[k];
    Object.defineProperty(P, k, { get: function () { return v; }, configurable: true, enumerable: true });
  });
  var counts = typeof Map === 'function' ? new Map() : {};
  Object.defineProperty(P, 'eventCounts', { get: function () { return counts; }, configurable: true, enumerable: true });
  Object.defineProperty(P, 'interactionCount', { get: function () { return 0; }, configurable: true, enumerable: true });
  var perf = Object.create(P);
  perf.onresourcetimingbufferfull = null;
  // Engine hooks: a resource the page loaded, and the first paints.
  Object.defineProperty(g, '__nirvanaPerfResource', { value: function (url, start, end, initiator, status) {
    if (resources.length >= resourceLimit) {
      try { perf.dispatchEvent(new g.Event('resourcetimingbufferfull')); } catch (_) {}
      if (typeof perf.onresourcetimingbufferfull === 'function') try { perf.onresourcetimingbufferfull(); } catch (_) {}
      if (resources.length >= resourceLimit) return;
    }
    var e = new g.PerformanceResourceTiming(String(url), start, end - start, {
      initiatorType: String(initiator || 'other'), nextHopProtocol: '', fetchStart: start, requestStart: start,
      responseStart: end, responseEnd: end, responseStatus: status | 0, serverTiming: [], transferSize: 0,
      encodedBodySize: 0, decodedBodySize: 0, renderBlockingStatus: 'non-blocking'
    });
    resources.push(e);
    queue(e);
  } });
  Object.defineProperty(g, '__nirvanaPerfPaint', { value: function (name, t) {
    if (paints.some(function (p) { return p.name === name; })) return;
    var e = new g.PerformancePaintTiming(String(name), t, 0);
    paints.push(e);
    queue(e);
  } });
  g.Performance = Performance;
  try { Object.defineProperty(g, 'performance', { value: perf, writable: true, configurable: true, enumerable: true }); }
  catch (_) { g.performance = perf; }

  function PerformanceObserverEntryList(entries) { this._e = entries.slice().sort(byStart); }
  PerformanceObserverEntryList.prototype.getEntries = function () { return this._e.slice(); };
  PerformanceObserverEntryList.prototype.getEntriesByType = function (t) { t = String(t); return this._e.filter(function (e) { return e.entryType === t; }); };
  PerformanceObserverEntryList.prototype.getEntriesByName = function (n, t) { n = String(n); return this._e.filter(function (e) { return e.name === n && (t === undefined || e.entryType === String(t)); }); };
  g.PerformanceObserverEntryList = PerformanceObserverEntryList;

  var SUPPORTED = Object.freeze(['mark', 'measure', 'navigation', 'paint', 'resource']);
  class PerformanceObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw typeError("Failed to construct 'PerformanceObserver': The callback provided as parameter 1 is not a function.");
      Object.defineProperty(this, '_s', { value: { callback: callback, observer: this, types: [], buffer: [], active: false, pending: false } });
    }
    observe(options) {
      var o = options || {};
      var s = this._s;
      if (o.entryTypes !== undefined && o.type !== undefined) throw typeError("Failed to execute 'observe' on 'PerformanceObserver': An observe() call must not include both entryTypes and type arguments.");
      if (o.entryTypes === undefined && o.type === undefined) throw typeError("Failed to execute 'observe' on 'PerformanceObserver': An observe() call must include either entryTypes or type arguments.");
      var types = o.entryTypes !== undefined ? Array.prototype.map.call(o.entryTypes, String) : [String(o.type)];
      types = types.filter(function (t) { return SUPPORTED.indexOf(t) >= 0; });
      if (!types.length) return;
      if (o.entryTypes !== undefined) s.types = types;
      else if (s.types.indexOf(types[0]) < 0) s.types.push(types[0]);
      s.active = true;
      if (observers.indexOf(s) < 0) observers.push(s);
      // `buffered: true` (with `type`) also delivers what is already in the timeline.
      if (o.type !== undefined && o.buffered) {
        var have = perf.getEntriesByType(types[0]);
        if (have.length) { Array.prototype.push.apply(s.buffer, have); schedule(s); }
      }
    }
    disconnect() {
      var s = this._s;
      s.active = false;
      s.buffer.length = 0;
      s.types = [];
      var i = observers.indexOf(s);
      if (i >= 0) observers.splice(i, 1);
    }
    takeRecords() { return this._s.buffer.splice(0); }
    static get supportedEntryTypes() { return SUPPORTED; }
  }
  g.PerformanceObserver = PerformanceObserver;
})(globalThis);
