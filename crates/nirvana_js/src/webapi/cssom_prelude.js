// CSS Object Model (https://drafts.csswg.org/cssom/) on the natives of webapi/cssom.rs:
// CSSStyleSheet, StyleSheetList, CSSRuleList, the CSSRule interfaces, rule
// CSSStyleDeclarations and MediaList. Rules keep their CSS in Rust's encoded form
// (declaration blocks, canonical selectors and media queries); this file builds the
// objects, keeps parent links and lists live, and serializes rules for `cssText`.
//
// A sheet's rules start from the source text. Once script changes a rule, the sheet's
// text for the style engine is rebuilt from its rules (untouched rules keep their
// source text, so properties this file does not know survive) and handed to the
// engine with `__nirvanaSetSheetText`.
(function () {
  'use strict';
  var g = globalThis;
  var N = {
    sheet: g.__cssomSheet, rule: g.__cssomRule, check: g.__cssomCheckInsert, decl: g.__cssomDecl,
    selector: g.__cssomSelector, page: g.__cssomPageSelector, key: g.__cssomKeyText, media: g.__cssomMedia,
    ident: g.__cssomIdent, str: g.__cssomString, url: g.__cssomUrl, kfname: g.__cssomKeyframesName,
    idl: g.__cssomIdlNames, order: g.__cssomComputedOrder, info: g.__cssomPropInfo,
    supports: g.__cssomSupports, absolutize: g.__cssomAbsolutize
  };
  ['__cssomSheet', '__cssomRule', '__cssomCheckInsert', '__cssomDecl', '__cssomSelector', '__cssomPageSelector',
    '__cssomKeyText', '__cssomMedia', '__cssomIdent', '__cssomString', '__cssomUrl', '__cssomKeyframesName',
    '__cssomIdlNames', '__cssomComputedOrder', '__cssomPropInfo', '__cssomSupports', '__cssomAbsolutize'].forEach(function (k) { try { delete g[k]; } catch (_) {} });
  if (typeof N.sheet !== 'function') return;

  // CSS.supports() (CSS Conditional 3 §8.1), on the same grammar as `@supports`.
  if (typeof N.supports === 'function') {
    if (typeof g.CSS !== 'object' || !g.CSS) g.CSS = {};
    Object.defineProperty(g.CSS, 'supports', {
      value: function supports(a, b) {
        if (arguments.length === 0) throw new TypeError("Failed to execute 'supports' on 'CSS': 1 argument required, but only 0 present.");
        if (arguments.length === 1) return N.supports(String(a), '', false);
        return N.supports(String(a), String(b), true);
      },
      writable: true, configurable: true, enumerable: true
    });
  }

  var priv = new WeakMap();
  function P(o) {
    var p = priv.get(o);
    if (!p) throw new TypeError('Illegal invocation');
    return p;
  }
  function domErr(name, msg) {
    if (typeof g.DOMException === 'function') return new g.DOMException(msg || name, name);
    var e = new Error(msg || name); e.name = name; return e;
  }
  function str(v) { return typeof v === 'string' ? v : String(v); }
  function u32(v) { return v === undefined ? 0 : (Number(v) >>> 0); }
  function hidden(o, k, v) { Object.defineProperty(o, k, { value: v, writable: true, configurable: true, enumerable: false }); }
  function method(proto, name, fn) { hidden(proto, name, fn); }
  function accessor(proto, name, get, set) {
    Object.defineProperty(proto, name, { get: get, set: set || undefined, enumerable: true, configurable: true });
  }

  // ---- interface objects -------------------------------------------------------------
  function iface(name, parent) {
    var F = function () { throw new TypeError('Illegal constructor'); };
    try { Object.defineProperty(F, 'name', { value: name }); } catch (_) {}
    if (parent) {
      F.prototype = Object.create(parent.prototype);
      try { Object.setPrototypeOf(F, parent); } catch (_) {}
    }
    hidden(F.prototype, 'constructor', F);
    try { Object.defineProperty(F.prototype, Symbol.toStringTag, { value: name, configurable: true }); } catch (_) {}
    g[name] = F;
    return F;
  }
  function make(F) { return Object.create(F.prototype); }

  // ---- live index properties ----------------------------------------------------------
  // Lists expose `list[i]`; they are kept as own properties and refreshed whenever the
  // list changes.
  function syncIndices(obj, len, at) {
    var old = obj.__n | 0;
    for (var i = 0; i < len; i++) {
      (function (k) {
        Object.defineProperty(obj, k, { get: function () { return at(k); }, enumerable: true, configurable: true });
      })(i);
    }
    for (var j = len; j < old; j++) delete obj[j];
    hidden(obj, '__n', len);
  }

  // ---- MediaList ----------------------------------------------------------------------
  var MediaList = iface('MediaList');
  function makeMedia(queries, onChange) {
    var m = make(MediaList);
    priv.set(m, { q: queries || [], changed: onChange || null });
    syncIndices(m, (queries || []).length, function (k) { return P(m).q[k]; });
    return m;
  }
  function mediaSet(m, q) {
    var p = P(m);
    p.q = q;
    syncIndices(m, q.length, function (k) { return P(m).q[k]; });
    if (p.changed) p.changed();
  }
  function mediaText(q) { return q.join(', '); }
  accessor(MediaList.prototype, 'mediaText', function () { return mediaText(P(this).q); },
    function (v) { mediaSet(this, N.media('parse', [], v === null ? '' : str(v))); });
  accessor(MediaList.prototype, 'length', function () { return P(this).q.length; });
  method(MediaList.prototype, 'item', function (i) { var q = P(this).q; i = u32(i); return i < q.length ? q[i] : null; });
  method(MediaList.prototype, 'appendMedium', function (medium) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'appendMedium' on 'MediaList': 1 argument required.");
    var p = P(this);
    var q = N.media('append', p.q, str(medium));
    if (q.length !== p.q.length || q.join('\u0000') !== p.q.join('\u0000')) mediaSet(this, q);
  });
  method(MediaList.prototype, 'deleteMedium', function (medium) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'deleteMedium' on 'MediaList': 1 argument required.");
    var q = N.media('delete', P(this).q, str(medium));
    if (q === null) throw domErr('NotFoundError', "Failed to execute 'deleteMedium' on 'MediaList': The medium to delete is not in the list.");
    mediaSet(this, q);
  });
  method(MediaList.prototype, 'toString', function () { return mediaText(P(this).q); });
  try { MediaList.prototype[Symbol.iterator] = Array.prototype[Symbol.iterator]; hidden(MediaList.prototype, Symbol.iterator, Array.prototype[Symbol.iterator]); } catch (_) {}

  // ---- CSSStyleDeclaration ------------------------------------------------------------
  var CSSStyleDeclaration = iface('CSSStyleDeclaration');
  // owner: { state, changed(), rule }
  function makeDecl(state, rule) {
    ensureIdl();
    var d = make(CSSStyleDeclaration);
    priv.set(d, { state: state || '', rule: rule || null, n: 0 });
    declIndices(d);
    return d;
  }
  function declCall(d, op, a, b, c) {
    var p = P(d);
    var r = N.decl(p.state, op, a === undefined ? '' : a, b === undefined ? '' : b, c === undefined ? '' : c);
    return r;
  }
  function declCommit(d, r) {
    var p = P(d);
    if (r[0] !== p.state) {
      p.state = r[0];
      declIndices(d);
      if (p.rule) ruleChanged(p.rule);
    }
  }
  function declIndices(d) {
    var n = N.decl(P(d).state, 'len', '', '', '')[1];
    syncIndices(d, n, function (k) { return N.decl(P(d).state, 'item', String(k), '', '')[1]; });
  }
  function isCustom(name) { return name.length > 2 && name.charCodeAt(0) === 45 && name.charCodeAt(1) === 45; }
  function propName(p) { p = str(p); return isCustom(p) ? p : p.toLowerCase(); }
  var DP = CSSStyleDeclaration.prototype;
  // A computed style declaration (getComputedStyle) keeps { c: true, el, pseudo, ok } in
  // place of a declaration state: it reads through the style engine and is read-only.
  function CS(o) { var p = P(o); return p.c ? p : null; }
  function readOnly(what) {
    return domErr('NoModificationAllowedError',
      "Failed to execute '" + what + "' on 'CSSStyleDeclaration': These styles are computed, and therefore read-only.");
  }
  accessor(DP, 'cssText', function () {
    if (CS(this)) return '';
    return N.decl(P(this).state, 'text', '', '', '')[1];
  }, function (v) {
    if (CS(this)) throw readOnly('cssText');
    declCommit(this, declCall(this, 'settext', v === null ? '' : str(v)));
  });
  accessor(DP, 'length', function () {
    var c = CS(this);
    if (c) return c.ok ? computedOrder().length : 0;
    return N.decl(P(this).state, 'len', '', '', '')[1];
  });
  accessor(DP, 'parentRule', function () { var p = P(this); return p.c ? null : p.rule; });
  method(DP, 'item', function (i) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'item' on 'CSSStyleDeclaration': 1 argument required.");
    var c = CS(this);
    if (c) { var o = c.ok ? computedOrder() : []; i = u32(i); return i < o.length ? o[i] : ''; }
    return N.decl(P(this).state, 'item', String(u32(i)), '', '')[1];
  });
  method(DP, 'getPropertyValue', function (p) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'getPropertyValue' on 'CSSStyleDeclaration': 1 argument required.");
    var c = CS(this);
    if (c) return computedValue(c, propName(p));
    return N.decl(P(this).state, 'get', propName(p), '', '')[1];
  });
  method(DP, 'getPropertyPriority', function (p) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'getPropertyPriority' on 'CSSStyleDeclaration': 1 argument required.");
    if (CS(this)) return '';
    return N.decl(P(this).state, 'prio', propName(p), '', '')[1];
  });
  method(DP, 'setProperty', function (p, value, priority) {
    if (arguments.length < 2) throw new TypeError("Failed to execute 'setProperty' on 'CSSStyleDeclaration': 2 arguments required.");
    if (CS(this)) throw readOnly('setProperty');
    var v = value === null ? '' : str(value);
    var pr = priority === undefined || priority === null ? '' : str(priority).toLowerCase();
    declCommit(this, declCall(this, 'set', propName(p), v, pr));
  });
  method(DP, 'removeProperty', function (p) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'removeProperty' on 'CSSStyleDeclaration': 1 argument required.");
    if (CS(this)) throw readOnly('removeProperty');
    var r = declCall(this, 'remove', propName(p));
    declCommit(this, r);
    return r[1];
  });
  // One attribute per property: `style.backgroundColor`, `style['background-color']`,
  // `style.webkitTransform`, `style.cssFloat`. About 1,200 accessors, which take a few
  // milliseconds to define, so they are defined when the first declaration is made
  // (`makeDecl`, `getComputedStyle`) rather than for every page.
  var idlReady = false;
  function ensureIdl() {
    if (idlReady) return;
    idlReady = true;
    var names = N.idl();
    for (var i = 0; i < names.length; i++) {
      (function (attr, prop) {
        if (attr in DP) return;
        Object.defineProperty(DP, attr, {
          get: function () {
            var c = CS(this);
            if (c) return computedValue(c, prop);
            return N.decl(P(this).state, 'get', prop, '', '')[1];
          },
          set: function (v) {
            if (CS(this)) throw readOnly('setProperty');
            declCommit(this, declCall(this, 'set', prop, v === null ? '' : str(v), ''));
          },
          enumerable: true, configurable: true
        });
      })(names[i][0], names[i][1]);
    }
  }

  // ---- getComputedStyle ---------------------------------------------------------------
  var orderCache = null;
  function computedOrder() {
    if (!orderCache) orderCache = typeof N.order === 'function' ? N.order() : [];
    return orderCache;
  }
  var infoCache = new Map();
  // [canonical name, initial value, inherited, longhands] or null for unknown names.
  function propInfo(name) {
    if (infoCache.has(name)) return infoCache.get(name);
    var r = typeof N.info === 'function' ? N.info(name) : null;
    infoCache.set(name, r || null);
    return r || null;
  }
  function engineValue(c, name) {
    if (typeof g.__nirvanaComputedStyleProp !== 'function') return '';
    var v;
    try { v = c.pseudo ? g.__nirvanaComputedStyleProp(c.el, name, c.pseudo) : g.__nirvanaComputedStyleProp(c.el, name); } catch (_) { v = null; }
    return v === undefined || v === null ? '' : String(v);
  }
  function computedValue(c, name) {
    if (!c.ok) return '';
    if (isCustom(name)) {
      var cv = engineValue(c, name);
      if (cv !== '') return cv;
      // Custom properties inherit: the nearest inline declaration on the element or an
      // ancestor.
      for (var e = c.el; e && e.nodeType === 1; e = e.parentElement) {
        try {
          var iv = e.style && typeof e.style.getPropertyValue === 'function' ? e.style.getPropertyValue(name) : '';
          if (iv) return iv;
        } catch (_) {}
      }
      return '';
    }
    var info = propInfo(name);
    if (!info) return '';
    var canon = info[0];
    var v = engineValue(c, canon);
    if (v !== '') return v;
    var longhands = info[3];
    if (longhands && longhands.length) {
      // A shorthand: rebuild it from its longhands' computed values.
      var state = '';
      for (var i = 0; i < longhands.length; i++) {
        var lv = computedValue(c, longhands[i]);
        if (lv === '') return '';
        state = N.decl(state, 'set', longhands[i], lv, '')[0];
      }
      return N.decl(state, 'get', canon, '', '')[1];
    }
    if (c.pseudo) {
      // No style for this pseudo-element: inherited properties come from the element.
      if (info[2]) return computedValue(c.host, canon);
      if (canon === 'display' && (c.pseudo === 'before' || c.pseudo === 'after')) {
        // Children of flex and grid containers are blockified.
        var hd = computedValue(c.host, 'display');
        if (/(^|-)(flex|grid)$/.test(hd)) return 'block';
      }
      return initialValue(c, info[1]);
    }
    try {
      var st = c.el.style;
      var inl = st && typeof st.getPropertyValue === 'function' ? st.getPropertyValue(canon) : '';
      if (inl) return absolutized(c, inl);
    } catch (_) {}
    return initialValue(c, info[1]);
  }
  // A declared value with lengths, times and angles in their computed units.
  function absolutized(c, text) {
    if (typeof N.absolutize !== 'function' || !/\d/.test(text) || /var\(/i.test(text)) return text;
    var em = parseFloat(computedValue(c, 'font-size')) || 16;
    var root = c.el.ownerDocument && c.el.ownerDocument.documentElement;
    var rem = 16;
    if (root && root !== c.el && typeof g.getComputedStyle === 'function') {
      try { rem = parseFloat(g.getComputedStyle(root).getPropertyValue('font-size')) || 16; } catch (_) {}
    } else if (root === c.el) {
      rem = em;
    }
    return N.absolutize(text, em, rem);
  }
  // An initial value as a computed value: color keywords resolve to colors.
  function initialValue(c, v) {
    var low = v.toLowerCase();
    if (low === 'transparent') return 'rgba(0, 0, 0, 0)';
    if (low === 'currentcolor') return computedValue(c, 'color') || v;
    return v;
  }
  var KNOWN_PSEUDOS = {
    'before': 1, 'after': 1, 'marker': 1, 'placeholder': 1, 'first-line': 1, 'first-letter': 1,
    'selection': 1, 'backdrop': 1, 'file-selector-button': 1, 'grammar-error': 1, 'spelling-error': 1,
    'target-text': 1, 'cue': 1, 'view-transition': 1, 'details-content': 1, 'scroll-marker': 1,
    'scroll-marker-group': 1, 'picker-icon': 1, 'checkmark': 1
  };
  var LEGACY_PSEUDOS = { 'before': 1, 'after': 1, 'first-line': 1, 'first-letter': 1 };
  var ARG_PSEUDOS = {
    'highlight': 1, 'view-transition-group': 1, 'view-transition-image-pair': 1,
    'view-transition-old': 1, 'view-transition-new': 1, 'part': 1, 'slotted': 1, 'picker': 1
  };
  // Functional pseudo-elements whose argument is one fixed keyword.
  var ARG_KEYWORD = { 'picker': 'select' };
  function isIdentStart(ch) { return /[A-Za-z_\u0080-\uffff]/.test(ch); }
  // The identifier argument of `::name(<ident>)`, allowing whitespace around it and CSS
  // escapes inside it, or null when the argument is not a single identifier.
  function identArg(s, noSpace) {
    var i = 0, n = s.length, out = '';
    var ws = function (ch) { return ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === '\f'; };
    while (!noSpace && i < n && ws(s[i])) i++;
    var start = i;
    if (s[i] === '-') { out += '-'; i++; if (s[i] === '-') { out += '-'; i++; } }
    var first = true;
    while (i < n) {
      var ch = s[i];
      if (ch === '\\') {
        var m = /^[0-9a-fA-F]{1,6}[ \t\n\f]?/.exec(s.slice(i + 1));
        if (m) { out += String.fromCodePoint(Math.min(parseInt(m[0], 16), 0x10ffff) || 0xfffd); i += 1 + m[0].length; }
        else if (i + 1 < n && s[i + 1] !== '\n') { out += s[i + 1]; i += 2; }
        else return null;
      } else if (isIdentStart(ch) || (!first && /[0-9-]/.test(ch)) || (out === '-' && ch === '-')) {
        out += ch; i++;
      } else break;
      first = false;
    }
    if (i === start || out === '' || out === '-' || /^-?[0-9]/.test(out)) return null;
    while (!noSpace && i < n && ws(s[i])) i++;
    return i === n ? out : null;
  }
  // Parses getComputedStyle's pseudo-element argument: { ok, name } where name is ''
  // for the element itself and ok is false for an argument that names nothing.
  function parsePseudo(arg) {
    if (arg === undefined || arg === null) return { ok: true, name: '' };
    var s = str(arg);
    if (s === '' || s.charCodeAt(0) !== 58) return { ok: true, name: '' };
    var dbl = s.charCodeAt(1) === 58;
    var body = s.slice(dbl ? 2 : 1);
    var paren = body.indexOf('(');
    if (paren < 0) {
      var plain = identArg(body, true);
      if (plain === null) return { ok: false, name: '' };
      var low = plain.toLowerCase();
      if (dbl ? KNOWN_PSEUDOS[low] : LEGACY_PSEUDOS[low]) return { ok: true, name: low };
      return { ok: false, name: '' };
    }
    if (!dbl) return { ok: false, name: '' };
    var fname = identArg(body.slice(0, paren), true);
    fname = fname === null ? '' : fname.toLowerCase();
    if (!ARG_PSEUDOS[fname]) return { ok: false, name: '' };
    // An unclosed argument is closed by the end of the text, as in any CSS.
    var argText = body.charAt(body.length - 1) === ')' ? body.slice(paren + 1, body.length - 1) : body.slice(paren + 1);
    var ident = identArg(argText);
    if (ident === null) return { ok: false, name: '' };
    if (ARG_KEYWORD[fname] && ident.toLowerCase() !== ARG_KEYWORD[fname]) return { ok: false, name: '' };
    return { ok: true, name: fname };
  }
  g.getComputedStyle = function getComputedStyle(el, pseudo) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'getComputedStyle' on 'Window': 1 argument required, but only 0 present.");
    if (!el || typeof el !== 'object' || el.nodeType !== 1) {
      throw new TypeError("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.");
    }
    var ps = parsePseudo(pseudo);
    // An element that is not in this document's rendered tree has no style.
    var rendered = true;
    try {
      rendered = el.isConnected !== false && (!g.document || el.ownerDocument === g.document);
      // Children of a shadow host are rendered only when slotted.
      for (var e = el; rendered && e && e.parentNode && e.parentNode.nodeType === 1; e = e.parentNode) {
        if (e.parentNode.shadowRoot && !e.assignedSlot) rendered = false;
      }
    } catch (_) {}
    if (!rendered) ps = { ok: false, name: '' };
    var host = { c: true, el: el, pseudo: '', ok: true, host: null };
    host.host = host;
    var rec = ps.name ? { c: true, el: el, pseudo: ps.name, ok: ps.ok, host: host } : (ps.ok ? host : { c: true, el: el, pseudo: '', ok: false, host: host });
    ensureIdl();
    var d = make(CSSStyleDeclaration);
    priv.set(d, rec);
    return d;
  };

  // ---- CSSRuleList --------------------------------------------------------------------
  var CSSRuleList = iface('CSSRuleList');
  function makeRuleList(arr) {
    var l = make(CSSRuleList);
    priv.set(l, { a: arr });
    syncIndices(l, arr.length, function (k) { return P(l).a[k] || null; });
    return l;
  }
  function listSync(l) { syncIndices(l, P(l).a.length, function (k) { return P(l).a[k] || null; }); }
  accessor(CSSRuleList.prototype, 'length', function () { return P(this).a.length; });
  method(CSSRuleList.prototype, 'item', function (i) { var a = P(this).a; i = u32(i); return i < a.length ? a[i] : null; });
  try { hidden(CSSRuleList.prototype, Symbol.iterator, Array.prototype[Symbol.iterator]); } catch (_) {}

  // ---- CSSRule and its interfaces -----------------------------------------------------
  var CSSRule = iface('CSSRule');
  var CONSTS = {
    STYLE_RULE: 1, CHARSET_RULE: 2, IMPORT_RULE: 3, MEDIA_RULE: 4, FONT_FACE_RULE: 5, PAGE_RULE: 6,
    KEYFRAMES_RULE: 7, KEYFRAME_RULE: 8, MARGIN_RULE: 9, NAMESPACE_RULE: 10, COUNTER_STYLE_RULE: 11,
    SUPPORTS_RULE: 12, FONT_FEATURE_VALUES_RULE: 14
  };
  Object.keys(CONSTS).forEach(function (k) {
    Object.defineProperty(CSSRule, k, { value: CONSTS[k], enumerable: true });
    Object.defineProperty(CSSRule.prototype, k, { value: CONSTS[k], enumerable: true });
  });
  var CSSGroupingRule = iface('CSSGroupingRule', CSSRule);
  var CSSConditionRule = iface('CSSConditionRule', CSSGroupingRule);
  var KINDS = {
    'style': iface('CSSStyleRule', CSSGroupingRule),
    'nested-declarations': iface('CSSNestedDeclarations', CSSRule),
    'import': iface('CSSImportRule', CSSRule),
    'media': iface('CSSMediaRule', CSSConditionRule),
    'supports': iface('CSSSupportsRule', CSSConditionRule),
    'container': iface('CSSContainerRule', CSSConditionRule),
    'layer-block': iface('CSSLayerBlockRule', CSSGroupingRule),
    'layer-statement': iface('CSSLayerStatementRule', CSSRule),
    'scope': iface('CSSScopeRule', CSSGroupingRule),
    'starting-style': iface('CSSStartingStyleRule', CSSGroupingRule),
    'font-face': iface('CSSFontFaceRule', CSSRule),
    'page': iface('CSSPageRule', CSSGroupingRule),
    'margin': iface('CSSMarginRule', CSSRule),
    'keyframes': iface('CSSKeyframesRule', CSSRule),
    'keyframe': iface('CSSKeyframeRule', CSSRule),
    'namespace': iface('CSSNamespaceRule', CSSRule),
    'counter-style': iface('CSSCounterStyleRule', CSSRule),
    'property': iface('CSSPropertyRule', CSSRule),
    'font-feature-values': iface('CSSFontFeatureValuesRule', CSSRule),
    'font-palette-values': iface('CSSFontPaletteValuesRule', CSSRule),
    'position-try': iface('CSSPositionTryRule', CSSRule),
    'view-transition': iface('CSSViewTransitionRule', CSSRule)
  };
  var TYPES = { 'style': 1, 'import': 3, 'media': 4, 'font-face': 5, 'page': 6, 'keyframes': 7, 'keyframe': 8,
    'margin': 9, 'namespace': 10, 'counter-style': 11, 'supports': 12, 'font-feature-values': 14 };

  // The context child rules of `rule` are parsed in.
  function childContext(p) {
    switch (p.t) {
      case 'style': return 'nested';
      case 'page': return 'page';
      case 'keyframes': return 'keyframes';
      default: return p.nested ? 'nested' : 'grouping';
    }
  }

  // Builds a rule object from its JSON.
  function makeRule(j, sheet, parent, raw) {
    var F = KINDS[j.t] || CSSRule;
    var r = make(F);
    var parentP = parent ? priv.get(parent) : null;
    var p = {
      t: j.t, j: j, sheet: sheet || null, parent: parent || null, raw: raw === undefined ? null : raw, dirty: false,
      nested: !!(parentP && (parentP.t === 'style' || parentP.nested))
    };
    priv.set(r, p);
    if (j.d !== undefined) p.style = makeDecl(j.d, r);
    if (j.media !== undefined) p.media = makeMedia(j.media, function () { ruleChanged(r); });
    if (j.r !== undefined) {
      p.rules = [];
      for (var i = 0; i < j.r.length; i++) p.rules.push(makeRule(j.r[i], sheet, r));
      p.list = makeRuleList(p.rules);
    }
    if (j.t === 'keyframes') syncIndices(r, p.rules.length, function (k) { return P(r).rules[k]; });
    if (j.t === 'import') {
      var child = newSheet({ ownerRule: r, href: j.href, media: p.media });
      p.child = child;
    }
    return r;
  }
  function setParents(r, sheet, parent) {
    var p = P(r);
    p.sheet = sheet; p.parent = parent;
    if (p.rules) for (var i = 0; i < p.rules.length; i++) setParents(p.rules[i], sheet, r);
  }

  // Marks the top-level rule above `r` as changed and tells its sheet.
  function ruleChanged(r) {
    var top = r, p = P(r);
    while (p.parent) { top = p.parent; p = P(top); }
    p.dirty = true;
    if (p.sheet) sheetChanged(p.sheet);
  }

  function indent(text) { return text; }
  function grouping(head, rules) {
    var s = head.replace(/\s+$/, '') + ' {';
    for (var i = 0; i < rules.length; i++) s += '\n  ' + indent(ruleText(rules[i]));
    return s + '\n}';
  }
  function block(head, d) {
    var t = N.decl(P(d).state, 'text', '', '', '')[1];
    return t ? head + ' { ' + t + ' }' : head + ' { }';
  }
  function declText(d) { return N.decl(P(d).state, 'text', '', '', '')[1]; }
  function descriptor(r, name) { return N.decl(P(P(r).style).state, 'get', name, '', '')[1]; }

  // CSSOM "serialize a CSS rule".
  function ruleText(r) {
    var p = P(r), j = p.j, s, i;
    switch (p.t) {
      case 'style': {
        var d = declText(p.style);
        if (!p.rules.length) return d ? j.sel + ' { ' + d + ' }' : j.sel + ' { }';
        s = j.sel + ' {';
        if (d) s += '\n  ' + d;
        for (i = 0; i < p.rules.length; i++) s += '\n  ' + ruleText(p.rules[i]);
        return s + '\n}';
      }
      case 'nested-declarations': return declText(p.style);
      case 'import': {
        s = '@import ' + N.url(j.href);
        if (j.layer !== null) s += j.layer === '' ? ' layer' : ' layer(' + j.layer + ')';
        if (j.supports !== null) s += ' supports(' + j.supports + ')';
        var m = mediaText(P(p.media).q);
        if (m) s += ' ' + m;
        return s + ';';
      }
      case 'media': return grouping('@media ' + mediaText(P(p.media).q), p.rules);
      case 'supports': return grouping('@supports ' + j.cond, p.rules);
      case 'container': return grouping('@container ' + j.cond, p.rules);
      case 'layer-block': return grouping(j.name ? '@layer ' + j.name : '@layer', p.rules);
      case 'layer-statement': return '@layer ' + j.names.join(', ') + ';';
      case 'scope': {
        s = '@scope';
        if (j.start !== null) s += ' (' + j.start + ')';
        if (j.end !== null) s += ' to (' + j.end + ')';
        return grouping(s, p.rules);
      }
      case 'starting-style': return grouping('@starting-style', p.rules);
      case 'font-face': return block('@font-face', p.style);
      case 'page': {
        var head = j.sel ? '@page ' + j.sel : '@page';
        var inner = [];
        var pd = declText(p.style);
        if (pd) inner.push(pd);
        for (i = 0; i < p.rules.length; i++) inner.push(ruleText(p.rules[i]));
        return inner.length ? head + ' { ' + inner.join(' ') + ' }' : head + ' { }';
      }
      case 'margin': return block('@' + j.name, p.style);
      case 'keyframes': {
        s = '@keyframes ' + N.kfname(j.name) + ' {';
        for (i = 0; i < p.rules.length; i++) s += '\n  ' + ruleText(p.rules[i]);
        return s + '\n}';
      }
      case 'keyframe': return block(j.key, p.style);
      case 'namespace': return j.prefix ? '@namespace ' + N.ident(j.prefix) + ' ' + N.url(j.uri) + ';' : '@namespace ' + N.url(j.uri) + ';';
      case 'counter-style': return block('@counter-style ' + N.ident(j.name), p.style);
      case 'property': return block('@property ' + j.name, p.style);
      case 'font-feature-values': return j.body ? '@font-feature-values ' + j.name + ' { ' + j.body + ' }' : '@font-feature-values ' + j.name + ' { }';
      case 'font-palette-values': return block('@font-palette-values ' + j.name, p.style);
      case 'position-try': return block('@position-try ' + j.name, p.style);
      case 'view-transition': return block('@view-transition', p.style);
    }
    return '';
  }

  var RP = CSSRule.prototype;
  accessor(RP, 'cssText', function () { return ruleText(this); }, function () {});
  accessor(RP, 'parentRule', function () { return P(this).parent; });
  accessor(RP, 'parentStyleSheet', function () { return P(this).sheet; });
  accessor(RP, 'type', function () { return TYPES[P(this).t] || 0; });

  // Rules that hold rules.
  function insertChild(owner, text, index, ctx) {
    var p = P(owner);
    text = str(text);
    var j = parseRule(text, ctx, sheetNs(p.sheet));
    if (typeof j === 'string') throw domErr(j, "Failed to execute 'insertRule': " + (j === 'SyntaxError' ? "Failed to parse the rule '" + text + "'." : 'The rule cannot be inserted here.'));
    if (index > p.rules.length) throw domErr('IndexSizeError', "Failed to execute 'insertRule': The index provided (" + index + ') is larger than the maximum index (' + p.rules.length + ').');
    var r = makeRule(j, p.sheet, owner);
    p.rules.splice(index, 0, r);
    listSync(p.list);
    if (p.t === 'keyframes') syncIndices(owner, p.rules.length, function (k) { return P(owner).rules[k]; });
    ruleChanged(owner);
    return index;
  }
  function deleteChild(owner, index) {
    var p = P(owner);
    if (index >= p.rules.length) throw domErr('IndexSizeError', "Failed to execute 'deleteRule': The index provided (" + index + ') is larger than the maximum index (' + Math.max(0, p.rules.length - 1) + ').');
    var gone = p.rules.splice(index, 1)[0];
    setParents(gone, null, null);
    listSync(p.list);
    if (p.t === 'keyframes') syncIndices(owner, p.rules.length, function (k) { return P(owner).rules[k]; });
    ruleChanged(owner);
  }
  // Parses rule text; a declaration list stands as a CSSNestedDeclarations rule inside
  // style rules.
  function parseRule(text, ctx, ns) {
    var out = N.rule(text, ctx, ns);
    if (out.charAt(0) === '{') return JSON.parse(out);
    if (out === 'SyntaxError' && ctx === 'nested') {
      var r = N.decl('', 'settext', text, '', '');
      if (N.decl(r[0], 'len', '', '', '')[1] > 0) return { t: 'nested-declarations', type: 0, d: r[0] };
    }
    return out;
  }

  var GP = CSSGroupingRule.prototype;
  accessor(GP, 'cssRules', function () { return P(this).list; });
  method(GP, 'insertRule', function (rule, index) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'insertRule' on 'CSSGroupingRule': 1 argument required.");
    return insertChild(this, rule, u32(index), childContext(P(this)));
  });
  method(GP, 'deleteRule', function (index) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'deleteRule' on 'CSSGroupingRule': 1 argument required.");
    deleteChild(this, u32(index));
  });
  accessor(CSSConditionRule.prototype, 'conditionText', function () {
    var p = P(this);
    return p.t === 'media' ? mediaText(P(p.media).q) : p.j.cond;
  });

  function styleAccessor(proto) {
    accessor(proto, 'style', function () { return P(this).style; }, function (v) { this.style.cssText = v; });
  }
  // CSSStyleRule
  var SRP = KINDS.style.prototype;
  accessor(SRP, 'selectorText', function () { return P(this).j.sel; }, function (v) {
    var p = P(this);
    var sel = N.selector(str(v), p.nested, sheetNs(p.sheet));
    if (sel !== null && sel !== p.j.sel) { p.j.sel = sel; ruleChanged(this); }
  });
  styleAccessor(SRP);
  accessor(SRP, 'styleMap', function () { return P(this).styleMap || null; });
  styleAccessor(KINDS['nested-declarations'].prototype);
  styleAccessor(KINDS['font-face'].prototype);
  styleAccessor(KINDS['position-try'].prototype);
  accessor(KINDS['position-try'].prototype, 'name', function () { return P(this).j.name; });
  // CSSImportRule
  var IP = KINDS['import'].prototype;
  accessor(IP, 'href', function () { return P(this).j.href; });
  accessor(IP, 'media', function () { return P(this).media; }, function (v) { this.media.mediaText = v; });
  accessor(IP, 'styleSheet', function () { return P(this).child; });
  accessor(IP, 'layerName', function () { return P(this).j.layer; });
  accessor(IP, 'supportsText', function () { return P(this).j.supports; });
  // CSSMediaRule
  accessor(KINDS.media.prototype, 'media', function () { return P(this).media; }, function (v) { this.media.mediaText = v; });
  accessor(KINDS.media.prototype, 'matches', function () {
    var t = mediaText(P(P(this).media).q);
    return !t || (typeof g.matchMedia === 'function' && g.matchMedia(t).matches);
  });
  accessor(KINDS.supports.prototype, 'matches', function () {
    return typeof g.CSS === 'object' && g.CSS && typeof g.CSS.supports === 'function' ? !!g.CSS.supports(P(this).j.cond) : true;
  });
  // CSSContainerRule
  accessor(KINDS.container.prototype, 'containerName', function () {
    var c = P(this).j.cond, m = /^([^\s(]+)(\s|$)/.exec(c);
    return m && !/^(not|style|scroll-state)$/i.test(m[1]) ? m[1] : '';
  });
  accessor(KINDS.container.prototype, 'containerQuery', function () {
    var c = P(this).j.cond, n = this.containerName;
    return n ? c.slice(n.length).replace(/^\s+/, '') : c;
  });
  // Layers
  accessor(KINDS['layer-block'].prototype, 'name', function () { return P(this).j.name; });
  accessor(KINDS['layer-statement'].prototype, 'nameList', function () {
    var p = P(this);
    if (!p.frozen) p.frozen = Object.freeze(p.j.names.slice());
    return p.frozen;
  });
  // CSSScopeRule
  accessor(KINDS.scope.prototype, 'start', function () { return P(this).j.start; });
  accessor(KINDS.scope.prototype, 'end', function () { return P(this).j.end; });
  // CSSPageRule
  var PGP = KINDS.page.prototype;
  accessor(PGP, 'selectorText', function () { return P(this).j.sel; }, function (v) {
    var s = N.page(str(v));
    if (s !== null) { P(this).j.sel = s; ruleChanged(this); }
  });
  styleAccessor(PGP);
  // CSSMarginRule
  accessor(KINDS.margin.prototype, 'name', function () { return P(this).j.name; });
  styleAccessor(KINDS.margin.prototype);
  // CSSKeyframesRule
  var KP = KINDS.keyframes.prototype;
  accessor(KP, 'name', function () { return P(this).j.name; }, function (v) { P(this).j.name = str(v); ruleChanged(this); });
  accessor(KP, 'cssRules', function () { return P(this).list; });
  accessor(KP, 'length', function () { return P(this).rules.length; });
  function findKey(r, key) {
    var k = N.key(str(key));
    if (k === null) return -1;
    var rules = P(r).rules;
    for (var i = rules.length - 1; i >= 0; i--) if (P(rules[i]).j.key === k) return i;
    return -1;
  }
  method(KP, 'appendRule', function (rule) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'appendRule' on 'CSSKeyframesRule': 1 argument required.");
    var j = N.rule(str(rule), 'keyframes', []);
    if (j.charAt(0) !== '{') throw domErr('SyntaxError', "Failed to execute 'appendRule' on 'CSSKeyframesRule': Failed to parse the rule '" + str(rule) + "'.");
    insertChild(this, rule, P(this).rules.length, 'keyframes');
  });
  method(KP, 'deleteRule', function (key) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'deleteRule' on 'CSSKeyframesRule': 1 argument required.");
    var i = findKey(this, key);
    if (i >= 0) deleteChild(this, i);
  });
  method(KP, 'findRule', function (key) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'findRule' on 'CSSKeyframesRule': 1 argument required.");
    var i = findKey(this, key);
    return i < 0 ? null : P(this).rules[i];
  });
  try { hidden(KP, Symbol.iterator, function () { return P(this).rules.slice()[Symbol.iterator](); }); } catch (_) {}
  // CSSKeyframeRule
  var KFP = KINDS.keyframe.prototype;
  accessor(KFP, 'keyText', function () { return P(this).j.key; }, function (v) {
    var k = N.key(str(v));
    if (k === null) throw domErr('SyntaxError', "Failed to set the 'keyText' property on 'CSSKeyframeRule': The key '" + str(v) + "' is invalid and cannot be parsed");
    P(this).j.key = k; ruleChanged(this);
  });
  styleAccessor(KFP);
  // CSSNamespaceRule
  accessor(KINDS.namespace.prototype, 'namespaceURI', function () { return P(this).j.uri; });
  accessor(KINDS.namespace.prototype, 'prefix', function () { return P(this).j.prefix; });
  // Descriptor rules: each descriptor reads (and, where settable, writes) the rule's block.
  function descriptors(proto, list, settable) {
    list.forEach(function (pair) {
      var attr = pair[0], name = pair[1];
      accessor(proto, attr, function () { return descriptor(this, name); }, settable ? function (v) {
        var d = P(this).style;
        var r = declCall(d, 'set', name, str(v), '');
        if (r[1]) declCommit(d, r);
      } : undefined);
    });
  }
  var CSP = KINDS['counter-style'].prototype;
  accessor(CSP, 'name', function () { return P(this).j.name; }, function (v) {
    v = str(v);
    if (/^[A-Za-z_-]/.test(v) && !/^(none|inherit|initial|unset|default|decimal|disc|square|circle|disclosure-open|disclosure-closed)$/i.test(v)) {
      P(this).j.name = v; ruleChanged(this);
    }
  });
  descriptors(CSP, [['system', 'system'], ['symbols', 'symbols'], ['additiveSymbols', 'additive-symbols'],
    ['negative', 'negative'], ['prefix', 'prefix'], ['suffix', 'suffix'], ['range', 'range'], ['pad', 'pad'],
    ['speakAs', 'speak-as'], ['fallback', 'fallback']], true);
  var PRP = KINDS.property.prototype;
  accessor(PRP, 'name', function () { return P(this).j.name; });
  accessor(PRP, 'syntax', function () { var v = descriptor(this, 'syntax'); return v ? v.replace(/^"|"$/g, '') : ''; });
  accessor(PRP, 'inherits', function () { return descriptor(this, 'inherits') === 'true'; });
  accessor(PRP, 'initialValue', function () {
    var d = P(this).style, n = N.decl(P(d).state, 'len', '', '', '')[1];
    for (var i = 0; i < n; i++) if (N.decl(P(d).state, 'item', String(i), '', '')[1] === 'initial-value') return descriptor(this, 'initial-value');
    return null;
  });
  accessor(KINDS['font-feature-values'].prototype, 'fontFamily', function () { return P(this).j.name; });
  var FPV = KINDS['font-palette-values'].prototype;
  accessor(FPV, 'name', function () { return P(this).j.name; });
  descriptors(FPV, [['fontFamily', 'font-family'], ['basePalette', 'base-palette'], ['overrideColors', 'override-colors']], false);
  var VTP = KINDS['view-transition'].prototype;
  accessor(VTP, 'navigation', function () { return descriptor(this, 'navigation'); });
  accessor(VTP, 'types', function () {
    var v = descriptor(this, 'types');
    return v && v !== 'none' ? v.split(/\s+/) : [];
  });

  // ---- StyleSheet / CSSStyleSheet -----------------------------------------------------
  var StyleSheet = iface('StyleSheet');
  var CSSStyleSheet = function CSSStyleSheet(options) {
    if (!(this instanceof CSSStyleSheet) || priv.has(this)) throw new TypeError("Failed to construct 'CSSStyleSheet': Please use the 'new' operator.");
    options = options === undefined || options === null ? {} : options;
    if (typeof options !== 'object') throw new TypeError("Failed to construct 'CSSStyleSheet': The provided value is not of type 'CSSStyleSheetInit'.");
    var media = options.media;
    var q = [];
    if (media !== undefined) q = typeof media === 'object' && media && priv.has(media) ? P(media).q.slice() : N.media('parse', [], str(media));
    var base = options.baseURL === undefined ? null : str(options.baseURL);
    initSheet(this, { constructed: true, media: q, disabled: !!options.disabled, baseURL: base });
  };
  CSSStyleSheet.prototype = Object.create(StyleSheet.prototype);
  try { Object.setPrototypeOf(CSSStyleSheet, StyleSheet); } catch (_) {}
  hidden(CSSStyleSheet.prototype, 'constructor', CSSStyleSheet);
  try { Object.defineProperty(CSSStyleSheet.prototype, Symbol.toStringTag, { value: 'CSSStyleSheet', configurable: true }); } catch (_) {}
  g.CSSStyleSheet = CSSStyleSheet;

  function newSheet(opts) {
    var s = Object.create(CSSStyleSheet.prototype);
    initSheet(s, opts);
    return s;
  }
  function initSheet(s, o) {
    var p = {
      constructed: !!o.constructed, owner: o.owner || null, ownerRule: o.ownerRule || null, href: o.href === undefined ? null : o.href,
      title: o.title === undefined ? null : o.title, disabled: !!o.disabled, rules: [], ns: [], adopters: [], mutated: false,
      baseURL: o.baseURL === undefined ? null : o.baseURL, alternate: !!o.alternate, origin: !!o.originClean
    };
    priv.set(s, p);
    p.media = o.media && priv.has(o.media) ? o.media : makeMedia(o.media || [], function () { sheetMediaChanged(s); });
    p.list = makeRuleList(p.rules);
    if (o.text) loadText(s, o.text);
  }
  function loadText(s, text) {
    var p = P(s);
    var parsed = JSON.parse(N.sheet(str(text), p.constructed));
    var old = p.rules.splice(0, p.rules.length);
    for (var k = 0; k < old.length; k++) setParents(old[k], null, null);
    for (var i = 0; i < parsed.rules.length; i++) {
      var r = makeRule(parsed.rules[i], s, null, parsed.raws[i]);
      if (parsed.pres[i]) P(r).pre = parsed.pres[i];
      p.rules.push(r);
    }
    p.tail = parsed.tail || '';
    p.ns = parsed.ns;
    listSync(p.list);
  }
  function sheetNs(s) {
    if (!s) return [];
    var p = P(s), out = [];
    for (var i = 0; i < p.rules.length; i++) {
      var rp = P(p.rules[i]);
      if (rp.t === 'namespace') out.push(rp.j.prefix, rp.j.uri);
      else if (rp.t !== 'import' && rp.t !== 'layer-statement') break;
    }
    return out;
  }
  // The sheet's text for the style engine.
  function engineText(s) {
    var p = P(s), out = [];
    for (var i = 0; i < p.rules.length; i++) {
      var rp = P(p.rules[i]);
      // Rules this CSSOM dropped (selectors or at-rules it does not support) stay for
      // the engine, in their place.
      if (rp.pre) out.push(rp.pre);
      out.push(!rp.dirty && rp.raw !== null ? rp.raw : ruleText(p.rules[i]));
    }
    if (p.tail) out.push(p.tail);
    return out.join('\n');
  }
  function sheetChanged(s) {
    var p = P(s);
    p.mutated = true;
    if (p.ownerRule) { var op = P(p.ownerRule); if (op.sheet) sheetChanged(op.sheet); return; }
    pushToEngine(s);
  }
  function sheetMediaChanged(s) { sheetChanged(s); }
  function pushToEngine(s) {
    var p = P(s);
    if (p.owner && p.owner.localName === 'style' && typeof g.__nirvanaSetSheetText === 'function') {
      var q = mediaText(P(p.media).q);
      var t = engineText(s);
      if (q && q !== 'all') t = '@media ' + q + ' {\n' + t + '\n}';
      g.__nirvanaSetSheetText(p.owner, t, p.ownerText);
    }
    for (var i = 0; i < p.adopters.length; i++) {
      var a = p.adopters[i];
      if (a.list.indexOf(s) >= 0 && typeof g.__nirvanaSyncAdopted === 'function') g.__nirvanaSyncAdopted(a.list, a.target, a.host, true);
    }
  }
  g.__nirvanaSheetEngineText = function (s) {
    if (!s || !priv.has(s)) return '';
    var p = P(s);
    if (p.disabled) return '';
    var t = engineText(s), q = mediaText(P(p.media).q);
    return q && q !== 'all' ? '@media ' + q + ' {\n' + t + '\n}' : t;
  };
  g.__nirvanaSheetAdopted = function (s, list, target, host) {
    if (!s || !priv.has(s)) return;
    var a = P(s).adopters;
    for (var i = 0; i < a.length; i++) if (a[i].target === target) { a[i].list = list; a[i].host = host; return; }
    a.push({ list: list, target: target, host: host });
  };
  // `adoptedStyleSheets = list`: only sheets made with `new CSSStyleSheet()` may be adopted.
  g.__nirvanaCheckAdopted = function (v) {
    if (v === null || typeof v !== 'object' || typeof v.length !== 'number') {
      throw new TypeError("Failed to set the 'adoptedStyleSheets' property: The provided value cannot be converted to a sequence.");
    }
    var out = [];
    for (var i = 0; i < v.length; i++) {
      var s = v[i];
      if (!s || !priv.has(s) || !(s instanceof CSSStyleSheet)) throw new TypeError("Failed to set the 'adoptedStyleSheets' property: Failed to convert value to 'CSSStyleSheet'.");
      if (!P(s).constructed) throw domErr('NotAllowedError', "Failed to set the 'adoptedStyleSheets' property: Can't adopt non-constructed stylesheets.");
      out.push(s);
    }
    return out;
  };
  g.__nirvanaIsConstructedSheet = function (s) { return !!(s && priv.has(s) && P(s).constructed); };

  var SP = StyleSheet.prototype;
  accessor(SP, 'type', function () { P(this); return 'text/css'; });
  accessor(SP, 'href', function () { return P(this).href; });
  accessor(SP, 'ownerNode', function () { return P(this).owner; });
  accessor(SP, 'parentStyleSheet', function () { var r = P(this).ownerRule; return r ? P(r).sheet : null; });
  accessor(SP, 'title', function () { return P(this).title; });
  accessor(SP, 'media', function () { return P(this).media; }, function (v) { this.media.mediaText = v; });
  accessor(SP, 'disabled', function () {
    var p = P(this);
    return p.owner && p.owner.localName === 'style' ? p.owner.hasAttribute('nirvana-sheet-disabled') : p.disabled;
  }, function (v) {
    var p = P(this);
    v = !!v;
    if (p.owner && p.owner.localName === 'style') {
      if (v) p.owner.setAttribute('nirvana-sheet-disabled', ''); else p.owner.removeAttribute('nirvana-sheet-disabled');
      return;
    }
    if (p.disabled !== v) { p.disabled = v; pushToEngine(this); }
  });
  var CP = CSSStyleSheet.prototype;
  accessor(CP, 'ownerRule', function () { return P(this).ownerRule; });
  accessor(CP, 'cssRules', function () { return P(this).list; });
  accessor(CP, 'rules', function () { return P(this).list; });
  method(CP, 'insertRule', function (rule, index) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'insertRule' on 'CSSStyleSheet': 1 argument required.");
    var p = P(this);
    index = u32(index);
    var text = str(rule);
    var j = parseRule(text, 'top', sheetNs(this));
    if (typeof j === 'string') throw domErr(j, "Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to parse the rule '" + text + "'.");
    var kinds = p.rules.map(function (r) { return P(r).t; });
    var err = N.check(kinds, j.t, index, p.constructed);
    if (err) {
      var msg = err === 'IndexSizeError'
        ? "Failed to execute 'insertRule' on 'CSSStyleSheet': The index provided (" + index + ') is larger than the maximum index (' + p.rules.length + ').'
        : "Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to insert the rule.";
      throw domErr(err, msg);
    }
    var r = makeRule(j, this, null, text.trim());
    p.rules.splice(index, 0, r);
    listSync(p.list);
    sheetChanged(this);
    return index;
  });
  method(CP, 'deleteRule', function (index) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'deleteRule' on 'CSSStyleSheet': 1 argument required.");
    var p = P(this);
    index = u32(index);
    if (index >= p.rules.length) throw domErr('IndexSizeError', "Failed to execute 'deleteRule' on 'CSSStyleSheet': The index provided (" + index + ') is larger than the maximum index (' + Math.max(0, p.rules.length - 1) + ').');
    if (P(p.rules[index]).t === 'namespace') {
      for (var i = 0; i < p.rules.length; i++) {
        var t = P(p.rules[i]).t;
        if (t !== 'namespace' && t !== 'import' && t !== 'layer-statement') throw domErr('InvalidStateError', "Failed to execute 'deleteRule' on 'CSSStyleSheet': Failed to delete rule.");
      }
    }
    var gone = p.rules.splice(index, 1)[0];
    setParents(gone, null, null);
    listSync(p.list);
    sheetChanged(this);
  });
  method(CP, 'addRule', function (selector, style, index) {
    var p = P(this);
    var text = (selector === undefined ? 'undefined' : str(selector)) + ' { ' + (style === undefined ? 'undefined' : str(style)) + ' }';
    this.insertRule(text, index === undefined ? p.rules.length : index);
    return -1;
  });
  method(CP, 'removeRule', function (index) { this.deleteRule(index === undefined ? 0 : index); });
  method(CP, 'replaceSync', function (text) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'replaceSync' on 'CSSStyleSheet': 1 argument required.");
    var p = P(this);
    if (!p.constructed) throw domErr('NotAllowedError', "Failed to execute 'replaceSync' on 'CSSStyleSheet': Can't call replaceSync on non-constructed CSSStyleSheets.");
    loadText(this, str(text));
    sheetChanged(this);
  });
  method(CP, 'replace', function (text) {
    var self = this;
    try {
      var p = P(self);
      if (!p.constructed) return Promise.reject(domErr('NotAllowedError', "Failed to execute 'replace' on 'CSSStyleSheet': Can't call replace on non-constructed CSSStyleSheets."));
      loadText(self, str(text));
      sheetChanged(self);
      return Promise.resolve(self);
    } catch (e) { return Promise.reject(e); }
  });

  // ---- StyleSheetList / document.styleSheets ------------------------------------------
  var StyleSheetList = iface('StyleSheetList');
  accessor(StyleSheetList.prototype, 'length', function () { return P(this).get().length; });
  method(StyleSheetList.prototype, 'item', function (i) { var a = P(this).get(); i = u32(i); return i < a.length ? a[i] : null; });
  try { hidden(StyleSheetList.prototype, Symbol.iterator, function () { return P(this).get()[Symbol.iterator](); }); } catch (_) {}
  function makeSheetList(get) {
    var base = make(StyleSheetList);
    priv.set(base, { get: get });
    if (typeof Proxy !== 'function') return base;
    var proxy = new Proxy(base, {
      get: function (t, k, rcv) {
        if (typeof k === 'string' && /^(0|[1-9][0-9]*)$/.test(k)) { var a = get(); return a[+k] || undefined; }
        return Reflect.get(t, k, t);
      },
      has: function (t, k) {
        if (typeof k === 'string' && /^(0|[1-9][0-9]*)$/.test(k)) return +k < get().length;
        return k in t;
      },
      ownKeys: function (t) {
        var n = get().length, keys = [];
        for (var i = 0; i < n; i++) keys.push(String(i));
        return keys.concat(Reflect.ownKeys(t));
      },
      getOwnPropertyDescriptor: function (t, k) {
        if (typeof k === 'string' && /^(0|[1-9][0-9]*)$/.test(k)) {
          var a = get();
          return +k < a.length ? { value: a[+k], enumerable: true, configurable: true, writable: false } : undefined;
        }
        return Reflect.getOwnPropertyDescriptor(t, k);
      }
    });
    priv.set(proxy, priv.get(base));
    return proxy;
  }

  // The sheet a `<style>` element holds right now (HTML §4.2.6 "update a style block").
  function connected(el) { return el.isConnected !== false; }
  g.__nirvanaStyleSheetFor = function (el) {
    if (!el || !connected(el)) return null;
    var type = el.getAttribute('type');
    if (type !== null && type !== '' && type.toLowerCase() !== 'text/css') return null;
    var text = el.textContent || '';
    var c = el.__nirvanaSheetCache;
    if (c && c.text === text) {
      var p = P(c.sheet);
      var mq = el.getAttribute('media');
      if ((mq || '') !== (p.mediaAttr || '')) { p.mediaAttr = mq || ''; mediaSetQuiet(p.media, N.media('parse', [], mq || '')); }
      p.title = el.getAttribute('title') || null;
      return c.sheet;
    }
    var media = N.media('parse', [], el.getAttribute('media') || '');
    var sheet = newSheet({ owner: el, media: media, title: el.getAttribute('title') || null, text: text });
    P(sheet).ownerText = text;
    P(sheet).mediaAttr = el.getAttribute('media') || '';
    hidden(el, '__nirvanaSheetCache', { sheet: sheet, text: text });
    return sheet;
  };
  function mediaSetQuiet(m, q) {
    var p = P(m);
    p.q = q;
    syncIndices(m, q.length, function (k) { return P(m).q[k]; });
  }
  // `<link rel=stylesheet>` sheets: their rules load in the engine, so script sees the
  // sheet object with its URL and media but no rules.
  g.__nirvanaLinkSheetFor = function (el) {
    if (!el || !connected(el)) return null;
    var rel = String(el.getAttribute('rel') || '').toLowerCase().split(/\s+/);
    if (rel.indexOf('stylesheet') < 0) return null;
    if (el.hasAttribute('disabled')) return null;
    var href = el.getAttribute('href');
    if (href === null || href === '') return null;
    var abs;
    try { abs = new URL(href, g.document && g.document.baseURI || (g.location && g.location.href)).href; } catch (_) { return null; }
    var c = el.__nirvanaSheetCache;
    if (c && c.href === abs) return c.sheet;
    var sheet = newSheet({
      owner: el, href: abs, media: N.media('parse', [], el.getAttribute('media') || ''),
      title: el.getAttribute('title') || null, alternate: rel.indexOf('alternate') >= 0
    });
    hidden(el, '__nirvanaSheetCache', { sheet: sheet, href: abs });
    return sheet;
  };
  g.__nirvanaDocSheets = function (doc) {
    var cached = null;
    return makeSheetList(function () {
      var out = [];
      var els = doc.querySelectorAll('style, link');
      for (var i = 0; i < els.length; i++) {
        var el = els[i];
        if (el.hasAttribute('data-nirvana-adopted')) continue;
        if (typeof el.getRootNode === 'function' && el.getRootNode() !== doc) continue;
        var s = el.localName === 'style' ? g.__nirvanaStyleSheetFor(el) : g.__nirvanaLinkSheetFor(el);
        if (s) out.push(s);
      }
      cached = out;
      return cached;
    });
  };
})();
