//! Modular Web API browser globals installed per document realm.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

use priti12::{Value, Vm};

pub mod compression;
pub mod text_codec;
pub mod cssom;
pub mod font_loading;
pub mod geometry;
pub mod transform_list;
pub mod typed_om;

/// Installs standard Web API constructors, observers, `URL`, `queueMicrotask`,
/// WHATWG Streams (`ReadableStream`, `WritableStream`, `TransformStream`),
/// CSPRNG `crypto.getRandomValues`, and `Event`/`MouseEvent`/`KeyboardEvent`.
pub fn install_web_apis(vm: &mut Vm) {
    text_codec::install(vm);
    let rand_fn = crate::host::host_fn(vm, "__nirvanaCryptoFill", 1, |vm, _this, args, _| {
        let len = crate::host::arg_num(vm, args, 0, 0.0);
        if !len.is_finite() || !(0.0..=65536.0).contains(&len) {
            return Err(vm.range_error("QuotaExceededError: crypto.getRandomValues byteLength exceeds 65536"));
        }
        let n = len as usize;
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            // Each RandomState instance pulls fresh 128-bit OS entropy (BCryptGenRandom / getrandom).
            let word = RandomState::new().build_hasher().finish().to_le_bytes();
            let take = (n - out.len()).min(8);
            out.extend_from_slice(&word[..take]);
        }
        Ok(priti12::typed_array::new_array_buffer(vm, out))
    });
    crate::host::global_set(vm, "__nirvanaCryptoFill", Value::Object(rand_fn));
    if let Err(e) = crate::host::eval_cached_prelude!(vm, DOMEXCEPTION_PRELUDE, "nirvana:domexception") {
        eprintln!("nirvana_js: DOMException prelude failed: {e}");
    }
    if let Err(e) = crate::host::eval_cached_prelude!(vm, WEBAPI_SHIM, "nirvana:webapi") {
        eprintln!("nirvana_js: web API shims failed: {e}");
    }
    if let Err(e) = crate::host::eval_cached_prelude!(vm, STREAMS_PRELUDE, "nirvana:streams") {
        eprintln!("nirvana_js: streams prelude failed: {e}");
    }
    geometry::install(vm);
    compression::install(vm);
    font_loading::install(vm);
}

const STREAMS_PRELUDE: &str = include_str!("streams_prelude.js");
const DOMEXCEPTION_PRELUDE: &str = include_str!("domexception_prelude.js");

const WEBAPI_SHIM: &str = r#"
    (function() {
        var g = globalThis;
        if (typeof g.window === 'undefined') g.window = g;
        if (typeof g.self === 'undefined') g.self = g;
        var _evHandlers = [
            'onload', 'onerror', 'onunload', 'onbeforeunload', 'onresize', 'onscroll',
            'onpageshow', 'onpagehide', 'onhashchange', 'onpopstate', 'onmessage',
            'onmessageerror', 'ononline', 'onoffline', 'onstorage',
            'onunhandledrejection', 'onrejectionhandled', 'onfocus', 'onblur',
            'onclick', 'ondblclick', 'onmousedown', 'onmouseup', 'onmousemove',
            'onmouseenter', 'onmouseleave', 'onmouseover', 'onmouseout', 'oncontextmenu',
            'onkeydown', 'onkeyup', 'onkeypress', 'oninput', 'onchange', 'onsubmit',
            'onreset', 'onselect', 'onwheel', 'onabort', 'oncanplay', 'onended',
            'onloadeddata', 'onloadedmetadata', 'onpause', 'onplay', 'onplaying',
            'onprogress', 'onseeked', 'onseeking', 'ontimeupdate', 'onvolumechange',
            'onwaiting', 'onanimationstart', 'onanimationend', 'onanimationiteration',
            'ontransitionend', 'ontouchstart', 'ontouchmove', 'ontouchend', 'ontouchcancel',
            'onpointerdown', 'onpointerup', 'onpointermove', 'onpointercancel',
            'onvisibilitychange', 'onsecuritypolicyviolation'
        ];
        for (var _hi = 0; _hi < _evHandlers.length; _hi++) {
            if (!(_evHandlers[_hi] in g)) g[_evHandlers[_hi]] = null;
        }

        if (typeof g.atob !== 'function') {
            var B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
            g.btoa = function btoa(str) {
                var s = String(str);
                var out = '';
                for (var i = 0; i < s.length; i += 3) {
                    var a = s.charCodeAt(i);
                    var b = i + 1 < s.length ? s.charCodeAt(i + 1) : 0;
                    var c = i + 2 < s.length ? s.charCodeAt(i + 2) : 0;
                    if (a > 255 || b > 255 || c > 255) throw new Error('InvalidCharacterError');
                    var n = (a << 16) | (b << 8) | c;
                    out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63]
                        + (i + 1 < s.length ? B64[(n >> 6) & 63] : '=')
                        + (i + 2 < s.length ? B64[n & 63] : '=');
                }
                return out;
            };
            g.atob = function atob(str) {
                var s = String(str).replace(/[\t\n\f\r ]+/g, '');
                if (s.length % 4 === 1) throw new Error('InvalidCharacterError');
                var out = '';
                var i = 0;
                while (i < s.length) {
                    var c1 = B64.indexOf(s[i++]);
                    var c2 = B64.indexOf(s[i++]);
                    var ch3 = s[i++];
                    var ch4 = s[i++];
                    var c3 = ch3 === '=' ? -1 : B64.indexOf(ch3);
                    var c4 = ch4 === '=' ? -1 : B64.indexOf(ch4);
                    if (c1 < 0 || c2 < 0 || (ch3 !== '=' && c3 < 0) || (ch4 !== '=' && c4 < 0)) {
                        throw new Error('InvalidCharacterError');
                    }
                    var n = (c1 << 18) | (c2 << 12) | ((c3 < 0 ? 0 : c3) << 6) | (c4 < 0 ? 0 : c4);
                    out += String.fromCharCode((n >> 16) & 255);
                    if (c3 >= 0) out += String.fromCharCode((n >> 8) & 255);
                    if (c4 >= 0) out += String.fromCharCode(n & 255);
                }
                return out;
            };
        }
        if (typeof g.escape !== 'function') {
            g.escape = function escape(str) {
                return String(str).replace(/[^A-Za-z0-9@*_+\-./]/g, function(ch) {
                    var c = ch.charCodeAt(0);
                    return c < 256 ? '%' + ('0' + c.toString(16).toUpperCase()).slice(-2) : '%u' + ('000' + c.toString(16).toUpperCase()).slice(-4);
                });
            };
            g.unescape = function unescape(str) {
                return String(str).replace(/%u([0-9A-Fa-f]{4})|%([0-9A-Fa-f]{2})/g, function(_, u, h) {
                    return String.fromCharCode(parseInt(u || h, 16));
                });
            };
        }
        if (typeof g.Intl === 'undefined') {
            function makeLocaleCtor(name, optsBuilder, fmtFn) {
                function Ctor(locales, options) {
                    if (!(this instanceof Ctor)) return new Ctor(locales, options);
                    this._locale = Array.isArray(locales) ? (locales[0] || 'en-US') : (locales || 'en-US');
                    this._opts = options || {};
                }
                Ctor.prototype.format = fmtFn;
                Ctor.prototype.formatToParts = function(v) { return [{ type: 'literal', value: this.format(v) }]; };
                Ctor.prototype.resolvedOptions = function() { return optsBuilder(this._locale, this._opts); };
                Ctor.supportedLocalesOf = function(l) { return Array.isArray(l) ? l.slice() : (l ? [String(l)] : ['en-US']); };
                try { Object.defineProperty(Ctor, 'name', { value: name }); } catch (_) {}
                return Ctor;
            }
            g.Intl = {
                DateTimeFormat: makeLocaleCtor('DateTimeFormat', function(loc, o) {
                    return { locale: String(loc), calendar: 'gregory', numberingSystem: 'latn', timeZone: o.timeZone || 'UTC' };
                }, function(d) { return new Date(d === undefined ? Date.now() : d).toUTCString(); }),
                NumberFormat: makeLocaleCtor('NumberFormat', function(loc, o) {
                    return { locale: String(loc), numberingSystem: 'latn', style: o.style || 'decimal' };
                }, function(n) { return String(Number(n)); }),
                Collator: makeLocaleCtor('Collator', function(loc) {
                    return { locale: String(loc), usage: 'sort', sensitivity: 'variant' };
                }, function() { return { compare: function(a, b) { return a < b ? -1 : (a > b ? 1 : 0); } }; }),
                PluralRules: makeLocaleCtor('PluralRules', function(loc) {
                    return { locale: String(loc), type: 'cardinal', pluralCategories: ['one', 'other'] };
                }, function() { return 'other'; }),
                RelativeTimeFormat: makeLocaleCtor('RelativeTimeFormat', function(loc) {
                    return { locale: String(loc), numeric: 'always', style: 'long' };
                }, function(v, u) { return v + ' ' + u; }),
                ListFormat: makeLocaleCtor('ListFormat', function(loc) {
                    return { locale: String(loc), type: 'conjunction', style: 'long' };
                }, function(list) { return Array.from(list || []).join(', '); }),
                getCanonicalLocales: function(l) { return Array.isArray(l) ? l.slice() : (l ? [String(l)] : []); },
                supportedValuesOf: function() { return []; }
            };
            g.Intl.Collator.prototype.compare = function(a, b) { return a < b ? -1 : (a > b ? 1 : 0); };
            g.Intl.PluralRules.prototype.select = function(n) { return n === 1 ? 'one' : 'other'; };
        }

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
            var chromeBrands = [
                { brand: 'Google Chrome', version: '131' },
                { brand: 'Chromium', version: '131' },
                { brand: 'Not_A Brand', version: '24' }
            ];
            var uaDataObj = {
                brands: chromeBrands,
                mobile: true,
                platform: 'Android',
                getHighEntropyValues: function(hints) {
                    var res = {
                        brands: chromeBrands.slice(),
                        mobile: true,
                        platform: 'Android'
                    };
                    var list = Array.isArray(hints) ? hints : [];
                    for (var i = 0; i < list.length; i++) {
                        switch (String(list[i])) {
                            case 'architecture': res.architecture = 'arm'; break;
                            case 'bitness': res.bitness = '64'; break;
                            case 'model': res.model = 'Pixel 8'; break;
                            case 'platform': res.platform = 'Android'; break;
                            case 'platformVersion': res.platformVersion = '14.0.0'; break;
                            case 'uaFullVersion': res.uaFullVersion = '131.0.6778.200'; break;
                            case 'wow64': res.wow64 = false; break;
                            case 'fullVersionList':
                                res.fullVersionList = [
                                    { brand: 'Google Chrome', version: '131.0.6778.200' },
                                    { brand: 'Chromium', version: '131.0.6778.200' },
                                    { brand: 'Not_A Brand', version: '24.0.0.0' }
                                ];
                                break;
                        }
                    }
                    return Promise.resolve(res);
                },
                toJSON: function() {
                    return { brands: chromeBrands.slice(), mobile: true, platform: 'Android' };
                }
            };
            g.navigator = {
                userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36',
                appVersion: '5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36',
                appName: 'Netscape',
                appCodeName: 'Mozilla',
                product: 'Gecko',
                productSub: '20030107',
                vendor: 'Google Inc.',
                vendorSub: '',
                language: 'en-US',
                languages: ['en-US', 'en'],
                onLine: true,
                cookieEnabled: true,
                platform: 'Linux aarch64',
                maxTouchPoints: 5,
                hardwareConcurrency: 8,
                deviceMemory: 8,
                webdriver: false,
                pdfViewerEnabled: false,
                doNotTrack: null,
                userAgentData: uaDataObj,
                connection: {
                    effectiveType: '4g',
                    rtt: 50,
                    downlink: 10,
                    saveData: false,
                    addEventListener: function() {},
                    removeEventListener: function() {}
                },
                plugins: [],
                mimeTypes: []
            };
        }
        if (typeof g.chrome === 'undefined') {
            g.chrome = {
                app: { isInstalled: false, getDetails: function() { return null; } },
                runtime: {},
                loadTimes: function() { return {}; },
                csi: function() { return { startE: Date.now(), onloadT: Date.now(), pageT: 120, tran: 15 }; }
            };
        }
        if (typeof g.performance === 'undefined') {
            var startMs = Date.now();
            var perfEntries = [];
            var lastWallMs = startMs;
            var lastVirtualMs = -1;
            var clockMs = 0;
            function perfNow() {
                var wallNow = Date.now();
                var vms = typeof g.__nirvanaVirtualMs === 'function' ? g.__nirvanaVirtualMs() : 0;
                if (lastVirtualMs < 0) {
                    lastVirtualMs = vms;
                    lastWallMs = wallNow;
                    return 0;
                }
                if (vms > lastVirtualMs) {
                    clockMs += (vms - lastVirtualMs);
                    lastVirtualMs = vms;
                    lastWallMs = wallNow;
                } else {
                    var dw = wallNow - lastWallMs;
                    if (dw > 0) {
                        clockMs += dw;
                        lastWallMs = wallNow;
                    }
                }
                return clockMs;
            }
            var navTimingEntry = {
                name: 'document',
                entryType: 'navigation',
                startTime: 0,
                duration: 42,
                initiatorType: 'navigation',
                nextHopProtocol: 'h2',
                fetchStart: 2,
                domainLookupStart: 4,
                domainLookupEnd: 8,
                connectStart: 8,
                connectEnd: 16,
                requestStart: 16,
                responseStart: 24,
                responseEnd: 32,
                domInteractive: 36,
                domContentLoadedEventStart: 38,
                domContentLoadedEventEnd: 40,
                loadEventStart: 41,
                loadEventEnd: 42,
                type: 'navigate'
            };
            g.performance = {
                timeOrigin: startMs,
                now: perfNow,
                mark: function(name) {
                    var t = perfNow();
                    var e = typeof g.PerformanceMark === 'function'
                        ? new g.PerformanceMark(String(name || ''), { startTime: t })
                        : { name: String(name || ''), entryType: 'mark', startTime: t, duration: 0 };
                    perfEntries.push(e);
                    return e;
                },
                measure: function(name) {
                    var t = perfNow();
                    var e = typeof g.PerformanceMeasure === 'function'
                        ? new g.PerformanceMeasure(String(name || ''), { startTime: t, duration: 0 })
                        : { name: String(name || ''), entryType: 'measure', startTime: t, duration: 0 };
                    perfEntries.push(e);
                    return e;
                },
                clearMarks: function(name) {
                    perfEntries = name ? perfEntries.filter(function(e) { return !(e.entryType === 'mark' && e.name === name); }) : perfEntries.filter(function(e) { return e.entryType !== 'mark'; });
                },
                clearMeasures: function(name) {
                    perfEntries = name ? perfEntries.filter(function(e) { return !(e.entryType === 'measure' && e.name === name); }) : perfEntries.filter(function(e) { return e.entryType !== 'measure'; });
                },
                getEntries: function() { return [navTimingEntry].concat(perfEntries); },
                getEntriesByType: function(t) {
                    if (t === 'navigation') return [navTimingEntry];
                    return perfEntries.filter(function(e) { return e.entryType === t; });
                },
                getEntriesByName: function(n, t) { return perfEntries.filter(function(e) { return e.name === n && (!t || e.entryType === t); }); },
                timing: {
                    navigationStart: startMs,
                    fetchStart: startMs + 2,
                    domainLookupStart: startMs + 4,
                    domainLookupEnd: startMs + 8,
                    connectStart: startMs + 8,
                    connectEnd: startMs + 16,
                    requestStart: startMs + 16,
                    responseStart: startMs + 24,
                    responseEnd: startMs + 32,
                    domLoading: startMs + 33,
                    domInteractive: startMs + 36,
                    domContentLoadedEventStart: startMs + 38,
                    domContentLoadedEventEnd: startMs + 40,
                    domComplete: startMs + 41,
                    loadEventStart: startMs + 41,
                    loadEventEnd: startMs + 42
                },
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
                var parseLen = function(m) {
                    if (!m) return null;
                    var v = parseFloat(m[1]);
                    return (m[2] === 'em' || m[2] === 'rem') ? v * 16 : v;
                };
                var minW = parseLen(query.match(/min-width\s*:\s*([0-9.]+)(px|em|rem)/i));
                var maxW = parseLen(query.match(/max-width\s*:\s*([0-9.]+)(px|em|rem)/i));
                if (minW !== null || maxW !== null) {
                    matched = true;
                    if (minW !== null && w < minW) matched = false;
                    if (maxW !== null && w > maxW) matched = false;
                } else if (/prefers-color-scheme\s*:\s*dark/i.test(query)) {
                    matched = !!g.__nirvanaPrefersDark;
                } else if (/prefers-color-scheme\s*:\s*light/i.test(query)) {
                    matched = !g.__nirvanaPrefersDark;
                } else if (/prefers-reduced-motion\s*:\s*no-preference/i.test(query)
                    || /hover\s*:\s*none/i.test(query)
                    || /pointer\s*:\s*coarse/i.test(query)
                    || /^(all|screen)$/i.test(query.trim())) {
                    matched = true;
                } else if (/orientation\s*:\s*portrait/i.test(query)) {
                    matched = h >= w;
                } else if (/orientation\s*:\s*landscape/i.test(query)) {
                    matched = w > h;
                }
                return {
                    matches: matched,
                    media: query,
                    onchange: null,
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
        // The layout box of an element: [scrollLeft, scrollTop, clientWidth, clientHeight,
        // scrollWidth, scrollHeight, clips], or null when it has none.
        var boxInfo = function(el) {
            try { return typeof g.__nirvanaElScroll === 'function' ? g.__nirvanaElScroll(el) : null; } catch (e) { return null; }
        };
        // Whether the page has been laid out, so element geometry is real.
        var laidOut = function() {
            var d = g.document && g.document.documentElement;
            var m = d ? boxInfo(d) : null;
            return !!(m && (m[2] > 0 || m[3] > 0));
        };
        if (typeof g.IntersectionObserver === 'undefined') {
            // IntersectionObserver (W3C Intersection Observer). Targets are measured after
            // layout, clipped by scrolled ancestor boxes and by the root (the viewport grown
            // by rootMargin, or a root element), and an entry is queued only when a target's
            // intersecting state or threshold band changes, plus once when it is first seen.
            var ioAll = [];
            var ZERO = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0 };
            function mkRect(l, t, r, b) {
                return { x: l, y: t, left: l, top: t, right: r, bottom: b, width: Math.max(0, r - l), height: Math.max(0, b - t) };
            }
            function parseMargin(str) {
                var parts = String(str || '0px').trim().split(/\s+/);
                var vals = [];
                for (var i = 0; i < parts.length && i < 4; i++) {
                    var m = /^(-?[\d.]+)(px|%)?$/.exec(parts[i]);
                    if (!m) throw new (g.SyntaxError || Error)("Failed to construct 'IntersectionObserver': rootMargin must be specified in pixels or percent.");
                    vals.push({ v: parseFloat(m[1]), pct: m[2] === '%' });
                }
                if (vals.length === 0) vals.push({ v: 0, pct: false });
                if (vals.length === 1) vals.push(vals[0]);
                if (vals.length === 2) vals.push(vals[0]);
                if (vals.length === 3) vals.push(vals[1]);
                return vals; // top, right, bottom, left
            }
            function marginText(m) {
                return m.map(function (x) { return x.v + (x.pct ? '%' : 'px'); }).join(' ');
            }
            function parseThresholds(t) {
                var list = Array.isArray(t) ? t.slice() : [t === undefined ? 0 : t];
                for (var i = 0; i < list.length; i++) {
                    var n = Number(list[i]);
                    if (!(n >= 0 && n <= 1)) throw new RangeError("Failed to construct 'IntersectionObserver': Threshold values must be numbers between 0 and 1");
                    list[i] = n;
                }
                list.sort(function (a, b) { return a - b; });
                return list.length ? list : [0];
            }
            function rootRect(obs) {
                var vw = g.innerWidth || 392, vh = g.innerHeight || 844;
                var r;
                if (obs.root && obs.root.nodeType === 1 && obs.root !== g.document.documentElement) {
                    var b = obs.root.getBoundingClientRect();
                    var info = boxInfo(obs.root);
                    var w = info ? info[2] : b.width, h = info ? info[3] : b.height;
                    r = mkRect(b.left, b.top, b.left + w, b.top + h);
                } else {
                    r = mkRect(0, 0, vw, vh);
                }
                var m = obs._margin;
                var px = function (x, base) { return x.pct ? x.v * base / 100 : x.v; };
                return mkRect(r.left - px(m[3], r.width), r.top - px(m[0], r.height), r.right + px(m[1], r.width), r.bottom + px(m[2], r.height));
            }
            function intersect(a, b) {
                return { l: Math.max(a.left, b.left), t: Math.max(a.top, b.top), r: Math.min(a.right, b.right), b: Math.min(a.bottom, b.bottom) };
            }
            function measure(obs, el) {
                var root = rootRect(obs);
                if (!el.isConnected || !boxInfo(el)) {
                    return { isIntersecting: false, ratio: 0, rect: ZERO, inter: ZERO, root: root };
                }
                var tr = el.getBoundingClientRect();
                var cur = { left: tr.left, top: tr.top, right: tr.right, bottom: tr.bottom };
                // Ancestor boxes that clip their overflow, up to the root.
                var doc = g.document;
                for (var p = el.parentNode; p && p.nodeType === 1 && p !== obs.root; p = p.parentNode) {
                    if (p === doc.body || p === doc.documentElement) break;
                    var info = boxInfo(p);
                    if (info && info[6]) {
                        var pb = p.getBoundingClientRect();
                        var c = intersect(cur, mkRect(pb.left, pb.top, pb.left + info[2], pb.top + info[3]));
                        cur = { left: c.l, top: c.t, right: c.r, bottom: c.b };
                        if (c.r < c.l || c.b < c.t) break;
                    }
                }
                var i = intersect(cur, root);
                var hit = i.r >= i.l && i.b >= i.t;
                var area = tr.width * tr.height;
                var ratio = !hit ? 0 : area > 0 ? Math.min(1, ((i.r - i.l) * (i.b - i.t)) / area) : 1;
                return {
                    isIntersecting: hit,
                    ratio: ratio,
                    rect: tr,
                    inter: hit ? mkRect(i.l, i.t, i.r, i.b) : ZERO,
                    root: root
                };
            }
            function band(obs, m) {
                if (!m.isIntersecting) return -1;
                var n = 0;
                for (var i = 0; i < obs.thresholds.length; i++) if (m.ratio >= obs.thresholds[i]) n = i + 1;
                return n;
            }
            function check(obs, force) {
                if (!obs._cb || !laidOut()) return;
                var entries = [];
                for (var i = 0; i < obs._targets.length; i++) {
                    var el = obs._targets[i];
                    var m = measure(obs, el);
                    var b = band(obs, m);
                    var prev = obs._state.get(el);
                    if (prev === undefined || prev !== b || force === el) {
                        obs._state.set(el, b);
                        entries.push(new g.IntersectionObserverEntry({
                            target: el,
                            isIntersecting: m.isIntersecting,
                            intersectionRatio: m.ratio,
                            boundingClientRect: m.rect,
                            intersectionRect: m.inter,
                            rootBounds: obs.root ? null : m.root,
                            time: g.performance.now()
                        }));
                    }
                }
                if (entries.length) {
                    try { obs._cb.call(obs, entries, obs); } catch (e) { if (typeof g.reportError === 'function') g.reportError(e); }
                }
            }
            g.__nirvanaNotifyObservers = function() {
                var list = ioAll.slice();
                for (var i = 0; i < list.length; i++) check(list[i]);
            };
            g.IntersectionObserverEntry = function IntersectionObserverEntry(init) {
                init = init || {};
                this.target = init.target || null;
                this.isIntersecting = !!init.isIntersecting;
                this.intersectionRatio = typeof init.intersectionRatio === 'number' ? init.intersectionRatio : 0;
                this.boundingClientRect = init.boundingClientRect || ZERO;
                this.intersectionRect = init.intersectionRect || ZERO;
                this.rootBounds = init.rootBounds === undefined ? null : init.rootBounds;
                this.time = typeof init.time === 'number' ? init.time : 0;
            };
            g.IntersectionObserverEntry.prototype = {
                constructor: g.IntersectionObserverEntry,
                intersectionRatio: 0,
                isIntersecting: false,
                boundingClientRect: null,
                intersectionRect: null,
                rootBounds: null,
                target: null,
                time: 0
            };
            g.IntersectionObserver = function IntersectionObserver(cb, opts) {
                if (typeof cb !== 'function') throw new TypeError("Failed to construct 'IntersectionObserver': The callback provided as parameter 1 is not a function.");
                opts = opts || {};
                this._cb = cb;
                this._targets = [];
                this._state = new Map();
                this._margin = parseMargin(opts.rootMargin);
                this.root = opts.root || null;
                this.rootMargin = marginText(this._margin);
                this.thresholds = Object.freeze ? Object.freeze(parseThresholds(opts.threshold)) : parseThresholds(opts.threshold);
                this.scrollMargin = '0px 0px 0px 0px';
                this.delay = 0;
                this.trackVisibility = false;
            };
            g.IntersectionObserver.prototype.observe = function(el) {
                if (!el || el.nodeType !== 1) throw new TypeError("Failed to execute 'observe' on 'IntersectionObserver': parameter 1 is not of type 'Element'.");
                if (this._targets.indexOf(el) !== -1) return;
                this._targets.push(el);
                if (ioAll.indexOf(this) === -1) ioAll.push(this);
                // The first entry for a target always comes, at the next update after layout.
                var self = this;
                g.queueMicrotask(function() { check(self); });
            };
            g.IntersectionObserver.prototype.unobserve = function(el) {
                this._targets = this._targets.filter(function(t) { return t !== el; });
                this._state.delete(el);
                if (!this._targets.length) ioAll = ioAll.filter(function (o) { return o !== this; }, this);
            };
            g.IntersectionObserver.prototype.disconnect = function() {
                this._targets = [];
                this._state = new Map();
                var self = this;
                ioAll = ioAll.filter(function (o) { return o !== self; });
            };
            g.IntersectionObserver.prototype.takeRecords = function() { return []; };
        }
        if (typeof g.ResizeObserver === 'undefined') {
            // ResizeObserver: an entry when a target's content box size differs from the last
            // one reported (and once when first observed, after layout).
            var roAll = [];
            function roMeasure(el) {
                var info = boxInfo(el);
                if (!info) return null;
                var cs = null;
                try { cs = g.getComputedStyle ? g.getComputedStyle(el) : null; } catch (e) {}
                var pad = function (k) { return cs ? parseFloat(cs.getPropertyValue(k)) || 0 : 0; };
                var w = Math.max(0, info[2] - pad('padding-left') - pad('padding-right'));
                var h = Math.max(0, info[3] - pad('padding-top') - pad('padding-bottom'));
                var r = el.getBoundingClientRect();
                return { w: w, h: h, bw: r.width, bh: r.height, pl: pad('padding-left'), pt: pad('padding-top') };
            }
            function roCheck(obs) {
                if (!obs._cb || !laidOut()) return;
                var entries = [];
                for (var i = 0; i < obs._targets.length; i++) {
                    var el = obs._targets[i];
                    var m = roMeasure(el) || { w: 0, h: 0, bw: 0, bh: 0, pl: 0, pt: 0 };
                    var prev = obs._sizes.get(el);
                    if (prev && prev.w === m.w && prev.h === m.h) continue;
                    obs._sizes.set(el, m);
                    var content = [{ inlineSize: m.w, blockSize: m.h }];
                    var border = [{ inlineSize: m.bw, blockSize: m.bh }];
                    entries.push({
                        target: el,
                        contentRect: { x: m.pl, y: m.pt, top: m.pt, left: m.pl, right: m.pl + m.w, bottom: m.pt + m.h, width: m.w, height: m.h },
                        contentBoxSize: content,
                        borderBoxSize: border,
                        devicePixelContentBoxSize: content
                    });
                }
                if (entries.length) {
                    try { obs._cb.call(obs, entries, obs); } catch (e) { if (typeof g.reportError === 'function') g.reportError(e); }
                }
            }
            var origNotify = g.__nirvanaNotifyObservers;
            g.__nirvanaNotifyObservers = function() {
                if (typeof origNotify === 'function') origNotify();
                var list = roAll.slice();
                for (var i = 0; i < list.length; i++) roCheck(list[i]);
            };
            g.ResizeObserver = function ResizeObserver(cb) {
                if (typeof cb !== 'function') throw new TypeError("Failed to construct 'ResizeObserver': The callback provided as parameter 1 is not a function.");
                this._cb = cb;
                this._targets = [];
                this._sizes = new Map();
            };
            g.ResizeObserver.prototype.observe = function(el) {
                if (!el || el.nodeType !== 1) throw new TypeError("Failed to execute 'observe' on 'ResizeObserver': parameter 1 is not of type 'Element'.");
                if (this._targets.indexOf(el) !== -1) return;
                this._targets.push(el);
                if (roAll.indexOf(this) === -1) roAll.push(this);
                var self = this;
                g.queueMicrotask(function() { roCheck(self); });
            };
            g.ResizeObserver.prototype.unobserve = function(el) {
                this._targets = this._targets.filter(function(t) { return t !== el; });
                this._sizes.delete(el);
            };
            g.ResizeObserver.prototype.disconnect = function() {
                this._targets = [];
                this._sizes = new Map();
                var self = this;
                roAll = roAll.filter(function (o) { return o !== self; });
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
                    var normalized = opts || { childList: true, attributes: true };
                    var replaced = false;
                    for (var i = 0; i < this._entries.length; i++) {
                        if (this._entries[i].target === target) {
                            this._entries[i].opts = normalized;
                            replaced = true;
                            break;
                        }
                    }
                    if (!replaced) this._entries.push({ target: target, opts: normalized });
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
            var ceObserved = Object.create(null);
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
                } catch (err) {
                    // Spec: a failed upgrade reports the exception and the element gets no
                    // callbacks (they would only trip over fields the constructor never set).
                    if (g.console) console.error('customElements: constructing <' + String(el.tagName || '').toLowerCase() + '> failed:', (err && err.stack) ? err.stack : String(err));
                    try {
                        if (ctor.prototype && Object.getPrototypeOf(el) !== ctor.prototype) {
                            Object.setPrototypeOf(el, ctor.prototype);
                        }
                    } catch (_2) {}
                    return;
                }
                var tag = el.tagName ? String(el.tagName).toLowerCase() : '';
                var obs = ceObserved[tag];
                if (obs && obs.length && typeof el.attributeChangedCallback === 'function') {
                    for (var i = 0; i < obs.length; i++) {
                        var v = el.getAttribute(obs[i]);
                        if (v !== null) {
                            try { el.attributeChangedCallback(obs[i], null, v); } catch (_) {}
                        }
                    }
                }
                try {
                    if (typeof el.connectedCallback === 'function' && el.isConnected !== false && !el.__ceConnected) {
                        el.__ceConnected = true;
                        el.connectedCallback();
                    }
                } catch (e) {
                    if (g.console) console.error('customElements connectedCallback:', String(e));
                }
            }
            g.__nirvanaUpgradeCustomElement = function(el) {
                if (!el || !el.tagName || g.__nirvanaSkipUpgrade) return;
                var ctor = ceMap[String(el.tagName).toLowerCase()];
                if (ctor) upgradeElement(el, ctor);
            };
            g.__nirvanaConnectCustomElement = function(el) {
                if (!el || !el.tagName) return;
                var ctor = ceMap[String(el.tagName).toLowerCase()];
                if (!ctor) return;
                if (!ceUpgraded.has(el)) {
                    upgradeElement(el, ctor);
                } else if (typeof el.connectedCallback === 'function' && !el.__ceConnected) {
                    el.__ceConnected = true;
                    try { el.connectedCallback(); } catch (e) { if (g.console) console.error('customElements connectedCallback:', String(e)); }
                }
            };
            g.__nirvanaDisconnectCustomElement = function(el) {
                if (!el || !el.__ceConnected) return;
                el.__ceConnected = false;
                if (typeof el.disconnectedCallback === 'function') {
                    try { el.disconnectedCallback(); } catch (e) { if (g.console) console.error('customElements disconnectedCallback:', String(e)); }
                }
            };
            g.__nirvanaAttrChanged = function(el, name, oldVal, newVal) {
                if (!el || !el.tagName || oldVal === newVal) return;
                var obs = ceObserved[String(el.tagName).toLowerCase()];
                var attr = String(name).toLowerCase();
                if (obs && obs.indexOf(attr) >= 0 && typeof el.attributeChangedCallback === 'function') {
                    try { el.attributeChangedCallback(attr, oldVal, newVal); } catch (e) { if (g.console) console.error('customElements attributeChangedCallback:', String(e)); }
                }
            };
            g.customElements = {
                define: function(name, ctor) {
                    var key = String(name).toLowerCase();
                    ceMap[key] = ctor;
                    if (ctor) {
                        try { ctor.__ceTag = key; } catch (_) {}
                        try {
                            var obs = ctor.observedAttributes;
                            if (Array.isArray(obs)) ceObserved[key] = obs.map(function(x) { return String(x).toLowerCase(); });
                        } catch (_) {}
                    }
                    if (typeof g.__nirvanaDefineCustomElement === 'function') {
                        g.__nirvanaDefineCustomElement(key);
                    }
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
            // TextDecoder over the native decoder (text_codec.rs): the encoding it names is the
            // one it decodes, `fatal` throws on bad input, `ignoreBOM` keeps a BOM, and
            // `{stream: true}` carries a character split across chunks.
            var encName = g.__nirvanaEncodingName, textDecode = g.__nirvanaTextDecode;
            g.TextDecoder = function TextDecoder(label, options) {
                if (!(this instanceof TextDecoder)) throw new TypeError("Failed to construct 'TextDecoder': Please use the 'new' operator.");
                var name = encName(label === undefined ? 'utf-8' : String(label));
                if (name === null) throw new RangeError("Failed to construct 'TextDecoder': The encoding label provided ('" + label + "') is invalid.");
                options = options || {};
                Object.defineProperty(this, 'encoding', { value: name, enumerable: true });
                Object.defineProperty(this, 'fatal', { value: !!options.fatal, enumerable: true });
                Object.defineProperty(this, 'ignoreBOM', { value: !!options.ignoreBOM, enumerable: true });
                this._pending = null; this._started = false;
            };
            g.TextDecoder.prototype.decode = function (input, options) {
                var stream = !!(options && options.stream);
                var bytes;
                if (input === undefined || input === null) bytes = new Uint8Array(0);
                else if (input instanceof ArrayBuffer || (typeof SharedArrayBuffer !== 'undefined' && input instanceof SharedArrayBuffer)) bytes = new Uint8Array(input);
                else if (ArrayBuffer.isView(input)) bytes = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
                else throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
                if (this._pending && this._pending.length) {
                    var joined = new Uint8Array(this._pending.length + bytes.length);
                    joined.set(this._pending); joined.set(bytes, this._pending.length);
                    bytes = joined;
                }
                // A BOM is dropped once, at the start of the stream.
                var r = textDecode(this.encoding, bytes, stream, !this.ignoreBOM && !this._started);
                if (this.fatal && r[2]) { this._pending = null; this._started = false; throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid."); }
                var keep = r[1];
                this._pending = keep ? bytes.slice(bytes.length - keep) : null;
                if (bytes.length - keep > 0) this._started = true;
                if (!stream) { this._pending = null; this._started = false; }
                return r[0];
            };
        }
        if (typeof g.crypto === 'undefined') {
            var subtleNotSupported = function() {
                return Promise.reject(new Error('NotSupportedError'));
            };
            var cryptoFill = g.__nirvanaCryptoFill;
            g.crypto = {
                getRandomValues: function(arr) {
                    if (!arr || !ArrayBuffer.isView(arr) || arr instanceof DataView || arr instanceof Float32Array || arr instanceof Float64Array) {
                        throw new TypeError("Failed to execute 'getRandomValues' on 'Crypto': parameter 1 is not an integer TypedArray.");
                    }
                    if (arr.byteLength > 65536) {
                        throw new DOMException("The ArrayBufferView's byte length (" + arr.byteLength + ") exceeds the number of bytes of entropy available via this API (65536).", 'QuotaExceededError');
                    }
                    if (arr.byteLength > 0 && typeof cryptoFill === 'function') {
                        var randBuf = cryptoFill(arr.byteLength);
                        var src = new Uint8Array(randBuf);
                        var dst = new Uint8Array(arr.buffer, arr.byteOffset, arr.byteLength);
                        dst.set(src);
                    }
                    return arr;
                },
                randomUUID: function() {
                    var b = new Uint8Array(16);
                    g.crypto.getRandomValues(b);
                    b[6] = (b[6] & 0x0f) | 0x40;
                    b[8] = (b[8] & 0x3f) | 0x80;
                    var hex = '';
                    for (var i = 0; i < 16; i++) {
                        if (i === 4 || i === 6 || i === 8 || i === 10) hex += '-';
                        hex += ('0' + b[i].toString(16)).slice(-2);
                    }
                    return hex;
                },
                subtle: {
                    digest: subtleNotSupported,
                    importKey: subtleNotSupported,
                    exportKey: subtleNotSupported,
                    sign: subtleNotSupported,
                    verify: subtleNotSupported,
                    encrypt: subtleNotSupported,
                    decrypt: subtleNotSupported,
                    deriveBits: subtleNotSupported,
                    deriveKey: subtleNotSupported,
                    generateKey: subtleNotSupported
                }
            };
        }
        // The layout viewport, live from the engine (it changes on rotation and resize).
        var viewportSize = function(i) {
            try { if (typeof g.__nirvanaViewport === 'function') return Math.round(g.__nirvanaViewport()[i]); } catch (e) {}
            return i ? 844 : 392;
        };
        [['innerWidth', 0], ['innerHeight', 1], ['outerWidth', 0], ['outerHeight', 1]].forEach(function(p) {
            try {
                Object.defineProperty(g, p[0], { get: function() { return viewportSize(p[1]); }, set: function() {}, configurable: true, enumerable: true });
            } catch (e) { if (typeof g[p[0]] === 'undefined') g[p[0]] = p[1] ? 844 : 392; }
        });
        if (typeof g.devicePixelRatio === 'undefined') g.devicePixelRatio = 2.75;
        if (typeof g.screen === 'undefined') {
            g.screen = {
                availLeft: 0, availTop: 0, colorDepth: 24, pixelDepth: 24,
                orientation: { angle: 0, addEventListener: function() {}, removeEventListener: function() {} }
            };
            ['width', 'availWidth', 'height', 'availHeight'].forEach(function(k, i) {
                Object.defineProperty(g.screen, k, { get: function() { return viewportSize(i < 2 ? 0 : 1); }, enumerable: true, configurable: true });
            });
            Object.defineProperty(g.screen.orientation, 'type', {
                get: function() { return viewportSize(0) > viewportSize(1) ? 'landscape-primary' : 'portrait-primary'; },
                enumerable: true, configurable: true
            });
        }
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
            // application/x-www-form-urlencoded parsing: '+' is a space, and a '%' that
            // doesn't start a valid UTF-8 escape stays as it is instead of throwing.
            var urlFormDecode = function (str) {
                str = str.replace(/\+/g, ' ');
                try { return decodeURIComponent(str); } catch (e) {
                    return str.replace(/(?:%[0-9A-Fa-f]{2})+/g, function (run) {
                        try { return decodeURIComponent(run); } catch (e2) { return run; }
                    });
                }
            };
            g.URLSearchParams = function URLSearchParams(init) {
                this._entries = [];
                if (init instanceof g.URLSearchParams) {
                    for (var j = 0; j < init._entries.length; j++) this._entries.push([init._entries[j][0], init._entries[j][1]]);
                } else if (init && (typeof init === 'object' || typeof init === 'function') && typeof Symbol === 'function' && typeof init[Symbol.iterator] === 'function') {
                    // A sequence of [name, value] pairs: an array, a FormData, a Map, a
                    // URLSearchParams from another realm... (URL Standard: each pair has 2 items).
                    var it = init[Symbol.iterator](), step;
                    while (!(step = it.next()).done) {
                        var pair = Array.prototype.slice.call(step.value);
                        if (pair.length !== 2) throw new TypeError("Failed to construct 'URLSearchParams': The provided value cannot be converted to a sequence.");
                        this._entries.push([String(pair[0]), String(pair[1])]);
                    }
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
                            var k = eq >= 0 ? urlFormDecode(parts[i].slice(0, eq)) : urlFormDecode(parts[i]);
                            var v = eq >= 0 ? urlFormDecode(parts[i].slice(eq + 1)) : '';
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
                // application/x-www-form-urlencoded serializer (URL Standard §5.2): spaces
                // become '+', and !'()~ are percent-encoded too (encodeURIComponent keeps them).
                var formEncode = function(s) {
                    return encodeURIComponent(s)
                        .replace(/[!'()~]/g, function(c) { return '%' + c.charCodeAt(0).toString(16).toUpperCase(); })
                        .replace(/%20/g, '+');
                };
                this.toString = function() {
                    return this._entries.map(function(e) { return formEncode(e[0]) + '=' + formEncode(e[1]); }).join('&');
                };
            };
        }
        if (typeof g.URL === 'undefined') {
            function normalizeUrlPath(path) {
                if (!path) return '/';
                var segs = String(path).split('/');
                var out = [];
                for (var i = 0; i < segs.length; i++) {
                    var s = segs[i];
                    if (s === '.' || (s === '' && i > 0 && i < segs.length - 1)) continue;
                    if (s === '..') { if (out.length > 1) out.pop(); }
                    else out.push(s);
                }
                var res = out.join('/');
                return res[0] === '/' ? res : '/' + res;
            }
            function parseUrlInto(self, raw) {
                var m = raw.match(/^([a-zA-Z][a-zA-Z0-9+.-]*:)\/\/([^\/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/);
                if (m) {
                    self._proto = m[1].toLowerCase();
                    self._host = m[2];
                    self._hasSlashes = true;
                    self._path = normalizeUrlPath((m[3] || '/').replace(/ /g, '%20'));
                    self._search = m[4] && m[4] !== '?' ? m[4] : '';
                    self._hash = m[5] && m[5] !== '#' ? m[5] : '';
                } else {
                    var mo = raw.match(/^([a-zA-Z][a-zA-Z0-9+.-]*:)([^?#]*)(\?[^#]*)?(#.*)?$/);
                    if (!mo) throw new TypeError('Invalid URL: ' + raw);
                    self._proto = mo[1].toLowerCase();
                    self._host = '';
                    self._hasSlashes = false;
                    self._path = mo[2] || '';
                    self._search = mo[3] && mo[3] !== '?' ? mo[3] : '';
                    self._hash = mo[4] && mo[4] !== '#' ? mo[4] : '';
                }
                self._params = null;
            }
            g.URL = function URL(input, base) {
                var raw = String(input === undefined ? '' : input);
                if (base !== undefined) {
                    var b = base instanceof g.URL ? base : new g.URL(base);
                    if (!/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(raw)) {
                        if (raw === '') {
                            raw = b.href;
                        } else if (raw.startsWith('//')) {
                            raw = b._proto + raw;
                        } else if (raw.startsWith('/')) {
                            raw = b._proto + (b._hasSlashes ? '//' + b._host : '') + raw;
                        } else if (raw.startsWith('?')) {
                            raw = b._proto + (b._hasSlashes ? '//' + b._host : '') + b._path + raw;
                        } else if (raw.startsWith('#')) {
                            raw = b._proto + (b._hasSlashes ? '//' + b._host : '') + b._path + b._search + raw;
                        } else {
                            var dir = b._path.replace(/[^\/]*$/, '');
                            raw = b._proto + (b._hasSlashes ? '//' + b._host : '') + dir + raw;
                        }
                    }
                }
                parseUrlInto(this, raw);
            };
            var UP = g.URL.prototype;
            Object.defineProperty(UP, 'href', {
                // The query is kept as written ("?a" stays "?a"); only a change through
                // searchParams re-serializes it (URL Standard §6.2 "update steps").
                get: function() {
                    return this._proto + (this._hasSlashes ? '//' + this._host : '') + this._path + this._search + this._hash;
                },
                set: function(v) { parseUrlInto(this, String(v)); },
                configurable: true, enumerable: true
            });
            Object.defineProperty(UP, 'protocol', {
                get: function() { return this._proto; },
                set: function(v) { var p = String(v).replace(/:$/, '').toLowerCase(); if (/^[a-z][a-z0-9+.-]*$/.test(p)) this._proto = p + ':'; },
                configurable: true, enumerable: true
            });
            Object.defineProperty(UP, 'host', {
                get: function() { return this._host; },
                set: function(v) { this._host = String(v); },
                configurable: true, enumerable: true
            });
            Object.defineProperty(UP, 'hostname', {
                get: function() { return this._host.split(':')[0] || ''; },
                set: function(v) { var p = this.port; this._host = String(v).split(':')[0] + (p ? ':' + p : ''); },
                configurable: true, enumerable: true
            });
            Object.defineProperty(UP, 'port', {
                get: function() { var i = this._host.indexOf(':'); return i >= 0 ? this._host.slice(i + 1) : ''; },
                set: function(v) { var h = this.hostname; var p = String(v).replace(/\D/g, ''); this._host = p ? (h + ':' + p) : h; },
                configurable: true, enumerable: true
            });
            Object.defineProperty(UP, 'origin', {
                get: function() { return this._hasSlashes && this._host ? (this._proto + '//' + this._host) : 'null'; },
                configurable: true, enumerable: true
            });
            Object.defineProperty(UP, 'pathname', {
                get: function() { return this._path; },
                set: function(v) {
                    var s = String(v).replace(/ /g, '%20');
                    this._path = this._hasSlashes ? normalizeUrlPath(s[0] === '/' ? s : '/' + s) : s;
                },
                configurable: true, enumerable: true
            });
            Object.defineProperty(UP, 'search', {
                get: function() { return this._search; },
                set: function(v) {
                    var s = String(v);
                    this._search = s && s !== '?' ? (s[0] === '?' ? s : '?' + s) : '';
                    this._params = null;
                },
                configurable: true, enumerable: true
            });
            Object.defineProperty(UP, 'hash', {
                get: function() { return this._hash; },
                set: function(v) { var s = String(v); this._hash = s && s !== '#' ? (s[0] === '#' ? s : '#' + s) : ''; },
                configurable: true, enumerable: true
            });
            Object.defineProperty(UP, 'searchParams', {
                get: function() {
                    if (this._params && this._paramsFor === this._search) return this._params;
                    var url = this, params = new g.URLSearchParams(this._search);
                    // Changing the params writes the query back to the URL.
                    ['append', 'delete', 'set', 'sort'].forEach(function(m) {
                        var orig = params[m];
                        if (typeof orig !== 'function') return;
                        params[m] = function() {
                            var r = orig.apply(this, arguments);
                            var q = params.toString();
                            url._search = q ? '?' + q : '';
                            url._paramsFor = url._search;
                            return r;
                        };
                    });
                    this._params = params;
                    this._paramsFor = this._search;
                    return params;
                },
                configurable: true, enumerable: true
            });
            UP.toString = function() { return this.href; };
            UP.toJSON = function() { return this.href; };
            g.URL.canParse = function(input, base) {
                try { new g.URL(input, base); return true; } catch (_) { return false; }
            };
            if (typeof g.Blob !== 'function') {
                // Blobs hold bytes: binary parts keep every byte, strings are UTF-8.
                var blobPart = function(p) {
                    if (p instanceof ArrayBuffer) return new Uint8Array(p.slice(0));
                    if (ArrayBuffer.isView(p)) return new Uint8Array(p.buffer.slice(p.byteOffset, p.byteOffset + p.byteLength));
                    if (p && p._u8) return p._u8;
                    return new TextEncoder().encode(String(p));
                };
                g.Blob = class Blob {
                    constructor(parts, opts) {
                        var chunks = Array.from(parts || [], blobPart), n = 0;
                        chunks.forEach(function(c) { n += c.length; });
                        var u8 = new Uint8Array(n), at = 0;
                        chunks.forEach(function(c) { u8.set(c, at); at += c.length; });
                        Object.defineProperty(this, '_u8', { value: u8, enumerable: false });
                        this.type = String((opts && opts.type) || '').toLowerCase();
                        this.size = u8.length;
                    }
                    get _text() { return new TextDecoder().decode(this._u8); }
                    text() { return Promise.resolve(this._text); }
                    arrayBuffer() { return Promise.resolve(this._u8.slice().buffer); }
                    bytes() { return Promise.resolve(this._u8.slice()); }
                    slice(a, b, t) {
                        var n = this.size;
                        a = a === undefined ? 0 : (a < 0 ? Math.max(n + a, 0) : Math.min(a, n));
                        b = b === undefined ? n : (b < 0 ? Math.max(n + b, 0) : Math.min(b, n));
                        return new g.Blob([this._u8.subarray(a, Math.max(a, b))], { type: t === undefined ? '' : t });
                    }
                    stream() {
                        var u8 = this._u8;
                        if (typeof g.ReadableStream !== 'function') return null;
                        return new g.ReadableStream({ start: function(c) { c.enqueue(u8.slice()); c.close(); } });
                    }
                    get [Symbol.toStringTag]() { return 'Blob'; }
                };
            }
            if (typeof g.File !== 'function') {
                g.File = class File extends g.Blob {
                    constructor(parts, name, opts) {
                        super(parts, opts);
                        this.name = String(name);
                        this.lastModified = (opts && opts.lastModified != null) ? Number(opts.lastModified) : Date.now();
                    }
                    get [Symbol.toStringTag]() { return 'File'; }
                };
            }
            if (typeof g.FormData === 'undefined') {
              g.FormData = class FormData {
                constructor(form, submitter) {
                  this._e = [];
                  // The DOM layer builds the real entry list (HTML "constructing the entry
                  // list": disabled controls, selects, submitters, custom elements).
                  if (form && typeof g.__nirvanaFormEntries === 'function') {
                    this._e = g.__nirvanaFormEntries(form, submitter || null);
                  } else if (form && form.querySelectorAll) {
                    var els = form.querySelectorAll('input[name],select[name],textarea[name]');
                    for (var i = 0; i < els.length; i++) {
                      var el = els[i], t = String(el.type || '').toLowerCase();
                      if ((t === 'checkbox' || t === 'radio') && !el.checked) continue;
                      this._e.push([el.getAttribute('name'), el.value || '']);
                    }
                  }
                }
                append(k, v, filename) {
                  if (v instanceof g.Blob) {
                    // A Blob is stored as a File named `filename`, `blob` by default.
                    var name = filename !== undefined ? String(filename) : (v.name !== undefined ? v.name : 'blob');
                    if (v.name !== name && typeof g.File === 'function') {
                      try { v = new g.File([v], name, { type: v.type }); } catch (_) {}
                    }
                  } else {
                    v = String(v);
                  }
                  this._e.push([String(k), v]);
                }
                set(k, v, filename) { this.delete(k); this.append(k, v, filename); }
                get(k) { for (var i = 0; i < this._e.length; i++) if (this._e[i][0] === k) return this._e[i][1]; return null; }
                getAll(k) { return this._e.filter(function (e) { return e[0] === k; }).map(function (e) { return e[1]; }); }
                has(k) { return this.get(k) !== null; }
                delete(k) { this._e = this._e.filter(function (e) { return e[0] !== k; }); }
                forEach(fn, t) { var s = this; this._e.forEach(function (e) { fn.call(t, e[1], e[0], s); }); }
                entries() { return this._e.slice()[Symbol.iterator](); }
                keys() { return this._e.map(function (e) { return e[0]; })[Symbol.iterator](); }
                values() { return this._e.map(function (e) { return e[1]; })[Symbol.iterator](); }
                [Symbol.iterator]() { return this.entries(); }
              };
            }
            var _blobStore = Object.create(null);
            var _blobSeq = 0;
            g.__nirvanaBlobFor = function(url) { return Object.prototype.hasOwnProperty.call(_blobStore, url) ? _blobStore[url] : null; };
            g.URL.createObjectURL = function(blob) {
                var url = 'blob:nirvana/' + (++_blobSeq) + '-' + Math.random().toString(36).slice(2);
                var text = (blob && typeof blob._text === 'string') ? blob._text : String(blob || '');
                _blobStore[url] = text;
                if (typeof g.__nirvanaBlobReg === 'function') g.__nirvanaBlobReg(url, text);
                return url;
            };
            g.URL.revokeObjectURL = function(url) {
                var key = String(url || '');
                delete _blobStore[key];
                if (typeof g.__nirvanaBlobReg === 'function') g.__nirvanaBlobReg(key, null);
            };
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
