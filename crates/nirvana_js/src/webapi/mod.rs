//! Modular Web API browser globals installed per document realm.

use boa_engine::{Context, Source};

/// Installs standard Web API constructors, observers, `URL`, `queueMicrotask`,
/// `Event`/`MouseEvent`/`KeyboardEvent`, and safe non-panicking `Array.prototype.sort`.
pub fn install_web_apis(context: &mut Context) {
    let shim_src = r#"
    (function() {
        var g = globalThis;
        if (typeof g.window === 'undefined') g.window = g;
        if (typeof g.self === 'undefined') g.self = g;

        // Safe pure-JS merge/insertion sort so non-transitive comparators never panic Rust's sort_by.
        var origSort = Array.prototype.sort;
        Array.prototype.sort = function(cmp) {
            if (typeof cmp !== 'function') return origSort.call(this);
            var O = Object(this);
            var len = O.length >>> 0;
            if (len <= 1) return this;
            var items = [];
            for (var i = 0; i < len; i++) {
                if (i in O) items.push(O[i]);
            }
            var n = items.length;
            if (n <= 32) {
                for (var i = 1; i < n; i++) {
                    var key = items[i];
                    var j = i - 1;
                    while (j >= 0 && Number(cmp(items[j], key)) > 0) {
                        items[j + 1] = items[j];
                        j--;
                    }
                    items[j + 1] = key;
                }
            } else {
                var tmp = new Array(n);
                for (var width = 1; width < n; width *= 2) {
                    for (var left = 0; left < n; left += 2 * width) {
                        var mid = Math.min(left + width, n);
                        var right = Math.min(left + 2 * width, n);
                        var l = left, r = mid, k = left;
                        while (l < mid && r < right) {
                            if (Number(cmp(items[l], items[r])) <= 0) tmp[k++] = items[l++];
                            else tmp[k++] = items[r++];
                        }
                        while (l < mid) tmp[k++] = items[l++];
                        while (r < right) tmp[k++] = items[r++];
                    }
                    for (var c = 0; c < n; c++) items[c] = tmp[c];
                }
            }
            for (var k = 0; k < n; k++) O[k] = items[k];
            for (var k = n; k < len; k++) delete O[k];
            return this;
        };

        if (typeof g.queueMicrotask !== 'function') {
            g.queueMicrotask = function(cb) {
                if (typeof cb === 'function') Promise.resolve().then(cb);
            };
        }
        if (typeof g.structuredClone !== 'function') {
            g.structuredClone = function(val) {
                var seen = new WeakMap();
                function clone(v) {
                    if (v === null || typeof v !== 'object') return v;
                    if (seen.has(v)) return seen.get(v);
                    if (v instanceof Date) return new Date(v.getTime());
                    if (v instanceof RegExp) return new RegExp(v.source, v.flags);
                    if (v instanceof ArrayBuffer) return v.slice(0);
                    if (ArrayBuffer.isView(v)) return new v.constructor(v.buffer.slice(v.byteOffset, v.byteOffset + v.byteLength));
                    if (v instanceof Map) {
                        var m = new Map(); seen.set(v, m);
                        v.forEach(function(mv, mk) { m.set(clone(mk), clone(mv)); });
                        return m;
                    }
                    if (v instanceof Set) {
                        var s = new Set(); seen.set(v, s);
                        v.forEach(function(sv) { s.add(clone(sv)); });
                        return s;
                    }
                    if (Array.isArray(v)) {
                        var a = new Array(v.length); seen.set(v, a);
                        for (var i = 0; i < v.length; i++) if (i in v) a[i] = clone(v[i]);
                        return a;
                    }
                    var o = {}; seen.set(v, o);
                    var keys = Object.keys(v);
                    for (var k = 0; k < keys.length; k++) o[keys[k]] = clone(v[keys[k]]);
                    return o;
                }
                return clone(val);
            };
        }
        if (typeof g.navigator === 'undefined') {
            g.navigator = {
                userAgent: 'Mozilla/5.0 (Linux; Android 14; Mobile) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36 Nirvana/1.0',
                language: 'en-US',
                languages: ['en-US', 'en'],
                onLine: true,
                cookieEnabled: true,
                platform: 'Linux aarch64',
                maxTouchPoints: 5
            };
        }
        if (typeof g.performance === 'undefined') {
            var startMs = Date.now();
            var perfEntries = [];
            g.performance = {
                timeOrigin: startMs,
                now: function() { return Date.now() - startMs; },
                mark: function(name) {
                    var e = { name: String(name || ''), entryType: 'mark', startTime: Date.now() - startMs, duration: 0 };
                    perfEntries.push(e);
                    return e;
                },
                measure: function(name) {
                    var e = { name: String(name || ''), entryType: 'measure', startTime: Date.now() - startMs, duration: 0 };
                    perfEntries.push(e);
                    return e;
                },
                clearMarks: function(name) {
                    perfEntries = name ? perfEntries.filter(function(e) { return !(e.entryType === 'mark' && e.name === name); }) : perfEntries.filter(function(e) { return e.entryType !== 'mark'; });
                },
                clearMeasures: function(name) {
                    perfEntries = name ? perfEntries.filter(function(e) { return !(e.entryType === 'measure' && e.name === name); }) : perfEntries.filter(function(e) { return e.entryType !== 'measure'; });
                },
                getEntries: function() { return perfEntries.slice(); },
                getEntriesByType: function(t) { return perfEntries.filter(function(e) { return e.entryType === t; }); },
                getEntriesByName: function(n, t) { return perfEntries.filter(function(e) { return e.name === n && (!t || e.entryType === t); }); },
                timing: { navigationStart: startMs, domLoading: startMs, domInteractive: startMs, domComplete: startMs, loadEventEnd: startMs },
                navigation: { type: 0, redirectCount: 0 }
            };
        }
        if (typeof g.requestAnimationFrame !== 'function') {
            g.requestAnimationFrame = function(cb) { return setTimeout(function() { cb(g.performance.now()); }, 16); };
            g.cancelAnimationFrame = function(id) { clearTimeout(id); };
        }
        if (typeof g.matchMedia !== 'function') {
            g.matchMedia = function(q) {
                var query = String(q || '');
                var w = g.innerWidth || 392;
                var h = g.innerHeight || 844;
                var matched = false;
                var minW = query.match(/min-width\s*:\s*([0-9.]+)px/i);
                var maxW = query.match(/max-width\s*:\s*([0-9.]+)px/i);
                if (minW || maxW) {
                    matched = true;
                    if (minW && w < parseFloat(minW[1])) matched = false;
                    if (maxW && w > parseFloat(maxW[1])) matched = false;
                } else if (/prefers-color-scheme\s*:\s*light/i.test(query)) {
                    matched = true;
                } else if (/orientation\s*:\s*portrait/i.test(query)) {
                    matched = h >= w;
                } else if (/orientation\s*:\s*landscape/i.test(query)) {
                    matched = w > h;
                }
                return {
                    matches: matched,
                    media: query,
                    addListener: function() {},
                    removeListener: function() {},
                    addEventListener: function() {},
                    removeEventListener: function() {}
                };
            };
        }
        if (typeof g.getComputedStyle !== 'function') {
            g.getComputedStyle = function(el) {
                var st = (el && el.style) ? el.style : {};
                var lookup = function(name) {
                    if (typeof name !== 'string' || !name) return '';
                    if (el && typeof g.__nirvanaComputedStyleProp === 'function') {
                        var v = g.__nirvanaComputedStyleProp(el, name);
                        if (v !== undefined && v !== null && v !== '') return String(v);
                    }
                    return st[name] || '';
                };
                return new Proxy(st, {
                    get: function(target, prop) {
                        if (prop === 'getPropertyValue') {
                            return function(name) { return lookup(name); };
                        }
                        if (typeof prop === 'symbol') return target[prop];
                        return lookup(String(prop));
                    }
                });
            };
        }
        if (typeof g.IntersectionObserver === 'undefined') {
            var ioAll = [];
            function effectiveRect(el) {
                var vw = g.innerWidth || 392;
                var cur = el;
                for (var step = 0; step < 6 && cur; step++) {
                    if (typeof cur.getBoundingClientRect === 'function') {
                        var r = cur.getBoundingClientRect();
                        if (r && (r.width > 0 || r.height > 0)) return r;
                    }
                    cur = cur.parentNode;
                }
                return { x: 0, y: 0, top: 0, left: 0, right: vw, bottom: 232, width: vw, height: 232 };
            }
            function notifyIO(obs, el) {
                if (!obs._cb || !el) return;
                var vw = g.innerWidth || 392;
                var vh = g.innerHeight || 844;
                var rect = effectiveRect(el);
                var inView = rect.bottom > -200 && rect.top < vh + 400 && rect.right > 0 && rect.left < vw;
                try {
                    obs._cb([{
                        target: el,
                        isIntersecting: inView,
                        intersectionRatio: inView ? 1.0 : 0.0,
                        boundingClientRect: rect,
                        intersectionRect: inView ? rect : { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0 },
                        rootBounds: { x: 0, y: 0, top: 0, left: 0, right: vw, bottom: vh, width: vw, height: vh },
                        time: g.performance.now()
                    }], obs);
                } catch (_) {}
            }
            g.__nirvanaNotifyObservers = function() {
                for (var i = 0; i < ioAll.length; i++) {
                    var o = ioAll[i];
                    var ts = o._targets.slice();
                    for (var j = 0; j < ts.length; j++) notifyIO(o, ts[j]);
                }
            };
            g.IntersectionObserver = function IntersectionObserver(cb) {
                this._cb = typeof cb === 'function' ? cb : null;
                this._targets = [];
                ioAll.push(this);
                this.observe = function(el) {
                    if (!el) return;
                    if (this._targets.indexOf(el) === -1) this._targets.push(el);
                    var self = this;
                    if (self._cb) {
                        g.queueMicrotask(function() { notifyIO(self, el); });
                    }
                };
                this.unobserve = function(el) {
                    this._targets = this._targets.filter(function(t) { return t !== el; });
                };
                this.disconnect = function() { this._targets = []; };
                this.takeRecords = function() { return []; };
            };
        }
        if (typeof g.ResizeObserver === 'undefined') {
            var roAll = [];
            function notifyRO(obs, el) {
                if (!obs._cb || !el) return;
                var vw = g.innerWidth || 392;
                var rect = (typeof el.getBoundingClientRect === 'function')
                    ? el.getBoundingClientRect()
                    : { x: 0, y: 0, top: 0, left: 0, width: vw, height: 232 };
                if (!rect || (rect.width <= 0 && rect.height <= 0)) {
                    var p = el.parentNode;
                    for (var s = 0; s < 5 && p; s++) {
                        if (typeof p.getBoundingClientRect === 'function') {
                            var pr = p.getBoundingClientRect();
                            if (pr && (pr.width > 0 || pr.height > 0)) { rect = pr; break; }
                        }
                        p = p.parentNode;
                    }
                }
                var w = (rect && rect.width > 0) ? rect.width : vw;
                var h = (rect && rect.height > 0) ? rect.height : 232;
                var box = [{ inlineSize: w, blockSize: h }];
                try {
                    obs._cb([{
                        target: el,
                        contentRect: { x: 0, y: 0, top: 0, left: 0, right: w, bottom: h, width: w, height: h },
                        contentBoxSize: box,
                        borderBoxSize: box,
                        devicePixelContentBoxSize: box
                    }], obs);
                } catch (_) {}
            }
            var origNotify = g.__nirvanaNotifyObservers;
            g.__nirvanaNotifyObservers = function() {
                if (typeof origNotify === 'function') origNotify();
                for (var i = 0; i < roAll.length; i++) {
                    var o = roAll[i];
                    var ts = o._targets.slice();
                    for (var j = 0; j < ts.length; j++) notifyRO(o, ts[j]);
                }
            };
            g.ResizeObserver = function ResizeObserver(cb) {
                this._cb = typeof cb === 'function' ? cb : null;
                this._targets = [];
                roAll.push(this);
                this.observe = function(el) {
                    if (!el) return;
                    if (this._targets.indexOf(el) === -1) this._targets.push(el);
                    var self = this;
                    if (self._cb) {
                        g.queueMicrotask(function() { notifyRO(self, el); });
                    }
                };
                this.unobserve = function(el) {
                    this._targets = this._targets.filter(function(t) { return t !== el; });
                };
                this.disconnect = function() { this._targets = []; };
            };
        }
        if (typeof g.MutationObserver === 'undefined') {
            var moList = [];
            g.__nirvanaHasObservers = false;
            g.__nirvanaEmitMutation = function(type, target, attrName, addedNodes, removedNodes) {
                if (!moList.length) return;
                for (var i = 0; i < moList.length; i++) {
                    var obs = moList[i];
                    for (var j = 0; j < obs._entries.length; j++) {
                        var entry = obs._entries[j];
                        var matches = entry.target === target;
                        if (!matches && entry.opts && entry.opts.subtree) {
                            var p = target && target.parentNode;
                            while (p) {
                                if (p === entry.target) { matches = true; break; }
                                p = p.parentNode;
                            }
                        }
                        if (!matches) continue;
                        if (type === 'attributes' && (!entry.opts || !entry.opts.attributes)) continue;
                        if (type === 'childList' && (!entry.opts || !entry.opts.childList)) continue;
                        if (type === 'characterData' && (!entry.opts || !entry.opts.characterData)) continue;
                        obs._queue.push({
                            type: type,
                            target: target,
                            addedNodes: addedNodes || [],
                            removedNodes: removedNodes || [],
                            previousSibling: null,
                            nextSibling: null,
                            attributeName: attrName || null,
                            attributeNamespace: null,
                            oldValue: null
                        });
                        if (!obs._scheduled) {
                            obs._scheduled = true;
                            (function(o) {
                                g.queueMicrotask(function() {
                                    o._scheduled = false;
                                    var recs = o._queue.splice(0, o._queue.length);
                                    if (recs.length && typeof o._cb === 'function') {
                                        try { o._cb(recs, o); } catch (_) {}
                                    }
                                });
                            })(obs);
                        }
                        break;
                    }
                }
            };
            g.MutationObserver = function MutationObserver(cb) {
                this._cb = cb;
                this._entries = [];
                this._queue = [];
                this._scheduled = false;
                this.observe = function(target, opts) {
                    if (!target) return;
                    this._entries.push({ target: target, opts: opts || { childList: true, attributes: true } });
                    if (moList.indexOf(this) === -1) moList.push(this);
                    g.__nirvanaHasObservers = moList.length > 0;
                };
                this.disconnect = function() {
                    this._entries = [];
                    this._queue = [];
                    var idx = moList.indexOf(this);
                    if (idx !== -1) moList.splice(idx, 1);
                    g.__nirvanaHasObservers = moList.length > 0;
                };
                this.takeRecords = function() {
                    return this._queue.splice(0, this._queue.length);
                };
            };
        }
        if (typeof g.requestIdleCallback !== 'function') {
            g.requestIdleCallback = function(cb) {
                return setTimeout(function() {
                    cb({ didTimeout: false, timeRemaining: function() { return 16; } });
                }, 0);
            };
            g.cancelIdleCallback = function(id) { clearTimeout(id); };
        }
        if (typeof g.customElements === 'undefined') {
            var ceMap = Object.create(null);
            var ceWaiters = Object.create(null);
            var ceUpgraded = new WeakSet();
            function upgradeElement(el, ctor) {
                if (!el || !ctor || ceUpgraded.has(el)) return;
                ceUpgraded.add(el);
                try {
                    // Spec-exact custom element construction: set __nirvanaUpgradingEl so
                    // `super()` inside `class X extends HTMLElement` returns `el` and runs
                    // all class field initializers on the real DOM element.
                    g.__nirvanaUpgradingEl = el;
                    try {
                        new ctor();
                    } finally {
                        g.__nirvanaUpgradingEl = null;
                    }
                } catch (_) {
                    try {
                        if (ctor.prototype && Object.getPrototypeOf(el) !== ctor.prototype) {
                            Object.setPrototypeOf(el, ctor.prototype);
                        }
                    } catch (_2) {}
                }
                try {
                    if (typeof el.connectedCallback === 'function' && el.isConnected !== false) {
                        el.connectedCallback();
                    }
                } catch (e) {
                    if (g.console) console.error('customElements connectedCallback:', String(e));
                }
            }
            g.__nirvanaUpgradeCustomElement = function(el) {
                if (!el || !el.tagName) return;
                var ctor = ceMap[String(el.tagName).toLowerCase()];
                if (ctor) upgradeElement(el, ctor);
            };
            g.customElements = {
                define: function(name, ctor) {
                    var key = String(name).toLowerCase();
                    ceMap[key] = ctor;
                    if (g.document && typeof g.document.querySelectorAll === 'function') {
                        try {
                            var existing = g.document.querySelectorAll(key);
                            for (var j = 0; j < existing.length; j++) upgradeElement(existing[j], ctor);
                        } catch (_) {}
                    }
                    if (ceWaiters[key]) {
                        var list = ceWaiters[key];
                        delete ceWaiters[key];
                        for (var i = 0; i < list.length; i++) list[i](ctor);
                    }
                },
                get: function(name) { return ceMap[String(name).toLowerCase()]; },
                whenDefined: function(name) {
                    var key = String(name).toLowerCase();
                    if (ceMap[key]) return Promise.resolve(ceMap[key]);
                    return new Promise(function(resolve) {
                        if (!ceWaiters[key]) ceWaiters[key] = [];
                        ceWaiters[key].push(resolve);
                    });
                },
                upgrade: function(root) {
                    if (!root) return;
                    g.__nirvanaUpgradeCustomElement(root);
                    if (typeof root.querySelectorAll === 'function') {
                        var keys = Object.keys(ceMap);
                        for (var i = 0; i < keys.length; i++) {
                            try {
                                var list = root.querySelectorAll(keys[i]);
                                for (var j = 0; j < list.length; j++) upgradeElement(list[j], ceMap[keys[i]]);
                            } catch (_) {}
                        }
                    }
                }
            };
        }
        if (typeof g.AbortController === 'undefined') {
            g.AbortSignal = function AbortSignal() {
                this.aborted = false;
                this.reason = undefined;
                this._listeners = [];
                this.addEventListener = function(t, fn) { if (t === 'abort' && typeof fn === 'function') this._listeners.push(fn); };
                this.removeEventListener = function(t, fn) { this._listeners = this._listeners.filter(function(f) { return f !== fn; }); };
                this.throwIfAborted = function() { if (this.aborted) throw this.reason; };
            };
            g.AbortSignal.abort = function(reason) {
                var s = new g.AbortSignal();
                s.aborted = true;
                s.reason = reason !== undefined ? reason : new Error('AbortError');
                return s;
            };
            g.AbortSignal.timeout = function(ms) {
                var c = new g.AbortController();
                setTimeout(function() { c.abort(new Error('TimeoutError')); }, Number(ms) || 0);
                return c.signal;
            };
            g.AbortSignal.any = function(signals) {
                var c = new g.AbortController();
                var list = Array.from(signals || []);
                for (var i = 0; i < list.length; i++) {
                    var sig = list[i];
                    if (sig && sig.aborted) { c.abort(sig.reason); break; }
                    if (sig && typeof sig.addEventListener === 'function') {
                        (function(s) { s.addEventListener('abort', function() { c.abort(s.reason); }); })(sig);
                    }
                }
                return c.signal;
            };
            g.AbortController = function AbortController() {
                this.signal = new g.AbortSignal();
                this.abort = function(reason) {
                    if (this.signal.aborted) return;
                    this.signal.aborted = true;
                    this.signal.reason = reason !== undefined ? reason : new Error('AbortError');
                    var ls = this.signal._listeners.slice();
                    for (var i = 0; i < ls.length; i++) {
                        try { ls[i](new g.Event('abort')); } catch (_) {}
                    }
                };
            };
        }
        if (typeof g.Headers === 'undefined') {
            g.Headers = function Headers(init) {
                this._map = Object.create(null);
                if (init instanceof g.Headers) {
                    var ks0 = Object.keys(init._map);
                    for (var a = 0; a < ks0.length; a++) this._map[ks0[a]] = init._map[ks0[a]];
                } else if (Array.isArray(init)) {
                    for (var b = 0; b < init.length; b++) {
                        if (init[b] && init[b].length >= 2) this._map[String(init[b][0]).toLowerCase()] = String(init[b][1]);
                    }
                } else if (init && typeof init === 'object') {
                    var keys = Object.keys(init);
                    for (var i = 0; i < keys.length; i++) {
                        this._map[keys[i].toLowerCase()] = String(init[keys[i]]);
                    }
                }
                this.get = function(k) { var v = this._map[String(k).toLowerCase()]; return v === undefined ? null : v; };
                this.set = function(k, v) { this._map[String(k).toLowerCase()] = String(v); };
                this.append = function(k, v) {
                    var lk = String(k).toLowerCase();
                    this._map[lk] = lk in this._map ? (this._map[lk] + ', ' + String(v)) : String(v);
                };
                this.has = function(k) { return String(k).toLowerCase() in this._map; };
                this.delete = function(k) { delete this._map[String(k).toLowerCase()]; };
                this.forEach = function(cb, thisArg) {
                    var ks = Object.keys(this._map);
                    for (var i = 0; i < ks.length; i++) cb.call(thisArg, this._map[ks[i]], ks[i], this);
                };
                this.entries = function() {
                    var self = this;
                    return Object.keys(this._map).map(function(k) { return [k, self._map[k]]; })[Symbol.iterator]();
                };
                this.keys = function() { return Object.keys(this._map)[Symbol.iterator](); };
                this.values = function() {
                    var self = this;
                    return Object.keys(this._map).map(function(k) { return self._map[k]; })[Symbol.iterator]();
                };
                this[Symbol.iterator] = function() { return this.entries(); };
            };
        }
        if (typeof g.TextEncoder === 'undefined') {
            g.TextEncoder = function TextEncoder() {
                this.encoding = 'utf-8';
                this.encode = function(str) {
                    var s = String(str || '');
                    var out = [];
                    for (var i = 0; i < s.length; i++) {
                        var c = s.charCodeAt(i);
                        if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length) {
                            var c2 = s.charCodeAt(i + 1);
                            if (c2 >= 0xdc00 && c2 <= 0xdfff) {
                                var cp = 0x10000 + ((c - 0xd800) << 10) + (c2 - 0xdc00);
                                out.push(0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3f), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
                                i++;
                                continue;
                            }
                        }
                        if (c < 0x80) out.push(c);
                        else if (c < 0x800) { out.push(0xc0 | (c >> 6), 0x80 | (c & 0x3f)); }
                        else { out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 0x3f), 0x80 | (c & 0x3f)); }
                    }
                    return new Uint8Array(out);
                };
                this.encodeInto = function(str, dest) {
                    var enc = this.encode(str);
                    var n = Math.min(enc.length, dest.length);
                    for (var i = 0; i < n; i++) dest[i] = enc[i];
                    return { read: str.length, written: n };
                };
            };
        }
        if (typeof g.TextDecoder === 'undefined') {
            g.TextDecoder = function TextDecoder(label) {
                this.encoding = String(label || 'utf-8').toLowerCase();
                this.decode = function(buf) {
                    if (!buf) return '';
                    var bytes = buf instanceof Uint8Array ? buf : (ArrayBuffer.isView(buf) ? new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength) : new Uint8Array(buf));
                    var out = '';
                    var i = 0;
                    while (i < bytes.length) {
                        var b0 = bytes[i++];
                        if (b0 < 0x80) {
                            out += String.fromCharCode(b0);
                        } else if ((b0 & 0xe0) === 0xc0 && i < bytes.length) {
                            out += String.fromCharCode(((b0 & 0x1f) << 6) | (bytes[i++] & 0x3f));
                        } else if ((b0 & 0xf0) === 0xe0 && i + 1 < bytes.length) {
                            out += String.fromCharCode(((b0 & 0x0f) << 12) | ((bytes[i++] & 0x3f) << 6) | (bytes[i++] & 0x3f));
                        } else if ((b0 & 0xf8) === 0xf0 && i + 2 < bytes.length) {
                            var cp = ((b0 & 0x07) << 18) | ((bytes[i++] & 0x3f) << 12) | ((bytes[i++] & 0x3f) << 6) | (bytes[i++] & 0x3f);
                            cp -= 0x10000;
                            out += String.fromCharCode(0xd800 + (cp >> 10), 0xdc00 + (cp & 0x3ff));
                        } else {
                            out += '\uFFFD';
                        }
                    }
                    return out;
                };
            };
        }
        if (typeof g.crypto === 'undefined') {
            g.crypto = {
                getRandomValues: function(arr) {
                    for (var i = 0; i < arr.length; i++) arr[i] = Math.floor(Math.random() * 256);
                    return arr;
                },
                randomUUID: function() {
                    return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, function(c) {
                        var r = (Math.random() * 16) | 0;
                        return (c === 'x' ? r : (r & 0x3) | 0x8).toString(16);
                    });
                }
            };
        }
        if (typeof g.innerWidth === 'undefined') g.innerWidth = 392;
        if (typeof g.innerHeight === 'undefined') g.innerHeight = 844;
        if (typeof g.devicePixelRatio === 'undefined') g.devicePixelRatio = 2.75;
        if (typeof g.screen === 'undefined') g.screen = { width: 392, height: 844, availWidth: 392, availHeight: 844 };
        if (typeof g.history === 'undefined') {
            g.history = {
                length: 1,
                state: null,
                pushState: function(s, _t, u) { this.state = s; this.length++; },
                replaceState: function(s, _t, u) { this.state = s; },
                back: function() {},
                forward: function() {},
                go: function() {}
            };
        }

        // Standard DOM constructor hierarchy stubs expected by React/Vue/Next.js
        if (typeof g.EventTarget === 'undefined') g.EventTarget = function EventTarget() {};
        if (typeof g.Node === 'undefined') {
            g.Node = function Node() {};
            g.Node.ELEMENT_NODE = 1;
            g.Node.TEXT_NODE = 3;
            g.Node.COMMENT_NODE = 8;
            g.Node.DOCUMENT_NODE = 9;
            g.Node.DOCUMENT_FRAGMENT_NODE = 11;
        }
        if (typeof g.Element === 'undefined') g.Element = function Element() {};
        if (typeof g.HTMLElement === 'undefined') g.HTMLElement = function HTMLElement() {};
        if (typeof g.SVGElement === 'undefined') g.SVGElement = function SVGElement() {};
        if (typeof g.HTMLAnchorElement === 'undefined') g.HTMLAnchorElement = function HTMLAnchorElement() {};
        if (typeof g.HTMLButtonElement === 'undefined') g.HTMLButtonElement = function HTMLButtonElement() {};
        if (typeof g.HTMLInputElement === 'undefined') g.HTMLInputElement = function HTMLInputElement() {};
        if (typeof g.HTMLFormElement === 'undefined') g.HTMLFormElement = function HTMLFormElement() {};

        if (typeof g.Event === 'undefined') {
            g.Event = function Event(type, init) {
                this.type = String(type || '');
                this.bubbles = !!(init && init.bubbles);
                this.cancelable = !!(init && init.cancelable);
                this.defaultPrevented = false;
                this.preventDefault = function() { this.defaultPrevented = true; };
                this.stopPropagation = function() {};
                this.stopImmediatePropagation = function() {};
            };
        }
        if (typeof g.CustomEvent === 'undefined') {
            g.CustomEvent = function CustomEvent(type, init) {
                g.Event.call(this, type, init);
                this.detail = init ? init.detail : null;
            };
        }
        if (typeof g.MouseEvent === 'undefined') {
            g.MouseEvent = function MouseEvent(type, init) {
                g.Event.call(this, type, init);
                this.button = (init && init.button) || 0;
                this.clientX = (init && init.clientX) || 0;
                this.clientY = (init && init.clientY) || 0;
            };
        }
        if (typeof g.KeyboardEvent === 'undefined') {
            g.KeyboardEvent = function KeyboardEvent(type, init) {
                g.Event.call(this, type, init);
                this.key = (init && init.key) || '';
                this.code = (init && init.code) || '';
            };
        }
        if (typeof g.URLSearchParams === 'undefined') {
            g.URLSearchParams = function URLSearchParams(init) {
                this._entries = [];
                if (init instanceof g.URLSearchParams) {
                    for (var j = 0; j < init._entries.length; j++) this._entries.push([init._entries[j][0], init._entries[j][1]]);
                } else if (Array.isArray(init)) {
                    for (var a = 0; a < init.length; a++) if (init[a] && init[a].length >= 2) this._entries.push([String(init[a][0]), String(init[a][1])]);
                } else if (init && typeof init === 'object') {
                    var ks = Object.keys(init);
                    for (var b = 0; b < ks.length; b++) this._entries.push([ks[b], String(init[ks[b]])]);
                } else {
                    var raw = String(init || '').replace(/^\?/, '');
                    if (raw) {
                        var parts = raw.split('&');
                        for (var i = 0; i < parts.length; i++) {
                            if (!parts[i]) continue;
                            var eq = parts[i].indexOf('=');
                            var k = eq >= 0 ? decodeURIComponent(parts[i].slice(0, eq).replace(/\+/g, ' ')) : decodeURIComponent(parts[i].replace(/\+/g, ' '));
                            var v = eq >= 0 ? decodeURIComponent(parts[i].slice(eq + 1).replace(/\+/g, ' ')) : '';
                            this._entries.push([k, v]);
                        }
                    }
                }
                this.get = function(k) {
                    for (var i = 0; i < this._entries.length; i++) if (this._entries[i][0] === k) return this._entries[i][1];
                    return null;
                };
                this.getAll = function(k) {
                    return this._entries.filter(function(e) { return e[0] === k; }).map(function(e) { return e[1]; });
                };
                this.set = function(k, v) {
                    this.delete(k);
                    this._entries.push([String(k), String(v)]);
                };
                this.append = function(k, v) { this._entries.push([String(k), String(v)]); };
                this.has = function(k) { return this.get(k) !== null; };
                this.delete = function(k) { this._entries = this._entries.filter(function(e) { return e[0] !== k; }); };
                this.sort = function() { this._entries.sort(function(a, b) { return a[0] < b[0] ? -1 : (a[0] > b[0] ? 1 : 0); }); };
                this.forEach = function(cb, thisArg) {
                    for (var i = 0; i < this._entries.length; i++) cb.call(thisArg, this._entries[i][1], this._entries[i][0], this);
                };
                this.entries = function() { return this._entries.slice()[Symbol.iterator](); };
                this.keys = function() { return this._entries.map(function(e) { return e[0]; })[Symbol.iterator](); };
                this.values = function() { return this._entries.map(function(e) { return e[1]; })[Symbol.iterator](); };
                this[Symbol.iterator] = function() { return this.entries(); };
                Object.defineProperty(this, 'size', { get: function() { return this._entries.length; }, configurable: true });
                this.toString = function() {
                    return this._entries.map(function(e) { return encodeURIComponent(e[0]) + '=' + encodeURIComponent(e[1]); }).join('&');
                };
            };
        }
        if (typeof g.URL === 'undefined') {
            g.URL = function URL(input, base) {
                var raw = String(input || '');
                if (base && !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(raw)) {
                    var b = String(base);
                    var mBase = b.match(/^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^\/?#]+)/);
                    if (raw.startsWith('//')) {
                        var proto = (b.match(/^([a-zA-Z][a-zA-Z0-9+.-]*:)/) || ['', 'https:'])[1];
                        raw = proto + raw;
                    } else if (raw.startsWith('/') && mBase) {
                        raw = mBase[1] + raw;
                    } else {
                        raw = b.replace(/[?#].*$/, '').replace(/[^\/]*$/, '') + raw;
                    }
                }
                this.href = raw;
                var m = raw.match(/^([a-zA-Z][a-zA-Z0-9+.-]*:)\/\/([^\/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/);
                this.protocol = m ? m[1] : '';
                this.host = m ? m[2] : '';
                this.hostname = this.host.split(':')[0] || '';
                this.port = this.host.indexOf(':') >= 0 ? this.host.split(':')[1] : '';
                this.origin = this.protocol && this.host ? (this.protocol + '//' + this.host) : 'null';
                this.pathname = m ? (m[3] || '/') : raw;
                this.search = m && m[4] ? m[4] : '';
                this.hash = m && m[5] ? m[5] : '';
                this.searchParams = new g.URLSearchParams(this.search);
                this.toString = function() { return this.href; };
                this.toJSON = function() { return this.href; };
            };
            g.URL.canParse = function(input, base) {
                try { var u = new g.URL(input, base); return !!u.protocol; } catch (_) { return false; }
            };
            g.URL.createObjectURL = function() { return 'blob:nirvana/' + Math.random().toString(36).slice(2); };
            g.URL.revokeObjectURL = function() {};
        }
        if (typeof g.fetch !== 'function') {
            g.fetch = function(url) {
                return Promise.resolve({
                    ok: false,
                    status: 0,
                    url: String(url || ''),
                    text: function() { return Promise.resolve(''); },
                    json: function() { return Promise.resolve({}); }
                });
            };
        }
    })();
    "#;
    let _ = context.eval(Source::from_bytes(shim_src.as_bytes()));
}
