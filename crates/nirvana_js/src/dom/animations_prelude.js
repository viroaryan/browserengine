// Web Animations 1: `Animation`, `KeyframeEffect`, `element.animate()`,
// `element.getAnimations()` / `document.getAnimations()` and `document.timeline`.
//
// The engine's style system runs the animations: CSS animations and transitions, and
// those a script starts with `element.animate()`, all sit on one timeline in the engine.
// `__nirvanaAnim(op, ...)` reads and changes them there (see nirvana_style's
// web_animations.rs), so `animation.currentTime = 500` or `pause()` changes the next
// frame the user sees. Without an engine (a bare JS runtime) the older stand-in in
// dom_prelude.js stays: it finishes each animation and commits its last keyframe.
(function (g) {
  'use strict';
  var EP = g.Element && g.Element.prototype;
  if (!EP || g.__nirvanaWebAnimationsReady) return;
  Object.defineProperty(g, '__nirvanaWebAnimationsReady', { value: true });
  var doc = g.document;
  var fallbackAnimate = EP.animate;
  var fallbackGetAnimations = EP.getAnimations;

  function def(o, k, v) { Object.defineProperty(o, k, { value: v, writable: true, configurable: true, enumerable: false }); }
  function acc(o, k, get, set) { Object.defineProperty(o, k, { get: get, set: set, configurable: true, enumerable: true }); }
  function host() {
    if (typeof g.__nirvanaAnim !== 'function') return null;
    return g.__nirvanaAnim('clock') === undefined ? null : g.__nirvanaAnim;
  }
  function domErr(name, msg) {
    try { return new g.DOMException(msg || name, name); } catch (e) { var x = new Error(msg || name); x.name = name; return x; }
  }
  function fixNum(v) { return v === 1e308 ? Infinity : v === -1e308 ? -Infinity : v; }
  function parse(text) { try { return JSON.parse(text); } catch (e) { return null; } }
  function report(e) { if (g.console) console.error(e); }

  var PSEUDO_NAME = { 1: '::before', 2: '::after', 3: '::placeholder' };
  var PSEUDO_CODE = { '::before': 1, ':before': 1, '::after': 2, ':after': 2, '::placeholder': 3 };

  // ---- Timing -------------------------------------------------------------------------
  var FILLS = { none: 1, forwards: 1, backwards: 1, both: 1, auto: 1 };
  var DIRS = { normal: 1, reverse: 1, alternate: 1, 'alternate-reverse': 1 };
  function normalizeTiming(options, base) {
    var t = base ? Object.assign({}, base) : {
      delay: 0, endDelay: 0, fill: 'auto', iterationStart: 0, iterations: 1,
      duration: 'auto', direction: 'normal', easing: 'linear'
    };
    if (typeof options === 'number' || (typeof options === 'object' && options instanceof Number)) {
      options = { duration: Number(options) };
    }
    if (!options || typeof options !== 'object') return t;
    if (options.duration !== undefined) {
      var d = options.duration;
      if (d === 'auto') t.duration = 'auto';
      else {
        d = Number(d);
        if (isNaN(d) || d < 0) throw new TypeError("Failed to read the 'duration' property: invalid duration");
        t.duration = d;
      }
    }
    if (options.iterations !== undefined) {
      var it = Number(options.iterations);
      if (isNaN(it) || it < 0) throw new TypeError("Failed to read the 'iterations' property: invalid value");
      t.iterations = it;
    }
    if (options.delay !== undefined) { var dl = Number(options.delay); if (isFinite(dl)) t.delay = dl; else throw new TypeError('delay must be finite'); }
    if (options.endDelay !== undefined) { var ed = Number(options.endDelay); if (isFinite(ed)) t.endDelay = ed; }
    if (options.iterationStart !== undefined) { var is = Number(options.iterationStart); if (isFinite(is) && is >= 0) t.iterationStart = is; }
    if (options.fill !== undefined && FILLS[options.fill]) t.fill = String(options.fill);
    if (options.direction !== undefined && DIRS[options.direction]) t.direction = String(options.direction);
    if (options.easing !== undefined) {
      var e = String(options.easing).trim();
      if (!e) throw new TypeError("'' is not a valid value for easing");
      t.easing = e;
    }
    return t;
  }
  function timingText(t) {
    var dur = t.duration === 'auto' ? 'auto' : t.duration;
    return 'duration=' + dur + ';delay=' + t.delay + ';endDelay=' + (t.endDelay || 0) + ';iterations=' + (t.iterations === Infinity ? 'Infinity' : t.iterations) +
      ';fill=' + t.fill + ';direction=' + t.direction + ';easing=' + t.easing;
  }

  // ---- Keyframes ----------------------------------------------------------------------
  function cssName(prop) {
    if (prop === 'cssFloat') return 'float';
    if (prop === 'cssOffset') return 'offset';
    if (prop.indexOf('--') === 0) return prop;
    var out = prop.replace(/[A-Z]/g, function (c) { return '-' + c.toLowerCase(); });
    if (/^(webkit|moz|ms)-/.test(out)) out = '-' + out;
    return out;
  }
  var SKIP = { offset: 1, easing: 1, composite: 1, computedOffset: 1 };
  function normalizeKeyframes(keyframes) {
    var frames = [];
    if (keyframes === null || keyframes === undefined) return frames;
    if (typeof keyframes !== 'object') throw new TypeError('Keyframes must be an object or an array');
    var iterable = Array.isArray(keyframes) ||
      (typeof g.Symbol === 'function' && Symbol.iterator && typeof keyframes[Symbol.iterator] === 'function');
    if (iterable) {
      var list = Array.isArray(keyframes) ? keyframes : Array.from(keyframes);
      for (var i = 0; i < list.length; i++) {
        var kf = list[i];
        if (kf === null || kf === undefined) kf = {};
        if (typeof kf !== 'object') throw new TypeError('Each keyframe must be an object');
        var f = { offset: null, easing: 'linear', composite: 'auto', props: {} };
        if (kf.offset !== undefined && kf.offset !== null) {
          var o = Number(kf.offset);
          if (isNaN(o) || o < 0 || o > 1) throw new TypeError('Offsets must be null or in the range [0,1]');
          f.offset = o;
        }
        if (kf.easing !== undefined) f.easing = String(kf.easing);
        if (kf.composite !== undefined) f.composite = String(kf.composite);
        for (var k in kf) {
          if (SKIP[k] || kf[k] === undefined) continue;
          f.props[k] = String(kf[k]);
        }
        frames.push(f);
      }
      var last = -Infinity;
      for (var j = 0; j < frames.length; j++) {
        if (frames[j].offset === null) continue;
        if (frames[j].offset < last) throw new TypeError('Offsets must be monotonically non-decreasing');
        last = frames[j].offset;
      }
    } else {
      // Property-indexed: `{ opacity: [0, 1], transform: ['none', 'scale(2)'] }`.
      var byOffset = {};
      var order = [];
      for (var p in keyframes) {
        if (SKIP[p]) continue;
        var vals = keyframes[p];
        if (vals === undefined) continue;
        if (!Array.isArray(vals)) vals = [vals];
        for (var v = 0; v < vals.length; v++) {
          var off = vals.length === 1 ? 1 : v / (vals.length - 1);
          var key = String(off);
          if (!byOffset[key]) { byOffset[key] = { offset: null, computed: off, easing: 'linear', composite: 'auto', props: {} }; order.push(off); }
          byOffset[key].props[p] = String(vals[v]);
        }
      }
      order.sort(function (a, b) { return a - b; });
      for (var q = 0; q < order.length; q++) frames.push(byOffset[String(order[q])]);
      var offs = keyframes.offset;
      if (offs !== undefined && offs !== null) {
        if (!Array.isArray(offs)) offs = [offs];
        for (var r = 0; r < frames.length && r < offs.length; r++) if (offs[r] !== null && offs[r] !== undefined) frames[r].offset = Number(offs[r]);
      }
      var eas = keyframes.easing;
      if (eas !== undefined) {
        if (!Array.isArray(eas)) eas = [eas];
        for (var s = 0; s < frames.length; s++) if (eas.length) frames[s].easing = String(eas[s % eas.length]);
      }
      for (var u = 0; u < frames.length; u++) if (frames[u].offset === null && frames[u].computed !== undefined && keyframes.offset === undefined) frames[u].offset = null;
    }
    computeOffsets(frames);
    return frames;
  }
  // Web Animations 1 §5.3.3 "compute missing keyframe offsets".
  function computeOffsets(frames) {
    var n = frames.length;
    for (var i = 0; i < n; i++) frames[i].computedOffset = frames[i].offset;
    if (!n) return;
    if (n > 1 && frames[0].computedOffset === null) frames[0].computedOffset = 0;
    if (frames[n - 1].computedOffset === null) frames[n - 1].computedOffset = 1;
    var prev = 0;
    for (var j = 1; j < n; j++) {
      if (frames[j].computedOffset === null) continue;
      var gap = j - prev;
      for (var k = prev + 1; k < j; k++) {
        frames[k].computedOffset = frames[prev].computedOffset + (frames[j].computedOffset - frames[prev].computedOffset) * (k - prev) / gap;
      }
      prev = j;
    }
  }
  function framesText(frames) {
    var parts = [];
    for (var i = 0; i < frames.length; i++) {
      var f = frames[i];
      var css = '';
      for (var p in f.props) css += cssName(p) + ': ' + f.props[p] + '; ';
      if (f.easing && f.easing !== 'linear') css += 'animation-timing-function: ' + f.easing + '; ';
      parts.push(f.computedOffset + '\u0002' + css);
    }
    return parts.join('\u0001');
  }
  function publicFrame(f) {
    var o = { offset: f.offset, computedOffset: f.computedOffset, easing: f.easing, composite: f.composite };
    for (var p in f.props) o[p] = f.props[p];
    return o;
  }

  // ---- AnimationEffect / KeyframeEffect ------------------------------------------------
  function AnimationEffect() { throw new TypeError('Illegal constructor'); }
  function KeyframeEffect(target, keyframes, options) {
    if (!(this instanceof KeyframeEffect)) throw new TypeError("Failed to construct 'KeyframeEffect': Please use the 'new' operator");
    if (target instanceof KeyframeEffect) {
      var src = target;
      this.__target = src.__target; this.__pseudo = src.__pseudo; this.__frames = src.__frames.slice();
      this.__timing = Object.assign({}, src.__timingLocal()); this.composite = src.composite;
      this.iterationComposite = src.iterationComposite; this.__anim = null;
      return;
    }
    if (target !== null && target !== undefined && !(g.Element && target instanceof g.Element)) {
      throw new TypeError("Failed to construct 'KeyframeEffect': parameter 1 is not of type 'Element'");
    }
    this.__target = target || null;
    var opts = options && typeof options === 'object' ? options : {};
    this.__pseudo = opts.pseudoElement ? String(opts.pseudoElement) : null;
    if (this.__pseudo !== null && !PSEUDO_CODE[this.__pseudo] && !/^::/.test(this.__pseudo)) {
      throw domErr('SyntaxError', "Failed to construct 'KeyframeEffect': invalid pseudoElement");
    }
    this.composite = opts.composite || 'replace';
    this.iterationComposite = opts.iterationComposite || 'replace';
    this.__frames = normalizeKeyframes(keyframes);
    this.__timing = normalizeTiming(options);
    this.__anim = null;
  }
  KeyframeEffect.prototype = Object.create(AnimationEffect.prototype);
  def(KeyframeEffect.prototype, 'constructor', KeyframeEffect);
  acc(KeyframeEffect.prototype, 'target', function () { return this.__target; }, function (t) {
    this.__target = t || null;
    if (this.__anim) this.__anim.__rebuild();
  });
  acc(KeyframeEffect.prototype, 'pseudoElement', function () { return this.__pseudo; }, function (p) {
    this.__pseudo = p ? String(p) : null;
    if (this.__anim) this.__anim.__rebuild();
  });
  def(KeyframeEffect.prototype, '__timingLocal', function () { return this.__timing; });
  def(KeyframeEffect.prototype, 'getKeyframes', function () { return (this.__frames || []).map(publicFrame); });
  def(KeyframeEffect.prototype, 'setKeyframes', function (kf) {
    this.__frames = normalizeKeyframes(kf);
    if (this.__anim) this.__anim.__rebuild();
  });
  function hostTiming(effect) {
    var a = effect.__anim;
    var h = host();
    if (!a || !a.__id || !h) return null;
    var st = parse(h('get', a.__id));
    return st && st.exists ? st : null;
  }
  def(AnimationEffect.prototype, 'getTiming', function () {
    var st = this.__css ? hostTiming(this) : null;
    var t = Object.assign({}, this.__timing || normalizeTiming());
    if (st) {
      // On a scroll timeline the engine's times are percentages; the specified timing keeps
      // what the script set ('auto' stays 'auto').
      if (!st.percent) { t.duration = fixNum(st.duration); t.delay = fixNum(st.delay); }
      t.iterations = fixNum(st.iterations);
      t.fill = st.fill; t.direction = st.direction; t.easing = st.easing;
    }
    return t;
  });
  def(AnimationEffect.prototype, 'getComputedTiming', function () {
    var t = this.getTiming();
    var st = hostTiming(this);
    var dur = t.duration === 'auto' ? 0 : t.duration;
    var active = dur * t.iterations;
    if (isNaN(active)) active = 0;
    var out = {
      delay: t.delay, endDelay: t.endDelay || 0, fill: t.fill === 'auto' ? 'none' : t.fill, iterationStart: t.iterationStart || 0,
      iterations: t.iterations, duration: dur, direction: t.direction, easing: t.easing,
      activeDuration: active, endTime: Math.max(t.delay + active + (t.endDelay || 0), 0),
      localTime: null, progress: null, currentIteration: null
    };
    if (st && st.percent) {
      var pd = fixNum(st.duration), pi = fixNum(st.iterations);
      out.duration = percent(pd);
      out.delay = percent(fixNum(st.delay));
      out.activeDuration = percent(pd * pi);
      out.endTime = percent(fixNum(st.endTime));
    }
    if (st) {
      out.localTime = timeOut(st, st.currentTime);
      out.progress = st.progress;
      out.currentIteration = st.currentIteration;
    }
    return out;
  });
  def(AnimationEffect.prototype, 'updateTiming', function (timing) {
    if (this.__css && !this.__timing) this.__timing = this.getTiming();
    this.__timing = normalizeTiming(timing, this.__timing || normalizeTiming());
    var a = this.__anim;
    var h = host();
    if (a && a.__id && h && timing && typeof timing === 'object') {
      var parts = [];
      for (var k in timing) {
        if (timing[k] === undefined) continue;
        var v = this.__timing[k];
        if (k === 'duration' && v === 'auto') v = 0;
        if (v === Infinity) v = 'Infinity';
        parts.push(k + '=' + v);
      }
      h('set', a.__id, 'timing', parts.join(';'));
    }
  });

  // ---- Animation ----------------------------------------------------------------------
  var live = {};   // id -> Animation, so getAnimations() keeps returning the same objects

  function Animation(effect, timeline) {
    if (!(this instanceof Animation)) throw new TypeError("Failed to construct 'Animation': Please use the 'new' operator");
    initAnimation(this, effect === undefined ? null : effect, timeline === undefined ? doc.timeline : timeline);
  }
  function initAnimation(a, effect, timeline) {
    def(a, '__id', null);
    def(a, '__effect', effect || null);
    def(a, '__timeline', timeline);
    def(a, '__listeners', {});
    def(a, '__finishedP', null);
    def(a, '__finishedRes', null);
    def(a, '__finishedRej', null);
    def(a, '__readyP', null);
    def(a, '__pending', false);
    def(a, '__rate', 1);
    def(a, '__holdTime', null);
    def(a, '__idlePaused', false);
    if (effect) effect.__anim = a;
    a.id = '';
    a.onfinish = null;
    a.oncancel = null;
    a.onremove = null;
    a.replaceState = 'active';
  }
  var AP = Animation.prototype;

  function state(a) {
    var h = host();
    if (!a.__id || !h) return null;
    var st = parse(h('get', a.__id));
    if (!st || !st.exists) return null;
    return st;
  }
  // ---- Scroll-driven animations (Scroll-driven Animations 1, Web Animations 2) -------
  // What the engine needs to follow a timeline: [kind, node, axis, inset]. A document
  // timeline (or none) is the frame clock.
  function timelineArgs(t) {
    if (t && typeof t.__hostArgs === 'function') return t.__hostArgs();
    return ['', '', '', ''];
  }
  var RANGE_NAMES = { cover: 1, contain: 1, entry: 1, exit: 1, 'entry-crossing': 1, 'exit-crossing': 1 };
  var RANGE_LENGTH = /^-?(\d+\.?\d*|\.\d+)(%|px|em|rem|vh|vw|vmin|vmax)?$/i;
  // `normal | <length-percentage> | <timeline-range-name> <length-percentage>?`.
  function validRange(text) {
    var parts = text.split(/\s+/);
    if (parts.length === 1) return parts[0] === 'normal' || !!RANGE_NAMES[parts[0]] || RANGE_LENGTH.test(parts[0]);
    return parts.length === 2 && !!RANGE_NAMES[parts[0]] && RANGE_LENGTH.test(parts[1]);
  }
  function offsetText(o) {
    if (o === undefined || o === null) return '';
    if (typeof o === 'number') return o + '%';
    return String(o);
  }
  // `rangeStart` / `rangeEnd`: 'normal', 'entry 10%', a CSSNumericValue, or
  // { rangeName, offset }.
  function rangeText(r) {
    if (r === undefined || r === null) return '';
    if (typeof r === 'object' && !(g.CSSNumericValue && r instanceof g.CSSNumericValue)) {
      var name = r.rangeName ? String(r.rangeName) : '';
      if (name && !RANGE_NAMES[name]) throw new TypeError("Invalid range name '" + name + "'");
      var off = offsetText(r.offset);
      if (!name) return off || 'normal';
      return off ? name + ' ' + off : name;
    }
    var text = String(r).trim() || 'normal';
    if (!validRange(text)) throw new TypeError("Invalid range '" + text + "'");
    return text;
  }
  function percent(v) {
    if (v === null || v === undefined) return null;
    return g.CSS && typeof g.CSS.percent === 'function' ? g.CSS.percent(v) : v;
  }
  function timeOut(st, v) {
    if (v === null || v === undefined) return null;
    return st && st.percent ? percent(fixNum(v)) : fixNum(v);
  }

  function ensureCreated(a, paused) {
    var h = host();
    if (!h) return false;
    if (a.__id && state(a)) return true;
    var e = a.__effect;
    if (!e || !e.__target || e.__css) return false;
    var pseudo = e.__pseudo ? (PSEUDO_CODE[e.__pseudo] || 0) : 0;
    var tl = timelineArgs(a.__timeline);
    var id = h('create', e.__target, String(pseudo), framesText(e.__frames || []), timingText(e.__timing), paused ? 'paused' : '',
      tl[0], tl[1], tl[2], tl[3], rangeText(a.__rangeStart, 'start'), rangeText(a.__rangeEnd, 'end'));
    if (!id) return false;
    if (a.__id && live[a.__id] === a) delete live[a.__id];
    a.__id = id;
    live[id] = a;
    if (a.__rate !== 1) h('set', id, 'rate', String(a.__rate));
    if (a.__holdTime !== null) { h('set', id, 'currentTime', String(a.__holdTime)); a.__holdTime = null; }
    return true;
  }
  def(AP, '__rebuild', function () {
    var h = host();
    if (!h || !this.__id || this.__effect && this.__effect.__css) return;
    var st = state(this);
    var old = this.__id;
    h('set', old, 'cancel', '');
    delete live[old];
    this.__id = null;
    if (!st) return;
    var paused = st.playState === 'paused';
    this.__rate = st.rate;
    this.__holdTime = st.currentTime;
    ensureCreated(this, paused);
  });
  function newFinished(a) {
    var p = new Promise(function (res, rej) { a.__finishedRes = res; a.__finishedRej = rej; });
    p.catch(function () {});
    a.__finishedP = p;
    return p;
  }
  function fire(a, type, ev) {
    var handler = a['on' + type];
    if (typeof handler === 'function') { try { handler.call(a, ev); } catch (e) { report(e); } }
    var list = (a.__listeners[type] || []).slice();
    for (var i = 0; i < list.length; i++) {
      try { if (typeof list[i] === 'function') list[i].call(a, ev); else if (list[i] && list[i].handleEvent) list[i].handleEvent(ev); } catch (e) { report(e); }
    }
  }
  function playbackEvent(type, a, currentTime) {
    var ev;
    try { ev = new g.Event(type); } catch (e) { ev = { type: type }; }
    try {
      Object.defineProperty(ev, 'currentTime', { value: currentTime, configurable: true });
      Object.defineProperty(ev, 'timelineTime', { value: doc.timeline ? doc.timeline.currentTime : null, configurable: true });
      Object.defineProperty(ev, 'target', { value: a, configurable: true });
      Object.defineProperty(ev, 'currentTarget', { value: a, configurable: true });
    } catch (e) {}
    return ev;
  }
  def(AP, '__notifyFinish', function () {
    var st = state(this);
    if (st && st.playState !== 'finished') return;
    var res = this.__finishedRes;
    this.__finishedRes = null; this.__finishedRej = null;
    if (!this.__finishedP) this.__finishedP = Promise.resolve(this);
    else if (res) res(this);
    fire(this, 'finish', playbackEvent('finish', this, st ? fixNum(st.currentTime) : null));
  });
  // From the engine, after the style pass that saw the animation reach its end.
  g.__nirvanaAnimNotify = function (id, kind) {
    var a = live[id];
    if (a && kind === 'finish') a.__notifyFinish();
  };

  acc(AP, 'effect', function () { return this.__effect; }, function (e) {
    if (this.__effect) this.__effect.__anim = null;
    this.__effect = e || null;
    if (e) e.__anim = this;
    if (this.__id) this.__rebuild();
  });
  acc(AP, 'timeline', function () { return this.__timeline; }, function (t) {
    this.__timeline = t === undefined ? null : t;
    var h = host();
    if (this.__id && h) {
      var tl = timelineArgs(this.__timeline);
      h('timeline', this.__id, tl[0], tl[1], tl[2], tl[3]);
    }
  });
  function rangeAcc(key, edge) {
    acc(AP, key, function () { var r = this['__' + key]; return r === undefined || r === null ? 'normal' : r; }, function (r) {
      rangeText(r);
      this['__' + key] = r;
      var h = host();
      if (this.__id && h) h('range', this.__id, rangeText(this.__rangeStart) || 'normal', rangeText(this.__rangeEnd) || 'normal');
    });
  }
  rangeAcc('rangeStart');
  rangeAcc('rangeEnd');
  acc(AP, 'playState', function () {
    var st = state(this);
    if (st) return st.playState;
    return this.__idlePaused ? 'paused' : 'idle';
  });
  acc(AP, 'pending', function () { return !!this.__pending; });
  acc(AP, 'currentTime', function () {
    var st = state(this);
    if (st) return timeOut(st, st.currentTime);
    return this.__holdTime;
  }, function (t) {
    if (t === null || t === undefined) {
      if (this.__id && state(this)) throw new TypeError('currentTime may not be changed from resolved to unresolved');
      return;
    }
    t = Number(t);
    if (!isFinite(t)) throw new TypeError('currentTime must be finite');
    var h = host();
    if (this.__id && h && state(this)) {
      var before = state(this);
      h('set', this.__id, 'currentTime', String(t));
      var after = state(this);
      if (before && after && before.playState === 'finished' && after.playState !== 'finished' && !this.__finishedRes) newFinished(this);
    } else {
      this.__holdTime = t;
      if (this.__effect && this.__effect.__target && host()) ensureCreated(this, true);
    }
  });
  acc(AP, 'startTime', function () {
    var st = state(this);
    return st ? timeOut(st, st.startTime) : null;
  }, function (t) {
    if (t === null || t === undefined) return;
    var h = host();
    if (!h) return;
    if (!this.__id) ensureCreated(this, false);
    if (this.__id) h('set', this.__id, 'startTime', String(Number(t)));
  });
  acc(AP, 'playbackRate', function () {
    var st = state(this);
    return st ? st.rate : this.__rate;
  }, function (r) {
    r = Number(r);
    if (!isFinite(r)) throw new TypeError('playbackRate must be finite');
    this.__rate = r;
    var h = host();
    if (this.__id && h) h('set', this.__id, 'rate', String(r));
  });
  // A play or pause is pending until the next frame (Web Animations 1 §4.4.4): `ready`
  // resolves there, once the engine has drawn the animation's new state, so a script
  // that waits for it and then scrolls or measures sees a laid-out page.
  function readyOnNextFrame(a) {
    var raf = g.requestAnimationFrame;
    if (typeof raf !== 'function') { a.__pending = false; a.__readyP = Promise.resolve(a); return; }
    a.__pending = true;
    a.__readyP = new Promise(function (res) {
      raf(function () { a.__pending = false; res(a); });
    });
  }
  acc(AP, 'ready', function () {
    if (!this.__readyP) this.__readyP = Promise.resolve(this);
    return this.__readyP;
  });
  acc(AP, 'finished', function () {
    if (this.__finishedP) return this.__finishedP;
    var st = state(this);
    if (st && st.playState === 'finished') { this.__finishedP = Promise.resolve(this); return this.__finishedP; }
    return newFinished(this);
  });
  function ensureFinishedFresh(a) {
    if (a.__finishedP && !a.__finishedRes) newFinished(a);
  }
  def(AP, 'play', function () {
    var h = host();
    if (!h) return;
    var st = state(this);
    if (st && st.playState === 'finished') ensureFinishedFresh(this);
    if (!st) {
      if (this.__effect && this.__effect.__target && !ensureCreated(this, false)) return;
      if (!this.__effect || !this.__effect.__target) return;
      ensureFinishedFresh(this);
    }
    h('set', this.__id, 'play', '');
    this.__idlePaused = false;
    readyOnNextFrame(this);
  });
  def(AP, 'pause', function () {
    var h = host();
    if (!h) return;
    if (!state(this)) {
      if (!this.__effect || !this.__effect.__target) { this.__idlePaused = true; if (this.__holdTime === null) this.__holdTime = 0; return; }
      if (!ensureCreated(this, true)) return;
    }
    h('set', this.__id, 'pause', '');
    readyOnNextFrame(this);
  });
  def(AP, 'finish', function () {
    var h = host();
    var st = state(this);
    var rate = st ? st.rate : this.__rate;
    if (rate === 0) throw domErr('InvalidStateError', 'Cannot finish an animation with a playback rate of zero');
    var t = this.__effect ? this.__effect.getComputedTiming() : null;
    if (rate > 0 && t && t.endTime === Infinity) throw domErr('InvalidStateError', 'Cannot finish an infinite animation');
    if (!h) return;
    if (!st && !ensureCreated(this, false)) return;
    h('set', this.__id, 'finish', '');
    this.__notifyFinish();
  });
  def(AP, 'cancel', function () {
    var h = host();
    var st = state(this);
    if (!st || st.playState === 'idle') return;
    h('set', this.__id, 'cancel', '');
    var rej = this.__finishedRej;
    this.__finishedRes = null; this.__finishedRej = null;
    if (rej) rej(domErr('AbortError', 'The user aborted a request.'));
    this.__finishedP = null;
    this.__readyP = null;
    this.__pending = false;
    fire(this, 'cancel', playbackEvent('cancel', this, null));
  });
  def(AP, 'reverse', function () {
    var h = host();
    if (!h) { this.__rate = -this.__rate; return; }
    if (!state(this) && !ensureCreated(this, false)) { this.__rate = -this.__rate; return; }
    h('set', this.__id, 'reverse', '');
    ensureFinishedFresh(this);
  });
  def(AP, 'updatePlaybackRate', function (r) { this.playbackRate = r; });
  def(AP, 'persist', function () { this.replaceState = 'persisted'; });
  def(AP, 'commitStyles', function () {
    var e = this.__effect;
    var el = e && e.__target;
    if (!el || !el.style || e.__pseudo) return;
    var cs = g.getComputedStyle ? g.getComputedStyle(el) : null;
    if (!cs) return;
    var frames = e.__frames || [];
    var seen = {};
    for (var i = 0; i < frames.length; i++) {
      for (var p in frames[i].props) {
        if (seen[p]) continue;
        seen[p] = 1;
        var name = cssName(p);
        var v = cs.getPropertyValue ? cs.getPropertyValue(name) : cs[p];
        if (v !== undefined && v !== null && v !== '') { try { el.style.setProperty(name, v); } catch (err) {} }
      }
    }
  });
  def(AP, 'addEventListener', function (t, fn) {
    if (!fn) return;
    var l = this.__listeners[t] || (this.__listeners[t] = []);
    if (l.indexOf(fn) < 0) l.push(fn);
  });
  def(AP, 'removeEventListener', function (t, fn) {
    var l = this.__listeners[t];
    if (l) { var i = l.indexOf(fn); if (i >= 0) l.splice(i, 1); }
  });
  def(AP, 'dispatchEvent', function (ev) { if (ev && ev.type) fire(this, ev.type, ev); return true; });
  if (g.EventTarget && g.EventTarget.prototype) {
    try { Object.setPrototypeOf(AP, g.EventTarget.prototype); } catch (e) {}
  }

  function CSSAnimation() { throw new TypeError('Illegal constructor'); }
  CSSAnimation.prototype = Object.create(AP);
  def(CSSAnimation.prototype, 'constructor', CSSAnimation);
  acc(CSSAnimation.prototype, 'animationName', function () { return this.__name; });
  function CSSTransition() { throw new TypeError('Illegal constructor'); }
  CSSTransition.prototype = Object.create(AP);
  def(CSSTransition.prototype, 'constructor', CSSTransition);
  acc(CSSTransition.prototype, 'transitionProperty', function () { return this.__name; });

  function objectFor(item) {
    var a = live[item.id];
    if (a) return a;
    if (item.kind === 'script') return null;
    var el = g.__nirvanaNodeById ? g.__nirvanaNodeById(item.target) : null;
    if (!el) return null;
    a = Object.create(item.kind === 'css' ? CSSAnimation.prototype : CSSTransition.prototype);
    var effect = Object.create(KeyframeEffect.prototype);
    def(effect, '__target', el);
    def(effect, '__pseudo', PSEUDO_NAME[item.pseudo] || null);
    def(effect, '__frames', []);
    def(effect, '__timing', null);
    def(effect, '__css', true);
    effect.composite = 'replace';
    effect.iterationComposite = 'replace';
    initAnimation(a, effect, doc.timeline);
    def(a, '__name', item.name);
    a.__id = item.id;
    live[item.id] = a;
    return a;
  }
  function animationsOf(node) {
    var h = host();
    if (!h) return [];
    var items = parse(h('list', node || '')) || [];
    var out = [];
    for (var i = 0; i < items.length; i++) {
      var a = objectFor(items[i]);
      if (a) out.push({ a: a, item: items[i], i: i });
    }
    // CSS animations go in tree order of their elements (Web Animations 1 §5.4.2).
    out.sort(function (x, y) {
      var kx = x.item.kind === 'transition' ? 0 : x.item.kind === 'css' ? 1 : 2;
      var ky = y.item.kind === 'transition' ? 0 : y.item.kind === 'css' ? 1 : 2;
      if (kx !== ky) return kx - ky;
      if (kx === 1 && x.item.target !== y.item.target) {
        var ex = x.a.__effect.__target, ey = y.a.__effect.__target;
        if (ex && ey && ex.compareDocumentPosition) {
          var pos = ex.compareDocumentPosition(ey);
          if (pos & 4) return -1;
          if (pos & 2) return 1;
        }
      }
      return x.i - y.i;
    });
    return out.map(function (o) { return o.a; });
  }

  def(EP, 'animate', function (keyframes, options) {
    if (!host()) return fallbackAnimate.apply(this, arguments);
    var effect = new KeyframeEffect(this, keyframes, options);
    var timeline = options && typeof options === 'object' && options.timeline !== undefined ? options.timeline : doc.timeline;
    var a = new Animation(effect, timeline);
    if (options && typeof options === 'object') {
      if (options.id !== undefined) a.id = String(options.id);
      if (options.rangeStart !== undefined) { rangeText(options.rangeStart); a.__rangeStart = options.rangeStart; }
      if (options.rangeEnd !== undefined) { rangeText(options.rangeEnd); a.__rangeEnd = options.rangeEnd; }
    }
    a.play();
    return a;
  });
  def(EP, 'getAnimations', function (opts) {
    if (!host()) return fallbackGetAnimations ? fallbackGetAnimations.call(this) : [];
    var self = this;
    if (opts && opts.subtree) {
      return animationsOf(null).filter(function (a) {
        var t = a.__effect && a.__effect.__target;
        return t && (t === self || (self.contains && self.contains(t)));
      });
    }
    return animationsOf(this).filter(function (a) { return !a.__effect.__pseudo; });
  });
  if (doc) {
    def(doc, 'getAnimations', function () {
      if (!host()) return [];
      return animationsOf(null).filter(function (a) {
        var t = a.__effect && a.__effect.__target;
        return t && t.isConnected !== false;
      });
    });
    // The document timeline's time is the engine's frame clock.
    var AnimationTimeline = function AnimationTimeline() { throw new TypeError('Illegal constructor'); };
    var DocumentTimeline = function DocumentTimeline(options) {
      if (!(this instanceof DocumentTimeline)) throw new TypeError("Failed to construct 'DocumentTimeline': Please use the 'new' operator");
      var origin = options && typeof options === 'object' ? Number(options.originTime) || 0 : 0;
      def(this, '__origin', origin);
    };
    DocumentTimeline.prototype = Object.create(AnimationTimeline.prototype);
    def(DocumentTimeline.prototype, 'constructor', DocumentTimeline);
    // Every document timeline here runs on the engine's frame clock (an `originTime`
    // shifts it); animations made on one play on the engine's.
    acc(DocumentTimeline.prototype, 'currentTime', function () {
      var h = host();
      var t = h ? Number(h('clock')) : (typeof g.performance !== 'undefined' ? g.performance.now() : 0);
      return (isFinite(t) ? t : 0) - (this.__origin || 0);
    });
    acc(DocumentTimeline.prototype, 'duration', function () { return null; });
    var timeline = new DocumentTimeline();
    try { Object.defineProperty(doc, 'timeline', { value: timeline, configurable: true, enumerable: true, writable: false }); } catch (e) {}
    def(g, 'DocumentTimeline', DocumentTimeline);

    // ScrollTimeline and ViewTimeline (Scroll-driven Animations 1 §2.2, §3.2). Their
    // `currentTime` is read from the live scroll position here; the engine measures the
    // same timeline on every frame to drive the animations attached to it.
    var AXES = { block: 1, inline: 1, x: 1, y: 1 };
    function isElement(n) { return !!n && n.nodeType === 1; }
    function pageScroller(n) {
      return !n || n === doc || n === doc.documentElement || n === doc.scrollingElement || n === doc.body;
    }
    function overflowScrolls(el) {
      try {
        var cs = g.getComputedStyle(el);
        var scrolls = function (v) { return v === 'auto' || v === 'scroll' || v === 'hidden'; };
        return scrolls(cs.overflowX) || scrolls(cs.overflowY) || scrolls(cs.overflow);
      } catch (e) { return false; }
    }
    // Horizontal writing modes only: block is y, inline is x.
    function vertical(axis) { return axis === 'block' || axis === 'y'; }
    // [offset, maximum, scrollport size] of scroller `src` on `axis`; null when it is not
    // a scroll container.
    function scrollRange(src, axis) {
      var v = vertical(axis);
      if (pageScroller(src)) {
        var se = doc.scrollingElement || doc.documentElement;
        var size = v ? (g.innerHeight || (se && se.clientHeight) || 0) : (g.innerWidth || (se && se.clientWidth) || 0);
        var extent = se ? (v ? se.scrollHeight : se.scrollWidth) : 0;
        return [v ? (g.scrollY || 0) : (g.scrollX || 0), Math.max(0, extent - size), size];
      }
      if (!isElement(src) || !overflowScrolls(src)) return null;
      return [v ? src.scrollTop : src.scrollLeft, Math.max(0, v ? src.scrollHeight - src.clientHeight : src.scrollWidth - src.clientWidth),
        v ? src.clientHeight : src.clientWidth];
    }
    function readAxis(options, ctor) {
      var axis = options && options.axis !== undefined ? String(options.axis) : 'block';
      if (!AXES[axis]) throw new TypeError("Failed to construct '" + ctor + "': The provided value '" + axis + "' is not a valid enum value of type ScrollAxis.");
      return axis;
    }
    function nodeArg(n) { return n && !pageScroller(n) ? n : ''; }

    var ScrollTimeline = function ScrollTimeline(options) {
      if (!(this instanceof ScrollTimeline)) throw new TypeError("Failed to construct 'ScrollTimeline': Please use the 'new' operator");
      if (options !== undefined && options !== null && typeof options !== 'object') throw new TypeError("Failed to construct 'ScrollTimeline': parameter 1 is not of type 'ScrollTimelineOptions'.");
      var src = options && options.source !== undefined ? options.source : (doc.scrollingElement || doc.documentElement);
      def(this, '__source', src);
      def(this, '__axis', readAxis(options, 'ScrollTimeline'));
    };
    ScrollTimeline.prototype = Object.create(AnimationTimeline.prototype);
    def(ScrollTimeline.prototype, 'constructor', ScrollTimeline);
    acc(ScrollTimeline.prototype, 'source', function () { return this.__source; });
    acc(ScrollTimeline.prototype, 'axis', function () { return this.__axis; });
    acc(ScrollTimeline.prototype, 'duration', function () { return percent(100); });
    acc(ScrollTimeline.prototype, 'currentTime', function () {
      if (this.__source === null) return null;
      var r = scrollRange(this.__source, this.__axis);
      if (!r || r[1] <= 0) return null;
      return percent(Math.min(100, Math.max(0, r[0] / r[1] * 100)));
    });
    def(ScrollTimeline.prototype, '__hostArgs', function () {
      if (this.__source === null) return ['none', '', '', ''];
      return ['scroll', nodeArg(this.__source), this.__axis, ''];
    });

    // `inset`: 'auto', a length or percentage, or a pair of them ("start end").
    function insetText(inset) {
      if (inset === undefined || inset === null) return '';
      if (Array.isArray(inset)) return inset.map(function (v) { return typeof v === 'number' ? v + 'px' : String(v); }).join(' ');
      return String(inset).trim();
    }
    var INSET_PART = /^(auto|-?\d*\.?\d+(px|%)?)$/;
    function insetPx(part, size) {
      if (!part || part === 'auto') return 0;
      var m = /^(-?\d*\.?\d+)(px|%)?$/.exec(part);
      if (!m) return 0;
      return m[2] === '%' ? Number(m[1]) / 100 * size : Number(m[1]);
    }
    function nearestScroller(el) {
      for (var p = el.parentElement; p; p = p.parentElement) {
        if (pageScroller(p)) return null;
        if (overflowScrolls(p)) return p;
      }
      return null;
    }
    var ViewTimeline = function ViewTimeline(options) {
      if (!(this instanceof ViewTimeline)) throw new TypeError("Failed to construct 'ViewTimeline': Please use the 'new' operator");
      var subject = options && options.subject !== undefined ? options.subject : null;
      if (subject !== null && !isElement(subject)) throw new TypeError("Failed to construct 'ViewTimeline': subject is not an Element.");
      var inset = options ? insetText(options.inset) : '';
      var parts = inset ? inset.split(/\s+/) : [];
      if (parts.length > 2 || parts.some(function (x) { return !INSET_PART.test(x); })) {
        throw new TypeError("Failed to construct 'ViewTimeline': Invalid inset '" + inset + "'");
      }
      def(this, '__subject', subject);
      def(this, '__axis', readAxis(options, 'ViewTimeline'));
      def(this, '__inset', inset);
    };
    ViewTimeline.prototype = Object.create(ScrollTimeline.prototype);
    def(ViewTimeline.prototype, 'constructor', ViewTimeline);
    acc(ViewTimeline.prototype, 'subject', function () { return this.__subject; });
    acc(ViewTimeline.prototype, 'source', function () {
      if (!this.__subject) return null;
      return nearestScroller(this.__subject) || doc.scrollingElement || doc.documentElement;
    });
    // [scroll offset, startOffset, endOffset] of the cover range, in pixels.
    function coverRange(vt) {
      var subject = vt.__subject;
      if (!subject || subject.isConnected === false) return null;
      var scroller = nearestScroller(subject);
      var r = scrollRange(scroller, vt.__axis);
      if (!r) return null;
      var v = vertical(vt.__axis);
      var sr = subject.getBoundingClientRect();
      var pos, size = v ? sr.height : sr.width;
      if (scroller) {
        var cr = scroller.getBoundingClientRect();
        pos = (v ? sr.top - cr.top - (scroller.clientTop || 0) : sr.left - cr.left - (scroller.clientLeft || 0)) + r[0];
      } else {
        pos = (v ? sr.top : sr.left) + r[0];
      }
      var parts = vt.__inset ? vt.__inset.split(/\s+/) : [];
      var startInset = insetPx(parts[0], r[2]);
      var endInset = insetPx(parts.length > 1 ? parts[1] : parts[0], r[2]);
      return [r[0], pos - r[2] + endInset, pos + size - startInset];
    }
    function px(v) { return g.CSS && typeof g.CSS.px === 'function' ? g.CSS.px(v) : v; }
    acc(ViewTimeline.prototype, 'startOffset', function () { var c = coverRange(this); return c ? px(c[1]) : null; });
    acc(ViewTimeline.prototype, 'endOffset', function () { var c = coverRange(this); return c ? px(c[2]) : null; });
    acc(ViewTimeline.prototype, 'currentTime', function () {
      var c = coverRange(this);
      if (!c || c[2] <= c[1]) return null;
      return percent((c[0] - c[1]) / (c[2] - c[1]) * 100);
    });
    def(ViewTimeline.prototype, '__hostArgs', function () {
      if (!this.__subject) return ['none', '', '', ''];
      return ['view', this.__subject, this.__axis, this.__inset];
    });
    def(g, 'ScrollTimeline', ScrollTimeline);
    def(g, 'ViewTimeline', ViewTimeline);
    def(g, 'AnimationTimeline', AnimationTimeline);
  }
  def(g, 'Animation', Animation);
  def(g, 'AnimationEffect', AnimationEffect);
  def(g, 'KeyframeEffect', KeyframeEffect);
  def(g, 'CSSAnimation', CSSAnimation);
  def(g, 'CSSTransition', CSSTransition);
  if (!g.AnimationPlaybackEvent && g.Event) {
    var APE = function AnimationPlaybackEvent(type, init) {
      var ev = new g.Event(type, init);
      Object.defineProperty(ev, 'currentTime', { value: init && init.currentTime !== undefined ? init.currentTime : null });
      Object.defineProperty(ev, 'timelineTime', { value: init && init.timelineTime !== undefined ? init.timelineTime : null });
      return ev;
    };
    def(g, 'AnimationPlaybackEvent', APE);
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
