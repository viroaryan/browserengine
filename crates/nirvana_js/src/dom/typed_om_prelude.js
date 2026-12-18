// CSS Typed OM 1: numeric values. `CSSUnitValue` (a number with a unit), the math values
// (`CSSMathSum`, `CSSMathProduct`, `CSSMathNegate`, `CSSMathInvert`, `CSSMathMin`,
// `CSSMathMax`), their arithmetic (`add`, `sub`, `mul`, `div`, `min`, `max`, `equals`,
// `to`, `toSum`, `type`), `CSSNumericValue.parse` and the `CSS.px()`-style factories.
// Scroll-driven animations report their times as `CSSUnitValue` percentages.
(function (g) {
  'use strict';
  if (typeof g.CSSUnitValue === 'function') return;

  function def(o, k, v) { Object.defineProperty(o, k, { value: v, writable: true, configurable: true, enumerable: false }); }
  function acc(o, k, get, set) { Object.defineProperty(o, k, { get: get, set: set, configurable: true, enumerable: true }); }

  // ---------------------------------------------------------------------------------
  // Units
  // ---------------------------------------------------------------------------------

  // Each unit's base type and, for a unit with a fixed ratio to its canonical unit,
  // how many canonical units one of it is.
  var UNITS = {};
  function unitGroup(type, canonical, table) {
    for (var u in table) UNITS[u] = { type: type, canonical: canonical, factor: table[u] };
  }
  unitGroup('length', 'px', { px: 1, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6, 'in': 96, pt: 96 / 72, pc: 16 });
  ['em', 'rem', 'ex', 'rex', 'cap', 'rcap', 'ch', 'rch', 'ic', 'ric', 'lh', 'rlh',
   'vw', 'vh', 'vi', 'vb', 'vmin', 'vmax',
   'svw', 'svh', 'svi', 'svb', 'svmin', 'svmax',
   'lvw', 'lvh', 'lvi', 'lvb', 'lvmin', 'lvmax',
   'dvw', 'dvh', 'dvi', 'dvb', 'dvmin', 'dvmax',
   'cqw', 'cqh', 'cqi', 'cqb', 'cqmin', 'cqmax'].forEach(function (u) { UNITS[u] = { type: 'length', canonical: u, factor: 1 }; });
  unitGroup('angle', 'deg', { deg: 1, rad: 180 / Math.PI, grad: 0.9, turn: 360 });
  unitGroup('time', 's', { s: 1, ms: 0.001 });
  unitGroup('frequency', 'hz', { hz: 1, khz: 1000 });
  unitGroup('resolution', 'dppx', { dppx: 1, x: 1, dpi: 1 / 96, dpcm: 2.54 / 96 });
  UNITS.fr = { type: 'flex', canonical: 'fr', factor: 1 };
  UNITS.percent = { type: 'percent', canonical: 'percent', factor: 1 };
  UNITS.number = { type: null, canonical: 'number', factor: 1 };

  function normUnit(unit) {
    var u = String(unit);
    if (u === '%') u = 'percent';
    u = u.toLowerCase();
    return Object.prototype.hasOwnProperty.call(UNITS, u) ? u : null;
  }
  function unitText(unit) { return unit === 'percent' ? '%' : unit === 'number' ? '' : unit; }
  function numText(v) {
    if (v === Infinity) return 'infinity';
    if (v === -Infinity) return '-infinity';
    if (v !== v) return 'NaN';
    if (Object.is(v, -0)) return '0';
    return String(Number(v.toPrecision(15)) === v ? v : Number(v.toPrecision(15)));
  }

  // Types (CSS Typed OM 1 §4.1): a map from base type to power, and a percent hint.
  function typeOfUnit(unit) {
    var t = {};
    var base = UNITS[unit].type;
    if (base) t[base] = 1;
    return t;
  }
  var BASES = ['length', 'angle', 'time', 'frequency', 'resolution', 'flex', 'percent'];
  function cleanType(t) {
    var out = {};
    BASES.forEach(function (b) { if (t[b]) out[b] = t[b]; });
    if (t.percentHint) out.percentHint = t.percentHint;
    return out;
  }
  function sameType(a, b) {
    for (var i = 0; i < BASES.length; i++) {
      var k = BASES[i];
      if ((a[k] || 0) !== (b[k] || 0)) return false;
    }
    return true;
  }
  // Adding two types (§4.1.2): equal types add; a percent and another type unify by
  // hinting the percent as that type.
  function addTypes(a, b) {
    if (a.percentHint && b.percentHint && a.percentHint !== b.percentHint) return null;
    var hint = a.percentHint || b.percentHint;
    var A = Object.assign({}, a), B = Object.assign({}, b);
    if (hint) {
      if (A.percent) { A[hint] = (A[hint] || 0) + A.percent; delete A.percent; }
      if (B.percent) { B[hint] = (B[hint] || 0) + B.percent; delete B.percent; }
    }
    if (sameType(A, B)) { var r = cleanType(A); if (hint) r.percentHint = hint; return r; }
    // One side is a pure percent and the other a single other type: hint the percent.
    function single(t) { var ks = BASES.filter(function (k) { return t[k]; }); return ks.length === 1 && t[ks[0]] === 1 ? ks[0] : null; }
    var sa = single(A), sb = single(B);
    function hinted(base) { var t = { percentHint: base }; t[base] = 1; return t; }
    if (sa === 'percent' && sb && sb !== 'percent') return hinted(sb);
    if (sb === 'percent' && sa && sa !== 'percent') return hinted(sa);
    return null;
  }
  function multiplyTypes(a, b) {
    if (a.percentHint && b.percentHint && a.percentHint !== b.percentHint) return null;
    var out = {};
    BASES.forEach(function (k) { var p = (a[k] || 0) + (b[k] || 0); if (p) out[k] = p; });
    var hint = a.percentHint || b.percentHint;
    if (hint) out.percentHint = hint;
    return out;
  }
  function invertType(t) {
    var out = {};
    BASES.forEach(function (k) { if (t[k]) out[k] = -t[k]; });
    if (t.percentHint) out.percentHint = t.percentHint;
    return out;
  }

  // ---------------------------------------------------------------------------------
  // Classes
  // ---------------------------------------------------------------------------------

  // WebIDL `double`: converted with ToNumber, and a non-finite result is a TypeError.
  function toDouble(v) {
    var n = Number(v);
    if (!isFinite(n)) throw new TypeError('The provided double value is non-finite.');
    return n;
  }
  function illegal() { throw new TypeError('Illegal constructor'); }
  function CSSStyleValue() { illegal(); }
  def(CSSStyleValue.prototype, 'toString', function () { return this.__text ? this.__text() : ''; });
  function CSSNumericValue() { illegal(); }
  CSSNumericValue.prototype = Object.create(CSSStyleValue.prototype);
  def(CSSNumericValue.prototype, 'constructor', CSSNumericValue);
  function CSSMathValue() { illegal(); }
  CSSMathValue.prototype = Object.create(CSSNumericValue.prototype);
  def(CSSMathValue.prototype, 'constructor', CSSMathValue);

  function CSSUnitValue(value, unit) {
    if (!(this instanceof CSSUnitValue)) throw new TypeError("Failed to construct 'CSSUnitValue': Please use the 'new' operator");
    var u = normUnit(unit);
    if (u === null) throw new TypeError("Failed to construct 'CSSUnitValue': Invalid unit: " + unit);
    def(this, '__v', toDouble(value));
    def(this, '__u', u);
  }
  CSSUnitValue.prototype = Object.create(CSSNumericValue.prototype);
  def(CSSUnitValue.prototype, 'constructor', CSSUnitValue);
  acc(CSSUnitValue.prototype, 'value', function () { return this.__v; }, function (v) { this.__v = toDouble(v); });
  acc(CSSUnitValue.prototype, 'unit', function () { return this.__u; });
  def(CSSUnitValue.prototype, '__text', function (nested) {
    var t = numText(this.__v) + unitText(this.__u);
    return t;
  });

  function CSSNumericArray(values) {
    var self = this;
    def(self, '__values', values.slice());
    for (var i = 0; i < values.length; i++) Object.defineProperty(self, i, { value: values[i], enumerable: true, configurable: true });
  }
  acc(CSSNumericArray.prototype, 'length', function () { return this.__values.length; });
  if (typeof Symbol !== 'undefined' && Symbol.iterator) {
    def(CSSNumericArray.prototype, Symbol.iterator, function () { return this.__values[Symbol.iterator](); });
  }
  def(CSSNumericArray.prototype, 'forEach', function (fn, thisArg) { this.__values.forEach(fn, thisArg); });
  def(CSSNumericArray.prototype, 'entries', function () { return this.__values.entries(); });
  def(CSSNumericArray.prototype, 'keys', function () { return this.__values.keys(); });
  def(CSSNumericArray.prototype, 'values', function () { return this.__values.values(); });

  function rectify(v) {
    if (v instanceof CSSNumericValue) return v;
    if (typeof v === 'number') return new CSSUnitValue(v, 'number');
    throw new TypeError('The value provided is not a CSSNumericValue or number');
  }

  function mathClass(name, op, isList) {
    var C = function (a) {
      if (!(this instanceof C)) throw new TypeError("Failed to construct '" + name + "': Please use the 'new' operator");
      if (isList) {
        var vals = Array.prototype.map.call(arguments, rectify);
        if (!vals.length) throw new SyntaxError("Failed to construct '" + name + "': Must specify at least one argument.");
        var t = typeOfValue(vals[0]);
        for (var i = 1; i < vals.length && t; i++) {
          t = op === 'product' ? multiplyTypes(t, typeOfValue(vals[i])) : addTypes(t, typeOfValue(vals[i]));
        }
        if (!t) throw new TypeError("Failed to construct '" + name + "': Incompatible types");
        def(this, '__values', new CSSNumericArray(vals));
      } else {
        def(this, '__value', rectify(a));
      }
    };
    Object.defineProperty(C, 'name', { value: name });
    C.prototype = Object.create(CSSMathValue.prototype);
    def(C.prototype, 'constructor', C);
    acc(C.prototype, 'operator', function () { return op; });
    if (isList) acc(C.prototype, 'values', function () { return this.__values; });
    else acc(C.prototype, 'value', function () { return this.__value; });
    def(C.prototype, '__text', function (nested) { return mathText(this, nested); });
    return C;
  }
  var CSSMathSum = mathClass('CSSMathSum', 'sum', true);
  var CSSMathProduct = mathClass('CSSMathProduct', 'product', true);
  var CSSMathMin = mathClass('CSSMathMin', 'min', true);
  var CSSMathMax = mathClass('CSSMathMax', 'max', true);
  var CSSMathNegate = mathClass('CSSMathNegate', 'negate', false);
  var CSSMathInvert = mathClass('CSSMathInvert', 'invert', false);

  function listOf(v) { return v.__values.__values; }

  // Serialization (CSS Typed OM 1 §6.7): a top-level math value is wrapped in calc(),
  // nested sums and products in parentheses.
  function mathText(v, nested) {
    var op = v.operator;
    var open = nested ? '(' : 'calc(';
    if (op === 'min' || op === 'max') {
      return op + '(' + listOf(v).map(function (x) { return inner(x); }).join(', ') + ')';
    }
    if (op === 'negate') return open + '-' + inner(v.value, true) + ')';
    if (op === 'invert') return open + '1 / ' + inner(v.value, true) + ')';
    var vals = listOf(v);
    var out = inner(vals[0], true);
    for (var i = 1; i < vals.length; i++) {
      var x = vals[i];
      if (op === 'sum') {
        if (x instanceof CSSMathNegate) out += ' - ' + inner(x.value, true);
        else out += ' + ' + inner(x, true);
      } else {
        if (x instanceof CSSMathInvert) out += ' / ' + inner(x.value, true);
        else out += ' * ' + inner(x, true);
      }
    }
    return open + out + ')';
  }
  function inner(v, nested) {
    if (v instanceof CSSUnitValue) return v.__text();
    if (v.operator === 'min' || v.operator === 'max') return mathText(v, false);
    return mathText(v, true);
  }

  function typeOfValue(v) {
    if (v instanceof CSSUnitValue) return typeOfUnit(v.unit);
    var op = v.operator;
    if (op === 'negate') return typeOfValue(v.value);
    if (op === 'invert') return invertType(typeOfValue(v.value));
    var vals = listOf(v), t = typeOfValue(vals[0]);
    for (var i = 1; i < vals.length && t; i++) t = op === 'product' ? multiplyTypes(t, typeOfValue(vals[i])) : addTypes(t, typeOfValue(vals[i]));
    return t || {};
  }

  // ---------------------------------------------------------------------------------
  // Arithmetic
  // ---------------------------------------------------------------------------------

  var NP = CSSNumericValue.prototype;
  function allUnits(list) { return list.every(function (x) { return x instanceof CSSUnitValue; }); }

  def(NP, 'add', function () {
    var vals = [this].concat(Array.prototype.map.call(arguments, rectify));
    if (allUnits(vals) && vals.every(function (x) { return x.unit === vals[0].unit; })) {
      return new CSSUnitValue(vals.reduce(function (s, x) { return s + x.value; }, 0), vals[0].unit);
    }
    var flat = [];
    vals.forEach(function (x) { if (x instanceof CSSMathSum) flat.push.apply(flat, listOf(x)); else flat.push(x); });
    return construct(CSSMathSum, flat);
  });
  def(NP, 'sub', function () {
    var negated = Array.prototype.map.call(arguments, function (v) { return negate(rectify(v)); });
    return NP.add.apply(this, negated);
  });
  def(NP, 'mul', function () {
    var vals = [this].concat(Array.prototype.map.call(arguments, rectify));
    if (allUnits(vals)) {
      var others = vals.filter(function (x) { return x.unit !== 'number'; });
      if (others.length <= 1) {
        return new CSSUnitValue(vals.reduce(function (p, x) { return p * x.value; }, 1), others.length ? others[0].unit : 'number');
      }
    }
    var flat = [];
    vals.forEach(function (x) { if (x instanceof CSSMathProduct) flat.push.apply(flat, listOf(x)); else flat.push(x); });
    return construct(CSSMathProduct, flat);
  });
  def(NP, 'div', function () {
    var inverted = Array.prototype.map.call(arguments, function (v) { return invert(rectify(v)); });
    return NP.mul.apply(this, inverted);
  });
  function minmax(C, pick) {
    return function () {
      var vals = [this].concat(Array.prototype.map.call(arguments, rectify));
      if (allUnits(vals) && vals.every(function (x) { return x.unit === vals[0].unit; })) {
        return new CSSUnitValue(pick.apply(null, vals.map(function (x) { return x.value; })), vals[0].unit);
      }
      return construct(C, vals);
    };
  }
  def(NP, 'min', minmax(CSSMathMin, Math.min));
  def(NP, 'max', minmax(CSSMathMax, Math.max));
  function negate(v) {
    if (v instanceof CSSUnitValue) return new CSSUnitValue(-v.value, v.unit);
    if (v instanceof CSSMathNegate) return v.value;
    return new CSSMathNegate(v);
  }
  function invert(v) {
    if (v instanceof CSSUnitValue && v.unit === 'number') {
      if (v.value === 0) throw new RangeError('Division by zero');
      return new CSSUnitValue(1 / v.value, 'number');
    }
    if (v instanceof CSSMathInvert) return v.value;
    return new CSSMathInvert(v);
  }
  function construct(C, list) {
    var o = Object.create(C.prototype);
    C.apply(o, list);
    return o;
  }

  function equal(a, b) {
    if (a instanceof CSSUnitValue) return b instanceof CSSUnitValue && a.unit === b.unit && a.value === b.value;
    if (b instanceof CSSUnitValue || a.constructor !== b.constructor) return false;
    if (a.operator === 'negate' || a.operator === 'invert') return equal(a.value, b.value);
    var la = listOf(a), lb = listOf(b);
    if (la.length !== lb.length) return false;
    for (var i = 0; i < la.length; i++) if (!equal(la[i], lb[i])) return false;
    return true;
  }
  def(NP, 'equals', function () {
    var self = this;
    return Array.prototype.map.call(arguments, rectify).every(function (v) { return equal(self, v); });
  });

  // A sum of terms, each a value and a map unit → power (CSS Typed OM 1 §4.3 "create a
  // sum value"). `null` when a term cannot be expressed (min(), max() of mixed units).
  function sumValue(v) {
    if (v instanceof CSSUnitValue) {
      var info = UNITS[v.unit];
      var u = {};
      var value = v.value * info.factor;
      if (v.unit !== 'number') u[info.canonical] = 1;
      return [{ value: value, units: u }];
    }
    var op = v.operator;
    if (op === 'sum') {
      var out = [];
      for (var i = 0; i < listOf(v).length; i++) {
        var s = sumValue(listOf(v)[i]);
        if (!s) return null;
        s.forEach(function (term) {
          var same = out.filter(function (o) { return sameUnits(o.units, term.units); })[0];
          if (same) same.value += term.value; else out.push({ value: term.value, units: Object.assign({}, term.units) });
        });
      }
      return out;
    }
    if (op === 'negate') {
      var n = sumValue(v.value);
      return n && n.map(function (t) { return { value: -t.value, units: t.units }; });
    }
    if (op === 'product') {
      var acc2 = [{ value: 1, units: {} }];
      for (var j = 0; j < listOf(v).length; j++) {
        var other = sumValue(listOf(v)[j]);
        if (!other) return null;
        var next = [];
        acc2.forEach(function (a) {
          other.forEach(function (b) {
            var units = Object.assign({}, a.units);
            for (var k in b.units) { units[k] = (units[k] || 0) + b.units[k]; if (!units[k]) delete units[k]; }
            var same = next.filter(function (o) { return sameUnits(o.units, units); })[0];
            if (same) same.value += a.value * b.value; else next.push({ value: a.value * b.value, units: units });
          });
        });
        acc2 = next;
      }
      return acc2;
    }
    if (op === 'invert') {
      var x = sumValue(v.value);
      if (!x || x.length !== 1) return null;
      var inv = {};
      for (var key in x[0].units) inv[key] = -x[0].units[key];
      return [{ value: 1 / x[0].value, units: inv }];
    }
    if (op === 'min' || op === 'max') {
      var parts = listOf(v).map(sumValue);
      if (parts.some(function (p) { return !p || p.length !== 1; })) return null;
      if (!parts.every(function (p) { return sameUnits(p[0].units, parts[0][0].units); })) return null;
      var pick = op === 'min' ? Math.min : Math.max;
      return [{ value: pick.apply(null, parts.map(function (p) { return p[0].value; })), units: parts[0][0].units }];
    }
    return null;
  }
  function sameUnits(a, b) {
    var ka = Object.keys(a), kb = Object.keys(b);
    return ka.length === kb.length && ka.every(function (k) { return a[k] === b[k]; });
  }
  function termUnit(term) {
    var ks = Object.keys(term.units);
    if (!ks.length) return 'number';
    if (ks.length === 1 && term.units[ks[0]] === 1) return ks[0];
    return null;
  }

  def(NP, 'to', function (unit) {
    var u = normUnit(unit);
    if (u === null) throw new SyntaxError('Invalid unit: ' + unit);
    var sum = sumValue(this);
    if (!sum || sum.length !== 1) throw new TypeError('Cannot convert to ' + unit);
    var from = termUnit(sum[0]);
    if (from === null) throw new TypeError('Cannot convert to ' + unit);
    var target = UNITS[u];
    var fromCanon = from === 'number' ? 'number' : from;
    if (target.canonical !== fromCanon) throw new TypeError('Cannot convert to ' + unit);
    return new CSSUnitValue(sum[0].value / target.factor, u);
  });
  def(NP, 'toSum', function () {
    var units = Array.prototype.map.call(arguments, function (x) {
      var u = normUnit(x);
      if (u === null) throw new SyntaxError('Invalid unit: ' + x);
      return u;
    });
    var sum = sumValue(this);
    if (!sum) throw new TypeError('Cannot express as a sum');
    var terms = sum.map(function (t) {
      var u = termUnit(t);
      if (u === null) throw new TypeError('Cannot express as a sum of units');
      return new CSSUnitValue(t.value, u);
    });
    if (!units.length) {
      terms.sort(function (a, b) { return a.unit < b.unit ? -1 : a.unit > b.unit ? 1 : 0; });
      return construct(CSSMathSum, terms.length ? terms : [new CSSUnitValue(0, 'number')]);
    }
    var out = units.map(function (u) {
      var canon = UNITS[u].canonical;
      var total = 0;
      for (var i = terms.length - 1; i >= 0; i--) {
        if (terms[i].unit === canon) { total += terms[i].value; terms.splice(i, 1); }
      }
      return new CSSUnitValue(total / UNITS[u].factor, u);
    });
    if (terms.length) throw new TypeError('Value has units not in the list');
    return construct(CSSMathSum, out);
  });
  def(NP, 'type', function () { return typeOfValue(this); });

  // ---------------------------------------------------------------------------------
  // Parsing: a dimension, a number, a percentage, or calc()/min()/max() of them.
  // ---------------------------------------------------------------------------------

  function tokenize(text) {
    var out = [], i = 0, s = text;
    while (i < s.length) {
      var c = s[i];
      if (/\s/.test(c)) { out.push({ t: 'ws' }); while (i < s.length && /\s/.test(s[i])) i++; continue; }
      var m = /^[+-]?(\d+\.?\d*|\.\d+)(e[+-]?\d+)?/i.exec(s.slice(i));
      if (m && (c !== '+' && c !== '-' || !out.length || out[out.length - 1].t !== 'num' && out[out.length - 1].t !== 'close')) {
        i += m[0].length;
        var unit = /^(%|[a-z]+)/i.exec(s.slice(i));
        var u = 'number';
        if (unit) { u = normUnit(unit[0]); if (u === null) return null; i += unit[0].length; }
        out.push({ t: 'num', v: new CSSUnitValue(Number(m[0]), u) });
        continue;
      }
      var f = /^(calc|min|max)\(/i.exec(s.slice(i));
      if (f) { out.push({ t: 'fn', name: f[1].toLowerCase() }); i += f[0].length; continue; }
      if (c === '(') { out.push({ t: 'fn', name: 'paren' }); i++; continue; }
      if (c === ')') { out.push({ t: 'close' }); i++; continue; }
      if (c === ',') { out.push({ t: 'comma' }); i++; continue; }
      if ('+-*/'.indexOf(c) >= 0) { out.push({ t: 'op', v: c }); i++; continue; }
      return null;
    }
    return out;
  }
  function parseExpr(tokens) {
    var pos = 0;
    function skip() { while (pos < tokens.length && tokens[pos].t === 'ws') pos++; }
    function primary() {
      skip();
      var tk = tokens[pos];
      if (!tk) throw new SyntaxError('Unexpected end');
      if (tk.t === 'num') { pos++; return tk.v; }
      if (tk.t === 'fn') {
        pos++;
        if (tk.name === 'min' || tk.name === 'max') {
          var args = [sum()];
          skip();
          while (tokens[pos] && tokens[pos].t === 'comma') { pos++; args.push(sum()); skip(); }
          expect('close');
          return construct(tk.name === 'min' ? CSSMathMin : CSSMathMax, args);
        }
        var v = sum();
        skip();
        expect('close');
        return v;
      }
      throw new SyntaxError('Unexpected token');
    }
    function expect(t) { skip(); if (!tokens[pos] || tokens[pos].t !== t) throw new SyntaxError('Expected ' + t); pos++; }
    function product() {
      var terms = [primary()];
      for (;;) {
        // Leave the white space for sum(), which needs it around `+` and `-`.
        var mark = pos;
        skip();
        var tk = tokens[pos];
        if (!tk || tk.t !== 'op' || (tk.v !== '*' && tk.v !== '/')) { pos = mark; break; }
        pos++;
        var rhs = primary();
        terms.push(tk.v === '/' ? invert(rhs) : rhs);
      }
      return terms.length === 1 ? terms[0] : construct(CSSMathProduct, terms);
    }
    function sum() {
      var terms = [product()];
      for (;;) {
        var save = pos;
        var hadWs = tokens[pos] && tokens[pos].t === 'ws';
        skip();
        var tk = tokens[pos];
        if (!tk || tk.t !== 'op' || (tk.v !== '+' && tk.v !== '-')) { pos = save; break; }
        // `+` and `-` need white space on both sides inside calc().
        if (!hadWs || !tokens[pos + 1] || tokens[pos + 1].t !== 'ws') throw new SyntaxError('Missing white space around ' + tk.v);
        pos++;
        var rhs = product();
        terms.push(tk.v === '-' ? negate(rhs) : rhs);
      }
      return terms.length === 1 ? terms[0] : construct(CSSMathSum, terms);
    }
    skip();
    var first = tokens[pos];
    var result;
    if (first && first.t === 'num') { pos++; result = first.v; }
    else if (first && first.t === 'fn' && first.name !== 'paren') { result = primary(); }
    else throw new SyntaxError('Not a numeric value');
    skip();
    if (pos !== tokens.length) throw new SyntaxError('Trailing input');
    return result;
  }
  def(CSSNumericValue, 'parse', function (text) {
    var tokens = tokenize(String(text).trim());
    if (!tokens || !tokens.length) throw new SyntaxError("Failed to execute 'parse': Invalid CSS numeric value");
    try {
      return parseExpr(tokens);
    } catch (e) {
      throw new SyntaxError("Failed to execute 'parse': " + (e && e.message || 'Invalid CSS numeric value'));
    }
  });

  // ---------------------------------------------------------------------------------
  // Globals
  // ---------------------------------------------------------------------------------

  if (typeof g.CSS === 'undefined') g.CSS = {};
  def(g.CSS, 'number', function (v) { return new CSSUnitValue(v, 'number'); });
  def(g.CSS, 'percent', function (v) { return new CSSUnitValue(v, 'percent'); });
  Object.keys(UNITS).forEach(function (u) {
    if (u === 'number' || u === 'percent') return;
    var name = u === 'q' ? 'Q' : u === 'hz' ? 'Hz' : u === 'khz' ? 'kHz' : u;
    def(g.CSS, name, function (v) { return new CSSUnitValue(v, u); });
  });

  def(g, 'CSSStyleValue', CSSStyleValue);
  def(g, 'CSSNumericValue', CSSNumericValue);
  def(g, 'CSSUnitValue', CSSUnitValue);
  def(g, 'CSSMathValue', CSSMathValue);
  def(g, 'CSSMathSum', CSSMathSum);
  def(g, 'CSSMathProduct', CSSMathProduct);
  def(g, 'CSSMathNegate', CSSMathNegate);
  def(g, 'CSSMathInvert', CSSMathInvert);
  def(g, 'CSSMathMin', CSSMathMin);
  def(g, 'CSSMathMax', CSSMathMax);
  def(g, 'CSSNumericArray', CSSNumericArray);
})(typeof globalThis !== 'undefined' ? globalThis : this);
