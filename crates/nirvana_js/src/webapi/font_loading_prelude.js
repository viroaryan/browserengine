// CSS Font Loading Level 3: `FontFace`, `FontFaceSet`, `FontFaceSetLoadEvent`, and the
// `fonts` attribute of Document and WorkerGlobalScope.
//
// The CSS grammar work (descriptors, `src`, the `font` shorthand, face matching and
// `@font-face` extraction) and font decoding are native; see font_loading.rs. This file
// keeps the object model: each FontFace's state machine
// ("unloaded" -> "loading" -> "loaded" | "error"), each FontFaceSet's loading
// bookkeeping (CSS Font Loading 3 §2.4 / §2.5), the events it fires, and the
// CSS-connected faces that a document's <style> sheets declare.
(function () {
  'use strict';
  var g = globalThis;
  var nDesc = g.__nirvanaFontDesc;
  var nFamily = g.__nirvanaFontFamily;
  var nSrc = g.__nirvanaFontSrc;
  var nMatch = g.__nirvanaFontMatch;
  var nCss = g.__nirvanaFontCss;
  var nRegister = g.__nirvanaFontRegister;
  var nLocal = g.__nirvanaFontLocal;
  var nInfo = g.__nirvanaFontInfo;
  var nUnregister = g.__nirvanaFontUnregister;
  ['__nirvanaFontUnregister', '__nirvanaFontDesc', '__nirvanaFontFamily', '__nirvanaFontSrc', '__nirvanaFontMatch', '__nirvanaFontCss',
    '__nirvanaFontRegister', '__nirvanaFontLocal', '__nirvanaFontInfo'].forEach(function (k) { delete g[k]; });
  if (typeof nDesc !== 'function' || typeof g.EventTarget !== 'function' || typeof g.Event !== 'function') return;

  // Descriptor attributes in IDL order. `width` is an alias of `stretch`.
  var DESCRIPTORS = ['style', 'weight', 'stretch', 'unicodeRange', 'variant', 'featureSettings',
    'variationSettings', 'display', 'ascentOverride', 'descentOverride', 'lineGapOverride', 'sizeAdjust'];
  var INITIAL = {
    style: 'normal', weight: 'normal', stretch: 'normal', unicodeRange: 'U+0-10FFFF', variant: 'normal',
    featureSettings: 'normal', variationSettings: 'normal', display: 'auto', ascentOverride: 'normal',
    descentOverride: 'normal', lineGapOverride: 'normal', sizeAdjust: '100%'
  };
  // Constructor dictionary members (FontFaceDescriptors has no `variant` or `sizeAdjust`
  // in the IDL, but engines accept both; reading them is harmless).
  var DICT_MEMBERS = DESCRIPTORS.concat(['width']);

  var faces = new WeakMap();   // FontFace -> state
  var sets = new WeakMap();    // FontFaceSet -> state
  var events = new WeakMap();  // FontFaceSetLoadEvent -> frozen fontfaces
  var TOKEN = {};              // guards the FontFaceSet constructor
  var hasOwn = Object.prototype.hasOwnProperty;

  function domError(name, message) {
    return new g.DOMException(message, name);
  }

  function later(fn) {
    if (typeof g.setTimeout === 'function') g.setTimeout(fn, 0);
    else Promise.resolve().then(fn);
  }

  function baseURL() {
    try {
      if (g.document && g.document.baseURI) return String(g.document.baseURI);
    } catch (e) { /* fall through */ }
    try {
      if (g.location && g.location.href) return String(g.location.href);
    } catch (e) { /* fall through */ }
    return undefined;
  }

  function isBufferSource(v) {
    if (v === null || typeof v !== 'object') return false;
    if (g.ArrayBuffer.isView(v)) return true;
    var t = Object.prototype.toString.call(v);
    return t === '[object ArrayBuffer]' || t === '[object SharedArrayBuffer]';
  }

  function copyBytes(v) {
    if (g.ArrayBuffer.isView(v)) return new Uint8Array(v.buffer, v.byteOffset, v.byteLength).slice();
    return new Uint8Array(v).slice();
  }

  // ---------------------------------------------------------------------------------
  // FontFace
  // ---------------------------------------------------------------------------------

  function faceState(self) {
    var st = (self !== null && typeof self === 'object') ? faces.get(self) : undefined;
    if (st === undefined) throw new TypeError('Illegal invocation');
    return st;
  }

  function newStatusPromise(st) {
    st.promise = new Promise(function (resolve, reject) { st.resolve = resolve; st.reject = reject; });
    // A face that fails is reported through load() and the set's events; an unobserved
    // rejection of `loaded` is not a page error.
    st.promise.catch(function () {});
  }

  // Moves a face to a new status and tells every set that holds it (§2.4).
  function setStatus(face, st, status, error) {
    if (st.status === status) return;
    st.status = status;
    if (status === 'loaded') st.resolve(face);
    else if (status === 'error') st.reject(error);
    var holders = st.sets.slice();
    for (var i = 0; i < holders.length; i++) {
      var ss = sets.get(holders[i]);
      if (!ss) continue;
      if (status === 'loading') setFaceLoading(holders[i], ss, face);
      else if (status === 'loaded' || status === 'error') setFaceSettled(holders[i], ss, face, status === 'loaded');
    }
  }

  function fail(face, st, name, message) {
    setStatus(face, st, 'error', domError(name, message));
  }

  function makeFace(familyRaw, descriptors, connected) {
    var face = Object.create(FontFace.prototype);
    initFace(face, familyRaw, descriptors, connected);
    return face;
  }

  function initFace(face, familyRaw, values, connected) {
    var st = {
      familyRaw: familyRaw,
      family: nFamily(familyRaw),
      desc: {},
      status: 'unloaded',
      sources: null,
      data: null,
      sets: [],
      connected: connected || null,
      // The registry key the face's bytes are drawn under, while registered.
      reg: null,
      info: null,
      variations: null,
      palettes: null,
      features: null
    };
    for (var i = 0; i < DESCRIPTORS.length; i++) st.desc[DESCRIPTORS[i]] = INITIAL[DESCRIPTORS[i]];
    newStatusPromise(st);
    faces.set(face, st);
    var bad = false;
    for (var j = 0; j < DESCRIPTORS.length; j++) {
      var d = DESCRIPTORS[j];
      if (values[d] === undefined) continue;
      var parsed = nDesc(d, values[d]);
      if (parsed === null) bad = true;
      else st.desc[d] = parsed;
    }
    return { st: st, bad: bad };
  }

  // Starts fetching a face whose source is a `src` list (§2.1 load()).
  function startLoad(face, st) {
    if (st.status !== 'unloaded' || st.sources === null) return;
    setStatus(face, st, 'loading');
    var list = st.sources;
    var base = st.connected ? st.connected.base : baseURL();
    var index = 0;
    function next() {
      if (st.status !== 'loading') return;
      if (index >= list.length) {
        fail(face, st, 'NetworkError', 'A network error occurred.');
        return;
      }
      var item = list[index++];
      if (item[0] === 'local') {
        var ok = false;
        try { ok = nLocal(item[1], st.familyRaw, st.desc.weight, st.desc.style); } catch (e) { ok = false; }
        if (ok) setStatus(face, st, 'loaded');
        else next();
        return;
      }
      var url;
      try { url = new g.URL(item[1], base).href; } catch (e) { next(); return; }
      if (typeof g.fetch !== 'function' || !/^(https?|data|blob):/i.test(url)) { next(); return; }
      g.fetch(url).then(function (res) {
        if (!res.ok) throw new Error('status ' + res.status);
        return res.arrayBuffer();
      }).then(function (buf) {
        if (st.status !== 'loading') return;
        if (nRegister(st.familyRaw, st.desc.weight, st.desc.style, buf) === 'ok') {
          st.data = buf;
          st.reg = keyOf(st);
          setStatus(face, st, 'loaded');
        } else {
          next();
        }
      }, function () { next(); });
    }
    next();
  }

  // The registry holds a loaded face under (family, weight, style). It follows the face:
  // a face whose family or style changes moves to its new key, and a face taken out of
  // every set it was in leaves the registry until it is added again.
  function keyOf(st) {
    return { family: st.familyRaw, weight: st.desc.weight, style: st.desc.style };
  }
  function unregisterFace(st) {
    if (st.reg === null || st.data === null) return;
    try { nUnregister(st.reg.family, st.reg.weight, st.reg.style, st.data); } catch (e) { /* already gone */ }
    st.reg = null;
  }
  function registerFace(st) {
    if (st.reg !== null || st.data === null || st.status !== 'loaded') return;
    var ok = false;
    try { ok = nRegister(st.familyRaw, st.desc.weight, st.desc.style, st.data) === 'ok'; } catch (e) { ok = false; }
    if (ok) st.reg = keyOf(st);
  }
  function rekey(st) {
    if (st.reg === null) return;
    unregisterFace(st);
    registerFace(st);
  }

  // A FontFace built from a BufferSource decodes right away (§2.1 constructor step 8).
  function startBufferLoad(face, st) {
    setStatus(face, st, 'loading');
    var bytes = st.data;
    later(function () {
      if (st.status !== 'loading') return;
      var result = 'invalid';
      try { result = nRegister(st.familyRaw, st.desc.weight, st.desc.style, bytes); } catch (e) { result = 'invalid'; }
      if (result === 'ok') {
        st.reg = keyOf(st);
        setStatus(face, st, 'loaded');
      }
      else fail(face, st, 'SyntaxError', 'The font data could not be decoded.');
    });
  }

  class FontFace {
    constructor(family, source, descriptors) {
      if (new.target === undefined) throw new TypeError("Failed to construct 'FontFace': Please use the 'new' operator");
      if (arguments.length < 2) {
        throw new TypeError("Failed to construct 'FontFace': 2 arguments required, but only " + arguments.length + ' present.');
      }
      var familyRaw = String(family);
      var srcIsBuffer = isBufferSource(source);
      var srcText = srcIsBuffer ? null : String(source);
      if (descriptors !== undefined && descriptors !== null && typeof descriptors !== 'object' && typeof descriptors !== 'function') {
        throw new TypeError("Failed to construct 'FontFace': The provided value is not of type 'FontFaceDescriptors'.");
      }
      var values = {};
      var dict = descriptors == null ? {} : descriptors;
      for (var i = 0; i < DICT_MEMBERS.length; i++) {
        var k = DICT_MEMBERS[i];
        var v = dict[k];
        if (v !== undefined) values[k] = String(v);
      }
      // `width` and `stretch` set the same descriptor; `width` wins.
      if (values.width !== undefined) values.stretch = values.width;
      var r = initFace(this, familyRaw, values, null);
      var st = r.st;
      if (r.bad) {
        fail(this, st, 'SyntaxError', 'A FontFace descriptor could not be parsed.');
        return;
      }
      if (srcIsBuffer) {
        st.data = copyBytes(source);
        startBufferLoad(this, st);
        return;
      }
      var list = nSrc(srcText);
      if (list === null) {
        fail(this, st, 'SyntaxError', 'The source provided (\'' + srcText + '\') could not be parsed as a value list.');
        return;
      }
      st.sources = list;
    }

    get family() { return faceState(this).family; }
    set family(v) {
      var st = faceState(this);
      var raw = String(v);
      st.familyRaw = raw;
      st.family = nFamily(raw);
      rekey(st);
    }

    get status() { return faceState(this).status; }

    get loaded() {
      var st = faceState(this);
      // A CSS-connected face loads when something asks for it; the engine draws the
      // page's own faces separately, so nothing is fetched for faces nobody reads.
      if (st.connected) startLoad(this, st);
      return st.promise;
    }

    load() {
      var st = faceState(this);
      startLoad(this, st);
      return st.promise;
    }

    get features() {
      var st = faceState(this);
      if (!st.features) st.features = Object.create(FontFaceFeatures.prototype);
      return st.features;
    }

    get variations() {
      var st = faceState(this);
      if (!st.variations) st.variations = makeVariations(st);
      return st.variations;
    }

    get palettes() {
      var st = faceState(this);
      if (!st.palettes) st.palettes = makePalettes(st);
      return st.palettes;
    }
  }

  function defineDescriptorAccessor(name, key) {
    Object.defineProperty(FontFace.prototype, name, {
      get: function () { return faceState(this).desc[key]; },
      set: function (v) {
        var st = faceState(this);
        var parsed = nDesc(key, String(v));
        if (parsed === null) {
          throw domError('SyntaxError', "Failed to set the '" + name + "' property on 'FontFace': Failed to set '" + v + "' as a property value.");
        }
        st.desc[key] = parsed;
        if (key === 'weight' || key === 'style') rekey(st);
      },
      enumerable: true,
      configurable: true
    });
  }
  DESCRIPTORS.forEach(function (d) { defineDescriptorAccessor(d, d); });
  defineDescriptorAccessor('width', 'stretch');
  ['family', 'status', 'loaded', 'features', 'variations', 'palettes'].forEach(function (k) {
    var desc = Object.getOwnPropertyDescriptor(FontFace.prototype, k);
    desc.enumerable = true;
    Object.defineProperty(FontFace.prototype, k, desc);
  });
  Object.defineProperty(FontFace.prototype, 'load', { enumerable: true });

  // ---------------------------------------------------------------------------------
  // FontFaceFeatures, FontFaceVariations, FontFacePalettes
  // ---------------------------------------------------------------------------------

  function illegal() { throw new TypeError('Illegal constructor'); }

  function FontFaceFeatures() { illegal(); }

  function infoOf(st) {
    if (st.info === null) {
      st.info = [[], []];
      if (st.data !== null) {
        try { st.info = nInfo(st.data); } catch (e) { st.info = [[], []]; }
      }
    }
    return st.info;
  }

  var axisData = new WeakMap();
  function FontFaceVariationAxis() { illegal(); }
  ['name', 'axisTag', 'minimumValue', 'maximumValue', 'defaultValue'].forEach(function (k, i) {
    Object.defineProperty(FontFaceVariationAxis.prototype, k, {
      get: function () {
        var row = axisData.get(this);
        if (!row) throw new TypeError('Illegal invocation');
        return row[i];
      },
      enumerable: true, configurable: true
    });
  });

  var variationsData = new WeakMap();
  function FontFaceVariations() { illegal(); }
  function makeVariations(st) {
    var v = Object.create(FontFaceVariations.prototype);
    var axes = infoOf(st)[0].map(function (row) {
      var a = Object.create(FontFaceVariationAxis.prototype);
      axisData.set(a, row);
      return a;
    });
    variationsData.set(v, axes);
    return v;
  }
  function axesOf(self) {
    var list = variationsData.get(self);
    if (!list) throw new TypeError('Illegal invocation');
    return list;
  }
  Object.defineProperty(FontFaceVariations.prototype, 'size', {
    get: function () { return axesOf(this).length; }, enumerable: true, configurable: true
  });
  Object.defineProperty(FontFaceVariations.prototype, 'has', {
    value: function has(v) { return axesOf(this).indexOf(v) >= 0; }, writable: true, enumerable: true, configurable: true
  });
  Object.defineProperty(FontFaceVariations.prototype, 'forEach', {
    value: function forEach(cb, thisArg) {
      if (typeof cb !== 'function') throw new TypeError('The callback provided as parameter 1 is not a function.');
      var list = axesOf(this).slice();
      for (var i = 0; i < list.length; i++) cb.call(thisArg, list[i], list[i], this);
    },
    writable: true, enumerable: true, configurable: true
  });
  defineSetIterators(FontFaceVariations.prototype, function (self) { return axesOf(self).slice(); });

  var paletteData = new WeakMap();
  function FontFacePalette() { illegal(); }
  function paletteOf(self) {
    var row = paletteData.get(self);
    if (!row) throw new TypeError('Illegal invocation');
    return row;
  }
  Object.defineProperty(FontFacePalette.prototype, 'length', {
    get: function () { return paletteOf(this)[0].length; }, enumerable: true, configurable: true
  });
  Object.defineProperty(FontFacePalette.prototype, 'usableWithLightBackground', {
    get: function () { return paletteOf(this)[1]; }, enumerable: true, configurable: true
  });
  Object.defineProperty(FontFacePalette.prototype, 'usableWithDarkBackground', {
    get: function () { return paletteOf(this)[2]; }, enumerable: true, configurable: true
  });
  defineIndexedIterable(FontFacePalette.prototype, function (self) { return paletteOf(self)[0]; });

  var palettesData = new WeakMap();
  function FontFacePalettes() { illegal(); }
  function makePalettes(st) {
    var list = infoOf(st)[1].map(function (row) {
      var p = Object.create(FontFacePalette.prototype);
      paletteData.set(p, row);
      for (var i = 0; i < row[0].length; i++) {
        Object.defineProperty(p, i, { value: row[0][i], enumerable: true, configurable: false, writable: false });
      }
      return p;
    });
    var ps = Object.create(FontFacePalettes.prototype);
    palettesData.set(ps, list);
    for (var i = 0; i < list.length; i++) {
      Object.defineProperty(ps, i, { value: list[i], enumerable: true, configurable: false, writable: false });
    }
    return ps;
  }
  function palettesOf(self) {
    var list = palettesData.get(self);
    if (!list) throw new TypeError('Illegal invocation');
    return list;
  }
  Object.defineProperty(FontFacePalettes.prototype, 'length', {
    get: function () { return palettesOf(this).length; }, enumerable: true, configurable: true
  });
  defineIndexedIterable(FontFacePalettes.prototype, palettesOf);

  // `iterable<T>` on an interface with an indexed getter: the Array iterators.
  function defineIndexedIterable(proto, listOf) {
    ['entries', 'keys', 'values'].forEach(function (k) {
      Object.defineProperty(proto, k, {
        value: { fn: function () { return Array.prototype[k].call(listOf(this)); } }.fn,
        writable: true, enumerable: true, configurable: true
      });
      Object.defineProperty(proto[k], 'name', { value: k, configurable: true });
    });
    Object.defineProperty(proto, 'forEach', {
      value: function forEach(cb, thisArg) {
        if (typeof cb !== 'function') throw new TypeError('The callback provided as parameter 1 is not a function.');
        var list = listOf(this);
        for (var i = 0; i < list.length; i++) cb.call(thisArg, list[i], i, this);
      },
      writable: true, enumerable: true, configurable: true
    });
    Object.defineProperty(proto, Symbol.iterator, {
      value: proto.values, writable: true, enumerable: false, configurable: true
    });
  }

  // `setlike<T>` iterators: entries() yields [v, v]; keys and values yield v.
  function defineSetIterators(proto, snapshot) {
    function iter(self, kind) {
      var list = snapshot(self);
      var i = 0;
      var it = Object.create(SetIteratorProto);
      it.next = function () {
        if (i >= list.length) return { value: undefined, done: true };
        var v = list[i++];
        return { value: kind === 'entries' ? [v, v] : v, done: false };
      };
      return it;
    }
    Object.defineProperty(proto, 'entries', {
      value: function entries() { return iter(this, 'entries'); }, writable: true, enumerable: true, configurable: true
    });
    Object.defineProperty(proto, 'values', {
      value: function values() { return iter(this, 'values'); }, writable: true, enumerable: true, configurable: true
    });
    Object.defineProperty(proto, 'keys', {
      value: proto.values, writable: true, enumerable: true, configurable: true
    });
    Object.defineProperty(proto, Symbol.iterator, {
      value: proto.values, writable: true, enumerable: false, configurable: true
    });
  }

  var IteratorProto = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));
  var SetIteratorProto = Object.create(IteratorProto);
  Object.defineProperty(SetIteratorProto, Symbol.toStringTag, { value: 'FontFaceSet Iterator', configurable: true });

  // ---------------------------------------------------------------------------------
  // FontFaceSetLoadEvent
  // ---------------------------------------------------------------------------------

  class FontFaceSetLoadEvent extends g.Event {
    constructor(type, eventInitDict) {
      if (arguments.length < 1) {
        throw new TypeError("Failed to construct 'FontFaceSetLoadEvent': 1 argument required, but only 0 present.");
      }
      var init = eventInitDict == null ? {} : eventInitDict;
      if (typeof init !== 'object' && typeof init !== 'function') {
        throw new TypeError("Failed to construct 'FontFaceSetLoadEvent': The provided value is not of type 'FontFaceSetLoadEventInit'.");
      }
      super(type, init);
      var list = [];
      var given = init.fontfaces;
      if (given !== undefined) {
        if (given === null || typeof given !== 'object' || typeof given[Symbol.iterator] !== 'function') {
          throw new TypeError("Failed to construct 'FontFaceSetLoadEvent': The provided value cannot be converted to a sequence.");
        }
        for (var f of given) {
          faceState(f);
          list.push(f);
        }
      }
      events.set(this, Object.freeze(list));
    }
    get fontfaces() {
      var list = events.get(this);
      if (list === undefined) throw new TypeError('Illegal invocation');
      return list;
    }
  }
  Object.defineProperty(FontFaceSetLoadEvent.prototype, 'fontfaces', {
    get: Object.getOwnPropertyDescriptor(FontFaceSetLoadEvent.prototype, 'fontfaces').get,
    enumerable: true, configurable: true
  });

  function loadEvent(type, list) {
    return new FontFaceSetLoadEvent(type, { fontfaces: list });
  }

  // ---------------------------------------------------------------------------------
  // FontFaceSet
  // ---------------------------------------------------------------------------------

  function setState(self) {
    var ss = (self !== null && typeof self === 'object') ? sets.get(self) : undefined;
    if (ss === undefined) throw new TypeError('Illegal invocation');
    return ss;
  }

  function newReady(ss, set) {
    ss.ready = new Promise(function (resolve) { ss.resolveReady = resolve; });
    ss.readySettled = false;
    ss.readyFor = set;
  }

  // §2.5 "switch the FontFaceSet to loading".
  function switchToLoading(set, ss) {
    ss.status = 'loading';
    if (ss.readySettled) newReady(ss, set);
    later(function () { set.dispatchEvent(loadEvent('loading', [])); });
  }

  // §2.5 "switch the FontFaceSet to loaded", deferred to a task so that faces which start
  // loading in the same turn keep the set in the loading state.
  function scheduleLoaded(set, ss) {
    if (ss.loadedScheduled) return;
    ss.loadedScheduled = true;
    later(function () {
      ss.loadedScheduled = false;
      if (ss.loading.length > 0) return;
      ss.status = 'loaded';
      var done = ss.loadedFonts;
      var failed = ss.failedFonts;
      ss.loadedFonts = [];
      ss.failedFonts = [];
      if (done.length > 0 || failed.length > 0 || ss.hadLoad) {
        set.dispatchEvent(loadEvent('loadingdone', done));
        if (failed.length > 0) set.dispatchEvent(loadEvent('loadingerror', failed));
      }
      ss.hadLoad = false;
      if (!ss.readySettled) {
        ss.readySettled = true;
        ss.resolveReady(set);
      }
    });
  }

  function setFaceLoading(set, ss, face) {
    if (ss.loading.indexOf(face) >= 0) return;
    var wasIdle = ss.loading.length === 0;
    ss.loading.push(face);
    ss.hadLoad = true;
    if (wasIdle) switchToLoading(set, ss);
  }

  function setFaceSettled(set, ss, face, ok) {
    var i = ss.loading.indexOf(face);
    if (i < 0) return;
    ss.loading.splice(i, 1);
    (ok ? ss.loadedFonts : ss.failedFonts).push(face);
    if (ss.loading.length === 0) scheduleLoaded(set, ss);
  }

  function attachFace(set, ss, face) {
    var st = faces.get(face);
    if (st.sets.indexOf(set) < 0) st.sets.push(set);
    if (st.status === 'loading') setFaceLoading(set, ss, face);
  }

  function detachFace(set, ss, face) {
    var st = faces.get(face);
    var i = st.sets.indexOf(set);
    if (i >= 0) st.sets.splice(i, 1);
    var j = ss.loading.indexOf(face);
    if (j >= 0) {
      ss.loading.splice(j, 1);
      if (ss.loading.length === 0) scheduleLoaded(set, ss);
    }
  }

  // A face added to a document's set loads once the page uses its family (§2.1: the UA
  // loads a face when a font-family value that names it is in use). Use is read from
  // the document's <style> sheets and style attributes, checked once in a later task so
  // that the page's own markup has been parsed.
  var USE_CHECK_LIMIT = 2000;
  function familyKey(name) {
    return String(name).trim().replace(/^["']|["']$/g, '').toLowerCase();
  }
  function familyUsed(doc, key) {
    if (!key) return false;
    var hit = function (text) {
      var t = String(text || '').toLowerCase();
      var at = t.indexOf(key);
      while (at >= 0) {
        var before = t.lastIndexOf('font', at);
        if (before >= 0 && at - before < 400) return true;
        at = t.indexOf(key, at + key.length);
      }
      return false;
    };
    try {
      var styles = doc.querySelectorAll('style');
      for (var i = 0; i < styles.length && i < USE_CHECK_LIMIT; i++) if (hit(styles[i].textContent)) return true;
      var styled = doc.querySelectorAll('[style]');
      for (var j = 0; j < styled.length && j < USE_CHECK_LIMIT; j++) if (hit(styled[j].getAttribute('style'))) return true;
    } catch (e) { return false; }
    return false;
  }
  function scheduleUseCheck(set, ss, face) {
    later(function () {
      var st = faces.get(face);
      if (st.status !== 'unloaded' || ss.added.indexOf(face) < 0) return;
      if (familyUsed(ss.document, familyKey(st.familyRaw))) startLoad(face, st);
    });
  }

  // The faces of a document's <style> sheets, rebuilt only when a sheet's text changes.
  function connectedFaces(set, ss) {
    var doc = ss.document;
    if (!doc || typeof doc.querySelectorAll !== 'function') return [];
    var styles;
    try { styles = doc.querySelectorAll('style'); } catch (e) { return []; }
    var out = [];
    var seen = new Set();
    for (var i = 0; i < styles.length; i++) {
      var el = styles[i];
      if (el.hasAttribute && el.hasAttribute('nirvana-sheet-disabled')) continue;
      var text = el.textContent || '';
      if (text.indexOf('@font-face') < 0 && text.toLowerCase().indexOf('@font-face') < 0) continue;
      var entry = ss.cssCache.get(el);
      if (!entry || entry.text !== text) {
        var rows = nCss(text);
        var base = baseURL();
        var made = rows.map(function (row) {
          var values = {};
          for (var j = 0; j < row[2].length; j++) values[row[2][j][0]] = row[2][j][1];
          var face = makeFace(row[0], values, { base: base, element: el });
          var st = faces.get(face);
          var list = nSrc(row[1]);
          st.sources = list === null ? [] : list;
          return face;
        });
        if (entry) entry.faces.forEach(function (f) { detachFace(set, ss, f); });
        entry = { text: text, faces: made };
        ss.cssCache.set(el, entry);
        made.forEach(function (f) { attachFace(set, ss, f); });
      }
      for (var k = 0; k < entry.faces.length; k++) {
        out.push(entry.faces[k]);
        seen.add(el);
      }
    }
    return out;
  }

  // Every face of the set: CSS-connected faces in document order, then added ones.
  function allFaces(set, ss) {
    var css = connectedFaces(set, ss);
    return ss.added.length ? css.concat(ss.added) : css;
  }

  function descriptorsOf(list) {
    return list.map(function (f) {
      var st = faces.get(f);
      return [st.familyRaw, st.desc.style, st.desc.weight, st.desc.stretch, st.desc.unicodeRange];
    });
  }

  // §2.6 "find the matching font faces"; `null` means a syntax error.
  function matching(set, ss, font, text) {
    var list = allFaces(set, ss);
    var r = nMatch(font, text, descriptorsOf(list));
    if (r === null) return null;
    return { faces: r[0].map(function (i) { return list[i]; }), found: r[1] };
  }

  // Whether this realm's EventTarget.prototype.dispatchEvent already calls `on<type>`
  // properties itself (the window DOM prelude's does; a bare worker realm's may not).
  // Probed on first use, after every prelude has run.
  var baseCallsHandlers = null;
  function dispatchCallsHandlers() {
    if (baseCallsHandlers === null) {
      var hits = 0;
      try {
        var probe = new g.EventTarget();
        probe.onnirvanaprobe = function () { hits++; };
        probe.dispatchEvent(new g.Event('nirvanaprobe'));
      } catch (e) { hits = 0; }
      baseCallsHandlers = hits > 0;
    }
    return baseCallsHandlers;
  }

  function makeHandlerAttribute(proto, name) {
    var type = name.slice(2);
    var handlers = new WeakMap();
    Object.defineProperty(proto, name, {
      get: function () { setState(this); var h = handlers.get(this); return h ? h.fn : null; },
      set: function (v) {
        setState(this);
        var old = handlers.get(this);
        if (old && old.wrapper) this.removeEventListener(type, old.wrapper);
        if (typeof v === 'function' || (v !== null && typeof v === 'object')) {
          var self = this;
          var rec = { fn: v, wrapper: null };
          if (!dispatchCallsHandlers()) {
            rec.wrapper = function (ev) {
              var f = rec.fn;
              if (typeof f === 'function') return f.call(self, ev);
              return undefined;
            };
            this.addEventListener(type, rec.wrapper);
          }
          handlers.set(this, rec);
        } else {
          handlers.delete(this);
        }
      },
      enumerable: true, configurable: true
    });
  }

  class FontFaceSet extends g.EventTarget {
    constructor(token, doc) {
      if (token !== TOKEN) throw new TypeError("Failed to construct 'FontFaceSet': Illegal constructor");
      super();
      var ss = {
        added: [],
        loading: [],
        loadedFonts: [],
        failedFonts: [],
        status: 'loaded',
        document: doc || null,
        cssCache: new WeakMap(),
        loadedScheduled: false,
        hadLoad: false
      };
      newReady(ss, this);
      ss.readySettled = true;
      ss.resolveReady(this);
      sets.set(this, ss);
    }

    get size() {
      var ss = setState(this);
      return allFaces(this, ss).length;
    }

    has(font) {
      var ss = setState(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'has' on 'FontFaceSet': 1 argument required, but only 0 present.");
      if (!faces.has(font)) {
        throw new TypeError("Failed to execute 'has' on 'FontFaceSet': parameter 1 is not of type 'FontFace'.");
      }
      return allFaces(this, ss).indexOf(font) >= 0;
    }

    add(font) {
      var ss = setState(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'add' on 'FontFaceSet': 1 argument required, but only 0 present.");
      var st = faces.get(font);
      if (!st) throw new TypeError("Failed to execute 'add' on 'FontFaceSet': parameter 1 is not of type 'FontFace'.");
      if (ss.added.indexOf(font) >= 0) return this;
      if (st.connected) {
        if (allFaces(this, ss).indexOf(font) >= 0) return this;
        throw domError('InvalidModificationError', "Failed to execute 'add' on 'FontFaceSet': Cannot add a CSS-connected FontFace.");
      }
      ss.added.push(font);
      attachFace(this, ss, font);
      registerFace(st);
      if (ss.document && st.status === 'unloaded' && st.sources !== null) scheduleUseCheck(this, ss, font);
      return this;
    }

    delete(font) {
      var ss = setState(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'delete' on 'FontFaceSet': 1 argument required, but only 0 present.");
      var st = faces.get(font);
      if (!st) throw new TypeError("Failed to execute 'delete' on 'FontFaceSet': parameter 1 is not of type 'FontFace'.");
      if (st.connected) return false;
      var i = ss.added.indexOf(font);
      if (i < 0) return false;
      ss.added.splice(i, 1);
      detachFace(this, ss, font);
      if (st.sets.length === 0) unregisterFace(st);
      return true;
    }

    clear() {
      var ss = setState(this);
      var list = ss.added.slice();
      ss.added.length = 0;
      for (var i = 0; i < list.length; i++) {
        detachFace(this, ss, list[i]);
        var fst = faces.get(list[i]);
        if (fst.sets.length === 0) unregisterFace(fst);
      }
    }

    forEach(callback, thisArg) {
      var ss = setState(this);
      if (typeof callback !== 'function') {
        throw new TypeError("Failed to execute 'forEach' on 'FontFaceSet': The callback provided as parameter 1 is not a function.");
      }
      var list = allFaces(this, ss);
      for (var i = 0; i < list.length; i++) callback.call(thisArg, list[i], list[i], this);
    }

    load(font, text) {
      var ss;
      try { ss = setState(this); } catch (e) { return Promise.reject(e); }
      if (arguments.length < 1) {
        return Promise.reject(new TypeError("Failed to execute 'load' on 'FontFaceSet': 1 argument required, but only 0 present."));
      }
      var m;
      try {
        m = matching(this, ss, String(font), text === undefined ? ' ' : String(text));
      } catch (e) {
        return Promise.reject(e);
      }
      if (m === null) return Promise.reject(domError('SyntaxError', 'Could not resolve \'' + String(font) + '\' as a font.'));
      var promises = m.faces.map(function (f) {
        var st = faces.get(f);
        startLoad(f, st);
        return st.promise;
      });
      return Promise.all(promises).then(function () { return m.faces.slice(); });
    }

    check(font, text) {
      var ss = setState(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'check' on 'FontFaceSet': 1 argument required, but only 0 present.");
      var m = matching(this, ss, String(font), text === undefined ? ' ' : String(text));
      if (m === null) throw domError('SyntaxError', 'Could not resolve \'' + String(font) + '\' as a font.');
      for (var i = 0; i < m.faces.length; i++) {
        if (faces.get(m.faces[i]).status !== 'loaded') return false;
      }
      return true;
    }

    get ready() { return setState(this).ready; }
    get status() { return setState(this).status; }
  }

  ['size', 'ready', 'status'].forEach(function (k) {
    var d = Object.getOwnPropertyDescriptor(FontFaceSet.prototype, k);
    d.enumerable = true;
    Object.defineProperty(FontFaceSet.prototype, k, d);
  });
  ['has', 'add', 'delete', 'clear', 'forEach', 'load', 'check'].forEach(function (k) {
    Object.defineProperty(FontFaceSet.prototype, k, { enumerable: true });
  });
  ['onloading', 'onloadingdone', 'onloadingerror'].forEach(function (k) { makeHandlerAttribute(FontFaceSet.prototype, k); });
  defineSetIterators(FontFaceSet.prototype, function (self) { return allFaces(self, setState(self)).slice(); });

  // ---------------------------------------------------------------------------------
  // Globals
  // ---------------------------------------------------------------------------------

  function expose(name, cls) {
    Object.defineProperty(cls, 'name', { value: name, configurable: true });
    Object.defineProperty(cls.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(g, name, { value: cls, writable: true, configurable: true, enumerable: false });
  }
  expose('FontFace', FontFace);
  expose('FontFaceSet', FontFaceSet);
  expose('FontFaceSetLoadEvent', FontFaceSetLoadEvent);
  expose('FontFaceFeatures', FontFaceFeatures);
  expose('FontFaceVariationAxis', FontFaceVariationAxis);
  expose('FontFaceVariations', FontFaceVariations);
  expose('FontFacePalette', FontFacePalette);
  expose('FontFacePalettes', FontFacePalettes);

  // Document's `fonts`: the DOM prelude asks for the document's set once the document
  // object exists.
  var documentSets = new WeakMap();
  Object.defineProperty(g, '__nirvanaDocumentFonts', {
    value: function (doc) {
      var s = documentSets.get(doc);
      if (!s) {
        s = new FontFaceSet(TOKEN, doc);
        documentSets.set(doc, s);
      }
      return s;
    },
    writable: false, enumerable: false, configurable: true
  });

  // WorkerGlobalScope's `fonts`.
  if (typeof g.document === 'undefined' && typeof g.importScripts === 'function') {
    var workerSet = null;
    Object.defineProperty(g, 'fonts', {
      get: function () {
        if (workerSet === null) workerSet = new FontFaceSet(TOKEN, null);
        return workerSet;
      },
      enumerable: true, configurable: true
    });
  }
})();
