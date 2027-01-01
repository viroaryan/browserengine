// XPath 1.0 (DOM XPath: document.evaluate, XPathEvaluator, XPathExpression, XPathResult)
// over the DOM node wrappers. htmx 2 needs it to start (it finds `hx-on:` attributes with
// an XPath), and scripts, tests and bookmarklets use `document.evaluate` to find nodes.
//
// Supports the XPath 1.0 grammar: location paths with every axis except `namespace`,
// the abbreviations (`//`, `.`, `..`, `@`, `*`), node tests (names, `*`, `prefix:*`,
// `node()`, `text()`, `comment()`, `processing-instruction()`), predicates, the `|`,
// `or`, `and`, comparison, arithmetic and unary minus operators, variables are not
// supported (none are bound by DOM XPath), and the core function library.
(function (g) {
  var doc = g.document;
  if (!doc || g.__nirvanaXPathReady) return;
  Object.defineProperty(g, '__nirvanaXPathReady', { value: true });

  // ---- tokenizer ------------------------------------------------------------------------
  var AXES = ['ancestor', 'ancestor-or-self', 'attribute', 'child', 'descendant', 'descendant-or-self',
    'following', 'following-sibling', 'namespace', 'parent', 'preceding', 'preceding-sibling', 'self'];
  var NODE_TYPES = ['comment', 'text', 'processing-instruction', 'node'];

  function syntaxError(msg) {
    var e;
    try { e = new g.DOMException("Failed to execute 'evaluate' on 'Document': " + msg, 'SyntaxError'); } catch (_) { e = new SyntaxError(msg); }
    return e;
  }

  function tokenize(s) {
    var toks = [], i = 0, n = s.length;
    while (i < n) {
      var c = s[i];
      if (c === ' ' || c === '\t' || c === '\n' || c === '\r') { i++; continue; }
      if (c === '"' || c === "'") {
        var j = s.indexOf(c, i + 1);
        if (j < 0) throw syntaxError('The string \'' + s + '\' is not a valid XPath expression.');
        toks.push({ t: 'str', v: s.slice(i + 1, j) }); i = j + 1; continue;
      }
      if (/[0-9]/.test(c) || (c === '.' && /[0-9]/.test(s[i + 1] || ''))) {
        var m = /^[0-9]*(\.[0-9]*)?/.exec(s.slice(i))[0];
        toks.push({ t: 'num', v: parseFloat(m) }); i += m.length; continue;
      }
      var two = s.substr(i, 2);
      if (two === '//' || two === '..' || two === '::' || two === '!=' || two === '<=' || two === '>=') { toks.push({ t: 'op', v: two }); i += 2; continue; }
      if ('/()[]@,|+-=<>*.$'.indexOf(c) >= 0) { toks.push({ t: 'op', v: c }); i++; continue; }
      var nm = /^[A-Za-z_\u00c0-\uffff][A-Za-z0-9_.\-\u00b7\u00c0-\uffff]*(:(\*|[A-Za-z_\u00c0-\uffff][A-Za-z0-9_.\-\u00b7\u00c0-\uffff]*))?/.exec(s.slice(i));
      if (!nm) throw syntaxError('The string \'' + s + '\' is not a valid XPath expression.');
      // `name::` is an axis, not a prefixed name.
      var word = nm[0];
      if (nm[1] && s.substr(i + word.indexOf(':'), 2) === '::') word = word.slice(0, word.indexOf(':'));
      toks.push({ t: 'name', v: word }); i += word.length;
    }
    // Disambiguation (XPath 1.0 §3.7): `*` and operator names are operators after a token
    // that can end an expression.
    for (var k = 0; k < toks.length; k++) {
      var p = toks[k - 1];
      var afterOperand = p && !(p.t === 'op' && ['@', '::', '(', '[', ',', '/', '//', '|', '+', '-', '=', '!=', '<', '<=', '>', '>=', '*'].indexOf(p.v) >= 0 && !(p.v === '*' && p.mul === false)) && !(p.t === 'name' && p.isOp);
      if (p && p.t === 'op' && p.v === '*' && p.mul === false) afterOperand = true;
      var tk = toks[k];
      if (tk.t === 'op' && tk.v === '*') tk.mul = !!afterOperand;
      if (tk.t === 'name' && afterOperand && (tk.v === 'and' || tk.v === 'or' || tk.v === 'mod' || tk.v === 'div')) tk.isOp = true;
    }
    return toks;
  }

  // ---- parser (recursive descent to an AST of plain objects) ----------------------------
  function parse(src) {
    var toks = tokenize(src), pos = 0;
    function peek(o) { return toks[pos + (o || 0)]; }
    function isOp(v, o) { var t = peek(o); return t && t.t === 'op' && t.v === v; }
    function isWordOp(v) { var t = peek(); return t && t.t === 'name' && t.isOp && t.v === v; }
    function expect(v) { if (!isOp(v)) throw syntaxError('The string \'' + src + '\' is not a valid XPath expression.'); pos++; }
    function orExpr() { var l = andExpr(); while (isWordOp('or')) { pos++; l = { k: 'or', a: l, b: andExpr() }; } return l; }
    function andExpr() { var l = eqExpr(); while (isWordOp('and')) { pos++; l = { k: 'and', a: l, b: eqExpr() }; } return l; }
    function eqExpr() { var l = relExpr(); while (isOp('=') || isOp('!=')) { var o = toks[pos++].v; l = { k: 'cmp', op: o, a: l, b: relExpr() }; } return l; }
    function relExpr() { var l = addExpr(); while (isOp('<') || isOp('>') || isOp('<=') || isOp('>=')) { var o = toks[pos++].v; l = { k: 'cmp', op: o, a: l, b: addExpr() }; } return l; }
    function addExpr() { var l = mulExpr(); while (isOp('+') || isOp('-')) { var o = toks[pos++].v; l = { k: 'arith', op: o, a: l, b: mulExpr() }; } return l; }
    function mulExpr() {
      var l = unaryExpr();
      for (;;) {
        var t = peek();
        if (t && t.t === 'op' && t.v === '*' && t.mul) { pos++; l = { k: 'arith', op: '*', a: l, b: unaryExpr() }; continue; }
        if (isWordOp('div') || isWordOp('mod')) { var o = toks[pos++].v; l = { k: 'arith', op: o, a: l, b: unaryExpr() }; continue; }
        return l;
      }
    }
    function unaryExpr() { if (isOp('-')) { pos++; return { k: 'neg', a: unaryExpr() }; } return unionExpr(); }
    function unionExpr() { var l = pathExpr(); while (isOp('|')) { pos++; l = { k: 'union', a: l, b: pathExpr() }; } return l; }
    function startsFilter() {
      var t = peek();
      if (!t) return false;
      if (t.t === 'str' || t.t === 'num' || (t.t === 'op' && (t.v === '(' || t.v === '$'))) return true;
      if (t.t === 'name' && isOp('(', 1) && NODE_TYPES.indexOf(t.v) < 0) return true;
      return false;
    }
    function pathExpr() {
      if (startsFilter()) {
        var f = primary();
        var preds = [];
        while (isOp('[')) { pos++; preds.push(orExpr()); expect(']'); }
        if (preds.length) f = { k: 'filter', e: f, preds: preds };
        if (isOp('/') || isOp('//')) return { k: 'path', from: f, steps: relSteps() };
        return f;
      }
      return locationPath();
    }
    function primary() {
      var t = toks[pos++];
      if (t.t === 'str') return { k: 'lit', v: t.v };
      if (t.t === 'num') return { k: 'lit', v: t.v };
      if (t.t === 'op' && t.v === '(') { var e = orExpr(); expect(')'); return e; }
      if (t.t === 'op' && t.v === '$') throw syntaxError('XPath variables are not supported.');
      // function call
      expect('(');
      var args = [];
      if (!isOp(')')) { args.push(orExpr()); while (isOp(',')) { pos++; args.push(orExpr()); } }
      expect(')');
      if (!FUNCS[t.v]) throw syntaxError('The string \'' + src + '\' contains an unknown function ' + t.v + '().');
      return { k: 'call', f: t.v, args: args };
    }
    function locationPath() {
      if (isOp('/')) {
        pos++;
        var t = peek();
        var canStep = t && (t.t === 'name' || (t.t === 'op' && (t.v === '*' || t.v === '@' || t.v === '.' || t.v === '..')));
        return { k: 'path', abs: true, steps: canStep ? stepsAfterFirst(step()) : [] };
      }
      if (isOp('//')) { pos++; return { k: 'path', abs: true, steps: [DESC_OR_SELF].concat(stepsAfterFirst(step())) }; }
      return { k: 'path', steps: stepsAfterFirst(step()) };
    }
    function stepsAfterFirst(first) { var s = [first]; return s.concat(relSteps()); }
    function relSteps() {
      var s = [];
      for (;;) {
        if (isOp('/')) { pos++; s.push(step()); continue; }
        if (isOp('//')) { pos++; s.push(DESC_OR_SELF); s.push(step()); continue; }
        return s;
      }
    }
    function step() {
      if (isOp('.')) { pos++; return { axis: 'self', test: { type: 'node' }, preds: [] }; }
      if (isOp('..')) { pos++; return { axis: 'parent', test: { type: 'node' }, preds: [] }; }
      var axis = 'child';
      if (isOp('@')) { pos++; axis = 'attribute'; }
      else if (peek() && peek().t === 'name' && isOp('::', 1)) {
        axis = toks[pos].v; pos += 2;
        if (AXES.indexOf(axis) < 0) throw syntaxError('Unknown XPath axis ' + axis + '.');
      }
      var t = toks[pos++], test;
      if (!t) throw syntaxError('The string \'' + src + '\' is not a valid XPath expression.');
      if (t.t === 'op' && t.v === '*') test = { type: 'any' };
      else if (t.t === 'name' && NODE_TYPES.indexOf(t.v) >= 0 && isOp('(')) {
        pos++;
        var lit = null;
        if (peek() && peek().t === 'str') lit = toks[pos++].v;
        expect(')');
        test = { type: t.v, lit: lit };
      } else if (t.t === 'name') {
        var nm = t.v, colon = nm.indexOf(':');
        if (colon > 0 && nm.slice(colon + 1) === '*') test = { type: 'prefix', prefix: nm.slice(0, colon) };
        else test = { type: 'name', name: colon > 0 ? nm.slice(colon + 1) : nm, prefix: colon > 0 ? nm.slice(0, colon) : null };
      } else throw syntaxError('The string \'' + src + '\' is not a valid XPath expression.');
      var preds = [];
      while (isOp('[')) { pos++; preds.push(orExpr()); expect(']'); }
      return { axis: axis, test: test, preds: preds };
    }
    var ast = orExpr();
    if (pos !== toks.length) throw syntaxError('The string \'' + src + '\' is not a valid XPath expression.');
    return ast;
  }
  var DESC_OR_SELF = { axis: 'descendant-or-self', test: { type: 'node' }, preds: [] };

  // ---- nodes ----------------------------------------------------------------------------
  function attrsOf(el) {
    if (!el || el.nodeType !== 1 || !el.attributes) return [];
    var out = [];
    for (var i = 0; i < el.attributes.length; i++) out.push(el.attributes[i]);
    return out;
  }
  function kids(n) {
    var out = [];
    if (n.nodeType === 9) {
      // The document's doctype is a plain object here with no sibling links: take the
      // child list, and make sure the root element is in it.
      var cn = n.childNodes;
      if (cn) for (var i = 0; i < cn.length; i++) out.push(cn[i]);
      if (n.documentElement && out.indexOf(n.documentElement) < 0) out.push(n.documentElement);
      return out;
    }
    for (var c = n.firstChild; c; c = c.nextSibling) out.push(c);
    return out;
  }
  function parentOf(n) { if (n.nodeType === 2) return n.ownerElement || null; return n.parentNode || null; }
  function descendants(n, out) { var k = kids(n); for (var i = 0; i < k.length; i++) { out.push(k[i]); descendants(k[i], out); } return out; }
  function rootOf(n) { var r = n; for (var p = parentOf(r); p; p = parentOf(r)) r = p; return r; }
  function lname(n) {
    if (n.nodeType === 1) return (n.localName || n.nodeName || '').toLowerCase() === (n.localName || '') ? n.localName : (n.localName || n.nodeName).toLowerCase();
    if (n.nodeType === 2) return n.localName || n.name;
    if (n.nodeType === 7) return n.target || n.nodeName;
    return '';
  }
  function qname(n) {
    if (n.nodeType === 1) return n.namespaceURI === 'http://www.w3.org/1999/xhtml' || !n.namespaceURI ? String(n.localName || n.nodeName).toLowerCase() : n.nodeName;
    if (n.nodeType === 2) return n.name;
    if (n.nodeType === 7) return n.target || n.nodeName;
    return '';
  }
  function axisNodes(n, axis) {
    var out = [], p, c;
    switch (axis) {
      case 'child': return n.nodeType === 2 ? [] : kids(n);
      case 'descendant': return n.nodeType === 2 ? [] : descendants(n, []);
      case 'descendant-or-self': out.push(n); return n.nodeType === 2 ? out : descendants(n, out);
      case 'self': return [n];
      case 'parent': p = parentOf(n); return p ? [p] : [];
      case 'ancestor': for (p = parentOf(n); p; p = parentOf(p)) out.push(p); return out;
      case 'ancestor-or-self': out.push(n); for (p = parentOf(n); p; p = parentOf(p)) out.push(p); return out;
      case 'attribute': return attrsOf(n);
      case 'following-sibling': if (n.nodeType === 2) return []; for (c = n.nextSibling; c; c = c.nextSibling) out.push(c); return out;
      case 'preceding-sibling': if (n.nodeType === 2) return []; for (c = n.previousSibling; c; c = c.previousSibling) out.push(c); return out;
      case 'following': {
        var start = n.nodeType === 2 ? n.ownerElement : n;
        if (!start) return out;
        if (n.nodeType === 2) descendants(start, out);
        for (var a = start; a; a = parentOf(a)) for (c = a.nextSibling; c; c = c.nextSibling) { out.push(c); descendants(c, out); }
        return out;
      }
      case 'preceding': {
        var s2 = n.nodeType === 2 ? n.ownerElement : n;
        if (!s2) return out;
        var anc = [];
        for (p = parentOf(s2); p; p = parentOf(p)) anc.push(p);
        var all = descendants(rootOf(s2), []);
        for (var i = 0; i < all.length && all[i] !== s2; i++) if (anc.indexOf(all[i]) < 0) out.push(all[i]);
        return out.reverse();
      }
      case 'namespace': return [];
    }
    return out;
  }
  var REVERSE = { ancestor: 1, 'ancestor-or-self': 1, preceding: 1, 'preceding-sibling': 1 };
  function matches(n, test, axis) {
    var principal = axis === 'attribute' ? 2 : 1;
    switch (test.type) {
      case 'node': return true;
      case 'text': return n.nodeType === 3 || n.nodeType === 4;
      case 'comment': return n.nodeType === 8;
      case 'processing-instruction': return n.nodeType === 7 && (test.lit === null || lname(n) === test.lit);
      case 'any': return n.nodeType === principal;
      case 'prefix': return n.nodeType === principal;
      case 'name': {
        if (n.nodeType !== principal) return false;
        var nm = lname(n);
        // HTML elements and attributes match names case-insensitively (DOM XPath in HTML).
        var html = n.nodeType === 2 || !n.namespaceURI || n.namespaceURI === 'http://www.w3.org/1999/xhtml';
        return html ? String(nm).toLowerCase() === test.name.toLowerCase() : nm === test.name;
      }
    }
    return false;
  }

  // Document order: positions along a walk of the tree that holds the nodes.
  function docOrder(nodes) {
    if (nodes.length < 2) return nodes;
    var seen = [], uniq = [];
    for (var i = 0; i < nodes.length; i++) if (seen.indexOf(nodes[i]) < 0) { seen.push(nodes[i]); uniq.push(nodes[i]); }
    if (uniq.length < 2) return uniq;
    var order = new Map(), k = 0;
    var roots = [];
    uniq.forEach(function (n) { var r = rootOf(n); if (roots.indexOf(r) < 0) roots.push(r); });
    roots.forEach(function (r) {
      (function walk(n) {
        order.set(n, k++);
        attrsOf(n).forEach(function (a) { order.set(a, k++); });
        kids(n).forEach(walk);
      })(r);
    });
    function key(n) { if (order.has(n)) return order.get(n); if (n.nodeType === 2 && n.ownerElement && order.has(n.ownerElement)) return order.get(n.ownerElement) + 0.5; return k + 1; }
    return uniq.sort(function (a, b) { return key(a) - key(b); });
  }
  // Attribute nodes made afresh on each read are the same attribute when owner and name match.
  function sameNode(a, b) { return a === b || (a && b && a.nodeType === 2 && b.nodeType === 2 && a.ownerElement === b.ownerElement && a.name === b.name); }
  function dedupe(nodes) { var out = []; nodes.forEach(function (n) { for (var i = 0; i < out.length; i++) if (sameNode(out[i], n)) return; out.push(n); }); return out; }

  // ---- values ---------------------------------------------------------------------------
  function isNodeSet(v) { return Array.isArray(v); }
  function strValue(n) {
    if (n.nodeType === 1 || n.nodeType === 9 || n.nodeType === 11) {
      var s = '';
      (function walk(x) { for (var c = x.firstChild; c; c = c.nextSibling) { if (c.nodeType === 3 || c.nodeType === 4) s += c.data; else if (c.nodeType === 1) walk(c); } })(n.nodeType === 9 ? (n.documentElement || n) : n);
      return s;
    }
    if (n.nodeType === 2) return n.value;
    return n.nodeValue == null ? '' : String(n.nodeValue);
  }
  function toStr(v) {
    if (isNodeSet(v)) return v.length ? strValue(v[0]) : '';
    if (typeof v === 'number') { if (isNaN(v)) return 'NaN'; if (v === Infinity) return 'Infinity'; if (v === -Infinity) return '-Infinity'; if (v === 0) return '0'; return String(v); }
    if (typeof v === 'boolean') return v ? 'true' : 'false';
    return String(v);
  }
  function toNum(v) {
    if (typeof v === 'number') return v;
    if (typeof v === 'boolean') return v ? 1 : 0;
    var s = toStr(v).trim();
    return /^-?([0-9]+(\.[0-9]*)?|\.[0-9]+)$/.test(s) ? parseFloat(s) : NaN;
  }
  function toBool(v) { if (isNodeSet(v)) return v.length > 0; if (typeof v === 'number') return v !== 0 && !isNaN(v); if (typeof v === 'boolean') return v; return String(v).length > 0; }
  function compare(op, a, b) {
    function cmpAtoms(x, y) {
      if (op === '=' || op === '!=') {
        var eq;
        if (typeof x === 'boolean' || typeof y === 'boolean') eq = toBool(x) === toBool(y);
        else if (typeof x === 'number' || typeof y === 'number') eq = toNum(x) === toNum(y);
        else eq = toStr(x) === toStr(y);
        return op === '=' ? eq : !eq;
      }
      var p = toNum(x), q = toNum(y);
      return op === '<' ? p < q : op === '>' ? p > q : op === '<=' ? p <= q : p >= q;
    }
    if (isNodeSet(a) && isNodeSet(b)) { for (var i = 0; i < a.length; i++) for (var j = 0; j < b.length; j++) if (cmpAtoms(strValue(a[i]), strValue(b[j]))) return true; return false; }
    if (isNodeSet(a)) { if (typeof b === 'boolean') return cmpAtoms(toBool(a), b); for (var m = 0; m < a.length; m++) if (cmpAtoms(typeof b === 'number' ? toNum(strValue(a[m])) : strValue(a[m]), b)) return true; return false; }
    if (isNodeSet(b)) { if (typeof a === 'boolean') return cmpAtoms(a, toBool(b)); for (var k = 0; k < b.length; k++) if (cmpAtoms(a, typeof a === 'number' ? toNum(strValue(b[k])) : strValue(b[k]))) return true; return false; }
    return cmpAtoms(a, b);
  }

  // ---- functions ------------------------------------------------------------------------
  function argOrCtx(args, ctx, i) { return args.length > i ? args[i] : [ctx.node]; }
  var FUNCS = {
    last: function (ctx) { return ctx.size; },
    position: function (ctx) { return ctx.pos; },
    count: function (ctx, a) { if (!isNodeSet(a[0])) throw new TypeError('count() needs a node-set'); return a[0].length; },
    'local-name': function (ctx, a) { var s = argOrCtx(a, ctx, 0); return s.length ? lname(docOrder(s.slice())[0]) || '' : ''; },
    'namespace-uri': function (ctx, a) { var s = argOrCtx(a, ctx, 0); return s.length ? (docOrder(s.slice())[0].namespaceURI || '') : ''; },
    name: function (ctx, a) { var s = argOrCtx(a, ctx, 0); return s.length ? qname(docOrder(s.slice())[0]) || '' : ''; },
    id: function (ctx, a) {
      var ids = isNodeSet(a[0]) ? a[0].map(strValue).join(' ') : toStr(a[0]);
      var d = ctx.node.nodeType === 9 ? ctx.node : ctx.node.ownerDocument || doc, out = [];
      ids.split(/\s+/).forEach(function (id) { if (id) { var e = d.getElementById(id); if (e && out.indexOf(e) < 0) out.push(e); } });
      return docOrder(out);
    },
    string: function (ctx, a) { return toStr(argOrCtx(a, ctx, 0)); },
    concat: function (ctx, a) { return a.map(toStr).join(''); },
    'starts-with': function (ctx, a) { return toStr(a[0]).indexOf(toStr(a[1])) === 0; },
    contains: function (ctx, a) { return toStr(a[0]).indexOf(toStr(a[1])) >= 0; },
    'substring-before': function (ctx, a) { var s = toStr(a[0]), t = toStr(a[1]), i = s.indexOf(t); return i < 0 ? '' : s.slice(0, i); },
    'substring-after': function (ctx, a) { var s = toStr(a[0]), t = toStr(a[1]), i = s.indexOf(t); return i < 0 ? '' : s.slice(i + t.length); },
    substring: function (ctx, a) {
      var s = toStr(a[0]), st = Math.round(toNum(a[1])), len = a.length > 2 ? Math.round(toNum(a[2])) : Infinity, out = '';
      var chars = Array.from(s);
      for (var i = 0; i < chars.length; i++) { var p = i + 1; if (p >= st && p < st + len) out += chars[i]; }
      return out;
    },
    'string-length': function (ctx, a) { return Array.from(toStr(argOrCtx(a, ctx, 0))).length; },
    'normalize-space': function (ctx, a) { return toStr(argOrCtx(a, ctx, 0)).replace(/[ \t\r\n]+/g, ' ').replace(/^ | $/g, ''); },
    translate: function (ctx, a) {
      var s = toStr(a[0]), from = Array.from(toStr(a[1])), to = Array.from(toStr(a[2]));
      return Array.from(s).map(function (c) { var i = from.indexOf(c); return i < 0 ? c : (i < to.length ? to[i] : ''); }).join('');
    },
    boolean: function (ctx, a) { return toBool(a[0]); },
    not: function (ctx, a) { return !toBool(a[0]); },
    'true': function () { return true; },
    'false': function () { return false; },
    lang: function (ctx, a) {
      var want = toStr(a[0]).toLowerCase();
      for (var n = ctx.node; n; n = parentOf(n)) {
        if (n.nodeType === 1 && n.hasAttribute && n.hasAttribute('lang')) { var l = n.getAttribute('lang').toLowerCase(); return l === want || l.indexOf(want + '-') === 0; }
      }
      return false;
    },
    number: function (ctx, a) { return toNum(argOrCtx(a, ctx, 0)); },
    sum: function (ctx, a) { return a[0].reduce(function (s, n) { return s + toNum(strValue(n)); }, 0); },
    floor: function (ctx, a) { return Math.floor(toNum(a[0])); },
    ceiling: function (ctx, a) { return Math.ceil(toNum(a[0])); },
    round: function (ctx, a) { var x = toNum(a[0]); return isNaN(x) || !isFinite(x) ? x : Math.floor(x + 0.5); }
  };

  // ---- evaluation -----------------------------------------------------------------------
  function evalExpr(e, ctx) {
    switch (e.k) {
      case 'lit': return e.v;
      case 'or': return toBool(evalExpr(e.a, ctx)) || toBool(evalExpr(e.b, ctx));
      case 'and': return toBool(evalExpr(e.a, ctx)) && toBool(evalExpr(e.b, ctx));
      case 'cmp': return compare(e.op, evalExpr(e.a, ctx), evalExpr(e.b, ctx));
      case 'arith': {
        var x = toNum(evalExpr(e.a, ctx)), y = toNum(evalExpr(e.b, ctx));
        return e.op === '+' ? x + y : e.op === '-' ? x - y : e.op === '*' ? x * y : e.op === 'div' ? x / y : x % y;
      }
      case 'neg': return -toNum(evalExpr(e.a, ctx));
      case 'union': {
        var a = evalExpr(e.a, ctx), b = evalExpr(e.b, ctx);
        if (!isNodeSet(a) || !isNodeSet(b)) throw new TypeError('The | operator needs node-sets');
        return docOrder(dedupe(a.concat(b)));
      }
      case 'call': return FUNCS[e.f](ctx, e.args.map(function (x) { return evalExpr(x, ctx); }));
      case 'filter': {
        var set = evalExpr(e.e, ctx);
        if (!isNodeSet(set)) throw new TypeError('A predicate needs a node-set');
        set = docOrder(set);
        e.preds.forEach(function (p) { set = applyPred(set, p); });
        return set;
      }
      case 'path': {
        var nodes;
        if (e.from) { nodes = evalExpr(e.from, ctx); if (!isNodeSet(nodes)) throw new TypeError('A path needs a node-set'); }
        else if (e.abs) { var r = rootOf(ctx.node); nodes = [r]; }
        else nodes = [ctx.node];
        e.steps.forEach(function (st) { nodes = applyStep(nodes, st); });
        return nodes;
      }
    }
    throw new TypeError('bad XPath expression');
  }
  function applyPred(set, p) {
    var out = [];
    for (var i = 0; i < set.length; i++) {
      var v = evalExpr(p, { node: set[i], pos: i + 1, size: set.length });
      if (typeof v === 'number' ? v === i + 1 : toBool(v)) out.push(set[i]);
    }
    return out;
  }
  function applyStep(nodes, st) {
    var result = [];
    for (var i = 0; i < nodes.length; i++) {
      var cand = axisNodes(nodes[i], st.axis).filter(function (n) { return matches(n, st.test, st.axis); });
      // Predicates count positions along the axis (reverse axes count backwards).
      st.preds.forEach(function (p) { cand = applyPred(cand, p); });
      for (var j = 0; j < cand.length; j++) result.push(cand[j]);
    }
    if (nodes.length > 1 || REVERSE[st.axis] || st.axis === 'attribute') return docOrder(dedupe(result));
    return result;
  }

  // ---- DOM interfaces -------------------------------------------------------------------
  function XPathResult() { throw new TypeError('Illegal constructor'); }
  var TYPES = { ANY_TYPE: 0, NUMBER_TYPE: 1, STRING_TYPE: 2, BOOLEAN_TYPE: 3, UNORDERED_NODE_ITERATOR_TYPE: 4,
    ORDERED_NODE_ITERATOR_TYPE: 5, UNORDERED_NODE_SNAPSHOT_TYPE: 6, ORDERED_NODE_SNAPSHOT_TYPE: 7,
    ANY_UNORDERED_NODE_TYPE: 8, FIRST_ORDERED_NODE_TYPE: 9 };
  Object.keys(TYPES).forEach(function (k) {
    Object.defineProperty(XPathResult, k, { value: TYPES[k], enumerable: true });
    Object.defineProperty(XPathResult.prototype, k, { value: TYPES[k], enumerable: true });
  });
  var RP = XPathResult.prototype;
  function invalidState(msg) { try { return new g.DOMException(msg, 'InvalidStateError'); } catch (_) { return new TypeError(msg); } }
  function typeErr(msg) { return new TypeError(msg); }
  function makeResult(value, type) {
    var r = Object.create(RP), st = { type: type, i: 0 };
    if (type === 0) type = isNodeSet(value) ? 4 : typeof value === 'number' ? 1 : typeof value === 'boolean' ? 3 : 2;
    st.type = type;
    if (type === 1) st.num = toNum(value);
    else if (type === 2) st.str = toStr(value);
    else if (type === 3) st.bool = toBool(value);
    else {
      if (!isNodeSet(value)) throw typeErr("Failed to execute 'evaluate' on 'Document': The result is not a node set, and therefore cannot be converted to the desired type.");
      st.nodes = docOrder(value.slice());
    }
    Object.defineProperty(r, '__xp', { value: st });
    return r;
  }
  function S(r) { if (!r || !r.__xp) throw new TypeError('Illegal invocation'); return r.__xp; }
  function getter(name, fn) { Object.defineProperty(RP, name, { get: fn, enumerable: true, configurable: true }); }
  getter('resultType', function () { return S(this).type; });
  getter('numberValue', function () { var s = S(this); if (s.type !== 1) throw typeErr("Failed to read the 'numberValue' property from 'XPathResult': The result type is not a number."); return s.num; });
  getter('stringValue', function () { var s = S(this); if (s.type !== 2) throw typeErr("Failed to read the 'stringValue' property from 'XPathResult': The result type is not a string."); return s.str; });
  getter('booleanValue', function () { var s = S(this); if (s.type !== 3) throw typeErr("Failed to read the 'booleanValue' property from 'XPathResult': The result type is not a boolean."); return s.bool; });
  getter('singleNodeValue', function () { var s = S(this); if (s.type !== 8 && s.type !== 9) throw typeErr("Failed to read the 'singleNodeValue' property from 'XPathResult': The result type is not a single node."); return s.nodes[0] || null; });
  getter('invalidIteratorState', function () { return false; });
  getter('snapshotLength', function () { var s = S(this); if (s.type !== 6 && s.type !== 7) throw typeErr("Failed to read the 'snapshotLength' property from 'XPathResult': The result type is not a snapshot."); return s.nodes.length; });
  Object.defineProperty(RP, 'iterateNext', { value: function () { var s = S(this); if (s.type !== 4 && s.type !== 5) throw typeErr("Failed to execute 'iterateNext' on 'XPathResult': The result type is not an iterator."); return s.nodes[s.i++] || null; }, writable: true, configurable: true });
  Object.defineProperty(RP, 'snapshotItem', { value: function (i) { var s = S(this); if (s.type !== 6 && s.type !== 7) throw typeErr("Failed to execute 'snapshotItem' on 'XPathResult': The result type is not a snapshot."); return s.nodes[i >>> 0] || null; }, writable: true, configurable: true });
  void invalidState;

  function XPathExpression() { throw new TypeError('Illegal constructor'); }
  function makeExpression(src) {
    var e = Object.create(XPathExpression.prototype);
    Object.defineProperty(e, '__ast', { value: parse(String(src)) });
    return e;
  }
  Object.defineProperty(XPathExpression.prototype, 'evaluate', {
    value: function (contextNode, type) {
      if (!contextNode || typeof contextNode.nodeType !== 'number') throw new TypeError("Failed to execute 'evaluate' on 'XPathExpression': parameter 1 is not of type 'Node'.");
      var v = evalExpr(this.__ast, { node: contextNode, pos: 1, size: 1 });
      return makeResult(v, (type >>> 0) || 0);
    }, writable: true, configurable: true
  });

  function XPathEvaluator() { if (!(this instanceof XPathEvaluator)) throw new TypeError("Failed to construct 'XPathEvaluator': Please use the 'new' operator."); }
  function nsResolver(node) { return { lookupNamespaceURI: function (p) { return node && node.lookupNamespaceURI ? node.lookupNamespaceURI(p) : null; } }; }
  var methods = {
    createExpression: function (expr) { return makeExpression(expr); },
    createNSResolver: function (node) { return node && node.lookupNamespaceURI ? node : nsResolver(node); },
    evaluate: function (expr, contextNode, resolver, type) {
      if (contextNode === undefined || contextNode === null) contextNode = doc;
      return makeExpression(expr).evaluate(contextNode, type);
    }
  };
  Object.keys(methods).forEach(function (k) {
    Object.defineProperty(XPathEvaluator.prototype, k, { value: methods[k], writable: true, configurable: true });
    var D = g.Document && g.Document.prototype;
    if (D && !Object.prototype.hasOwnProperty.call(D, k)) Object.defineProperty(D, k, { value: methods[k], writable: true, configurable: true });
    if (typeof doc[k] !== 'function') Object.defineProperty(doc, k, { value: methods[k], writable: true, configurable: true });
  });
  [['XPathResult', XPathResult], ['XPathExpression', XPathExpression], ['XPathEvaluator', XPathEvaluator]].forEach(function (p) {
    Object.defineProperty(g, p[0], { value: p[1], writable: true, configurable: true });
  });
})(globalThis);
