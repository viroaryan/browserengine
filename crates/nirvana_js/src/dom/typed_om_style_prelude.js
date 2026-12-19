// CSS Typed OM 1: the style values beyond numbers, and the property maps.
//
// * `CSSKeywordValue`, `CSSUnparsedValue` with `CSSVariableReferenceValue`, `CSSImageValue`.
// * Transforms: `CSSTransformValue` and its components (`CSSTranslate`, `CSSRotate`,
//   `CSSScale`, `CSSSkew`, `CSSSkewX`, `CSSSkewY`, `CSSPerspective`,
//   `CSSMatrixComponent`), with `toMatrix()` computed by the Rust Typed OM model.
// * `CSSStyleValue.parse()` / `parseAll()`.
// * `StylePropertyMapReadOnly` / `StylePropertyMap`: `element.attributeStyleMap` (the
//   inline style), `element.computedStyleMap()` and `CSSStyleRule.styleMap`. Every map
//   reads and writes a CSSStyleDeclaration, so it always agrees with `element.style`
//   and `getComputedStyle()`; values are checked with `CSS.supports()`, which uses the
//   style sheet grammar.
(function (g) {
  'use strict';
  var transformNative = g.__typedOmTransform;
  try { delete g.__typedOmTransform; } catch (_) {}
  if (typeof g.CSSStyleValue !== 'function' || typeof g.CSSKeywordValue === 'function') return;

  var CSSStyleValue = g.CSSStyleValue, CSSNumericValue = g.CSSNumericValue, CSSUnitValue = g.CSSUnitValue;
  var CSSMathSum = g.CSSMathSum;
  var hasSymbol = typeof Symbol !== 'undefined';

  function def(o, k, v) { Object.defineProperty(o, k, { value: v, writable: true, configurable: true, enumerable: false }); }
  function acc(o, k, get, set) { Object.defineProperty(o, k, { get: get, set: set, configurable: true, enumerable: true }); }
  function tag(C, name) { if (hasSymbol && Symbol.toStringTag) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true }); }
  function illegal() { throw new TypeError('Illegal constructor'); }
  function needNew(self, C, name) {
    if (!(self instanceof C)) throw new TypeError("Failed to construct '" + name + "': Please use the 'new' operator");
  }
  function subclass(C, Parent, name) {
    Object.defineProperty(C, 'name', { value: name });
    C.prototype = Object.create(Parent.prototype);
    def(C.prototype, 'constructor', C);
    tag(C, name);
    return C;
  }
  function supports(prop, text) {
    try { return !!(g.CSS && g.CSS.supports(prop, text)); } catch (_) { return false; }
  }

  tag(CSSStyleValue, 'CSSStyleValue');
  ['CSSNumericValue', 'CSSUnitValue', 'CSSMathValue', 'CSSMathSum', 'CSSMathProduct', 'CSSMathNegate',
    'CSSMathInvert', 'CSSMathMin', 'CSSMathMax', 'CSSNumericArray'].forEach(function (n) {
    if (typeof g[n] === 'function') tag(g[n], n);
  });

  // A value Typed OM has no subclass for: its text and the property it belongs to.
  function baseValue(text, prop) {
    var o = Object.create(CSSStyleValue.prototype);
    def(o, '__text', function () { return text; });
    def(o, '__prop', prop);
    return o;
  }

  // ---------------------------------------------------------------------------------
  // CSSKeywordValue
  // ---------------------------------------------------------------------------------

  function keywordText(v) {
    if (typeof g.CSS === 'object' && typeof g.CSS.escape === 'function') {
      return g.CSS.escape(v);
    }
    return v;
  }
  function CSSKeywordValue(value) {
    needNew(this, CSSKeywordValue, 'CSSKeywordValue');
    var v = String(value);
    if (v === '') throw new TypeError("Failed to construct 'CSSKeywordValue': CSSKeywordValue does not support empty strings");
    def(this, '__v', v);
  }
  subclass(CSSKeywordValue, CSSStyleValue, 'CSSKeywordValue');
  acc(CSSKeywordValue.prototype, 'value', function () { return this.__v; }, function (v) {
    v = String(v);
    if (v === '') throw new TypeError("Failed to set the 'value' property on 'CSSKeywordValue': CSSKeywordValue does not support empty strings");
    this.__v = v;
  });
  def(CSSKeywordValue.prototype, '__text', function () { return keywordText(this.__v); });

  // `CSSKeywordish`: a string becomes a keyword.
  function keywordish(v) {
    if (v instanceof CSSKeywordValue) return v;
    if (typeof v === 'string') return new CSSKeywordValue(v);
    throw new TypeError('The value provided is neither a string nor a CSSKeywordValue');
  }

  // ---------------------------------------------------------------------------------
  // CSSUnparsedValue and CSSVariableReferenceValue
  // ---------------------------------------------------------------------------------

  function CSSVariableReferenceValue(variable, fallback) {
    needNew(this, CSSVariableReferenceValue, 'CSSVariableReferenceValue');
    def(this, '__var', checkVariable(variable));
    def(this, '__fallback', checkFallback(fallback));
  }
  subclass(CSSVariableReferenceValue, Object, 'CSSVariableReferenceValue');
  function checkVariable(v) {
    v = String(v);
    if (v.length < 3 || v.slice(0, 2) !== '--') throw new TypeError("Invalid custom property name '" + v + "'");
    return v;
  }
  function checkFallback(f) {
    if (f === undefined || f === null) return null;
    if (!(f instanceof CSSUnparsedValue)) throw new TypeError('The fallback must be a CSSUnparsedValue');
    return f;
  }
  acc(CSSVariableReferenceValue.prototype, 'variable', function () { return this.__var; }, function (v) { this.__var = checkVariable(v); });
  acc(CSSVariableReferenceValue.prototype, 'fallback', function () { return this.__fallback; });
  def(CSSVariableReferenceValue.prototype, 'toString', function () {
    return 'var(' + this.__var + (this.__fallback ? ',' + this.__fallback.toString() : '') + ')';
  });

  function checkSegment(s) {
    if (s instanceof CSSVariableReferenceValue) return s;
    return String(s);
  }
  function isIdentChar(c) { return /[A-Za-z0-9_\-]/.test(c) || c > '\u007f'; }

  // Indexed access needs a proxy: `value[i]` reads and writes the segment list, and
  // writing one past the end appends.
  function CSSUnparsedValue(members) {
    needNew(this, CSSUnparsedValue, 'CSSUnparsedValue');
    if (members === undefined || members === null || typeof members !== 'object') {
      throw new TypeError("Failed to construct 'CSSUnparsedValue': The provided value cannot be converted to a sequence.");
    }
    var list = Array.from(members).map(checkSegment);
    def(this, '__list', list);
    if (typeof Proxy !== 'function') return;
    return new Proxy(this, {
      get: function (t, k, r) {
        if (typeof k === 'string' && /^(0|[1-9]\d*)$/.test(k)) return t.__list[Number(k)];
        return Reflect.get(t, k, t);
      },
      set: function (t, k, v, r) {
        if (typeof k === 'string' && /^(0|[1-9]\d*)$/.test(k)) {
          var i = Number(k);
          if (i > t.__list.length) throw new RangeError('Index ' + i + ' exceeds the length ' + t.__list.length);
          t.__list[i] = checkSegment(v);
          return true;
        }
        return Reflect.set(t, k, v, t);
      },
      has: function (t, k) {
        if (typeof k === 'string' && /^(0|[1-9]\d*)$/.test(k)) return Number(k) < t.__list.length;
        return k in t;
      },
      ownKeys: function (t) {
        return t.__list.map(function (_, i) { return String(i); }).concat(Reflect.ownKeys(t));
      },
      getOwnPropertyDescriptor: function (t, k) {
        if (typeof k === 'string' && /^(0|[1-9]\d*)$/.test(k)) {
          var i = Number(k);
          if (i >= t.__list.length) return undefined;
          return { value: t.__list[i], writable: true, enumerable: true, configurable: true };
        }
        return Reflect.getOwnPropertyDescriptor(t, k);
      }
    });
  }
  subclass(CSSUnparsedValue, CSSStyleValue, 'CSSUnparsedValue');
  acc(CSSUnparsedValue.prototype, 'length', function () { return this.__list.length; });
  if (hasSymbol && Symbol.iterator) {
    def(CSSUnparsedValue.prototype, Symbol.iterator, function () { return this.__list.slice()[Symbol.iterator](); });
  }
  def(CSSUnparsedValue.prototype, 'forEach', function (fn, thisArg) {
    var self = this;
    this.__list.slice().forEach(function (v, i) { fn.call(thisArg, v, i, self); });
  });
  def(CSSUnparsedValue.prototype, 'entries', function () { return this.__list.slice().entries(); });
  def(CSSUnparsedValue.prototype, 'keys', function () { return this.__list.slice().keys(); });
  def(CSSUnparsedValue.prototype, 'values', function () { return this.__list.slice().values(); });
  def(CSSUnparsedValue.prototype, '__text', function () {
    var out = '';
    this.__list.forEach(function (seg) {
      var s = String(seg);
      // Two pieces that would run together into one token are kept apart by an
      // empty comment, as CSS serialization does.
      if (out && s && isIdentChar(out[out.length - 1]) && isIdentChar(s[0])) out += '/**/';
      out += s;
    });
    return out;
  });

  // Splits a value into strings and var() references.
  function parseUnparsed(text) {
    var segs = [], buf = '', i = 0;
    while (i < text.length) {
      var c = text[i];
      if (c === '"' || c === "'") {
        var j = i + 1;
        while (j < text.length && text[j] !== c) { if (text[j] === '\\') j++; j++; }
        buf += text.slice(i, j + 1); i = j + 1; continue;
      }
      if (c === '/' && text[i + 1] === '*') {
        var end = text.indexOf('*/', i + 2);
        i = end < 0 ? text.length : end + 2;
        continue;
      }
      if (/^var\(/i.test(text.slice(i, i + 4)) && (i === 0 || !isIdentChar(text[i - 1]))) {
        var depth = 1, k = i + 4;
        while (k < text.length && depth) {
          if (text[k] === '(') depth++;
          else if (text[k] === ')') depth--;
          else if (text[k] === '\\') k++;
          if (depth) k++;
        }
        var inner = text.slice(i + 4, k);
        var comma = topLevelComma(inner);
        var name = (comma < 0 ? inner : inner.slice(0, comma)).trim();
        var fallback = comma < 0 ? null : new CSSUnparsedValue(parseUnparsed(inner.slice(comma + 1)));
        if (buf) { segs.push(buf); buf = ''; }
        try { segs.push(new CSSVariableReferenceValue(name, fallback)); }
        catch (_) { segs.push(text.slice(i, k + 1)); }
        i = k + 1;
        continue;
      }
      buf += c;
      i++;
    }
    if (buf) segs.push(buf);
    return segs;
  }
  function topLevelComma(s) {
    var depth = 0;
    for (var i = 0; i < s.length; i++) {
      var c = s[i];
      if (c === '(' || c === '[' || c === '{') depth++;
      else if (c === ')' || c === ']' || c === '}') depth--;
      else if (c === '\\') i++;
      else if (c === ',' && depth === 0) return i;
    }
    return -1;
  }
  function splitTopLevel(s) {
    var out = [], depth = 0, start = 0, q = null;
    for (var i = 0; i < s.length; i++) {
      var c = s[i];
      if (q) { if (c === '\\') i++; else if (c === q) q = null; continue; }
      if (c === '"' || c === "'") q = c;
      else if (c === '(' || c === '[') depth++;
      else if (c === ')' || c === ']') depth--;
      else if (c === ',' && depth === 0) { out.push(s.slice(start, i).trim()); start = i + 1; }
    }
    out.push(s.slice(start).trim());
    return out;
  }

  // ---------------------------------------------------------------------------------
  // CSSImageValue
  // ---------------------------------------------------------------------------------

  function CSSImageValue() { illegal(); }
  subclass(CSSImageValue, CSSStyleValue, 'CSSImageValue');
  function imageValue(text, prop) {
    var o = Object.create(CSSImageValue.prototype);
    def(o, '__text', function () { return text; });
    def(o, '__prop', prop);
    return o;
  }

  // ---------------------------------------------------------------------------------
  // Transforms
  // ---------------------------------------------------------------------------------

  // Numeric types as Typed OM computes them: which base type has exponent 1.
  function numericKind(v) {
    if (!(v instanceof CSSNumericValue)) return null;
    var t = v.type(), keys = [];
    for (var k in t) if (k !== 'percentHint' && t[k]) keys.push(k);
    if (!keys.length) return t.percentHint ? 'percent' : 'number';
    if (keys.length === 1 && t[keys[0]] === 1) {
      if (keys[0] === 'length' && t.percentHint === 'length') return 'length-percentage';
      return keys[0];
    }
    return 'other';
  }
  function lengthPercentage(v, allowPercent) {
    var k = numericKind(v);
    var ok = k === 'length' || allowPercent && (k === 'percent' || k === 'length-percentage');
    if (!ok) throw new TypeError('Must be a length' + (allowPercent ? ' or percentage' : ''));
    return v;
  }
  function angle(v) {
    if (numericKind(v) !== 'angle') throw new TypeError('Must be an angle');
    return v;
  }
  function numberish(v) {
    if (typeof v === 'number') return new CSSUnitValue(v, 'number');
    if (numericKind(v) !== 'number') throw new TypeError('Must be a number');
    return v;
  }
  function zeroAngle(v) { return v instanceof CSSUnitValue && v.value === 0; }

  function CSSTransformComponent() { illegal(); }
  subclass(CSSTransformComponent, Object, 'CSSTransformComponent');
  acc(CSSTransformComponent.prototype, 'is2D', function () { return this.__is2D; }, function (v) { this.__is2D = !!v; });
  def(CSSTransformComponent.prototype, 'toString', function () { return this.__text(); });
  def(CSSTransformComponent.prototype, 'toMatrix', function () { return matrixOf(this.__text(), this.__is2D); });

  function matrixOf(text, is2D) {
    var m = typeof transformNative === 'function' ? transformNative('matrix', text) : null;
    if (!m) throw new TypeError('The transform has values that cannot be converted to pixels or degrees');
    var D = g.DOMMatrix;
    if (typeof D !== 'function') throw new TypeError('DOMMatrix is not available');
    return is2D ? new D([m[0], m[1], m[4], m[5], m[12], m[13]]) : new D(m);
  }

  function component(name, init, text) {
    var C = function () {
      needNew(this, C, name);
      init.apply(this, arguments);
    };
    subclass(C, CSSTransformComponent, name);
    def(C.prototype, '__text', text);
    return C;
  }

  var CSSTranslate = component('CSSTranslate', function (x, y, z) {
    def(this, '__x', lengthPercentage(x, true));
    def(this, '__y', lengthPercentage(y, true));
    def(this, '__z', z === undefined ? new CSSUnitValue(0, 'px') : lengthPercentage(z, false));
    def(this, '__is2D', z === undefined);
  }, function () {
    return this.__is2D ? 'translate(' + this.__x + ', ' + this.__y + ')'
      : 'translate3d(' + this.__x + ', ' + this.__y + ', ' + this.__z + ')';
  });
  acc(CSSTranslate.prototype, 'x', function () { return this.__x; }, function (v) { this.__x = lengthPercentage(v, true); });
  acc(CSSTranslate.prototype, 'y', function () { return this.__y; }, function (v) { this.__y = lengthPercentage(v, true); });
  acc(CSSTranslate.prototype, 'z', function () { return this.__z; }, function (v) { this.__z = lengthPercentage(v, false); });

  var CSSRotate = component('CSSRotate', function (a, b, c, d) {
    if (arguments.length <= 1) {
      def(this, '__angle', angle(a));
      def(this, '__x', new CSSUnitValue(0, 'number'));
      def(this, '__y', new CSSUnitValue(0, 'number'));
      def(this, '__z', new CSSUnitValue(1, 'number'));
      def(this, '__is2D', true);
    } else {
      def(this, '__x', numberish(a));
      def(this, '__y', numberish(b));
      def(this, '__z', numberish(c));
      def(this, '__angle', angle(d));
      def(this, '__is2D', false);
    }
  }, function () {
    return this.__is2D ? 'rotate(' + this.__angle + ')'
      : 'rotate3d(' + this.__x + ', ' + this.__y + ', ' + this.__z + ', ' + this.__angle + ')';
  });
  ['x', 'y', 'z'].forEach(function (k) {
    acc(CSSRotate.prototype, k, function () { return this['__' + k]; }, function (v) { this['__' + k] = numberish(v); });
  });
  acc(CSSRotate.prototype, 'angle', function () { return this.__angle; }, function (v) { this.__angle = angle(v); });

  var CSSScale = component('CSSScale', function (x, y, z) {
    def(this, '__x', numberish(x));
    def(this, '__y', numberish(y));
    def(this, '__z', z === undefined ? new CSSUnitValue(1, 'number') : numberish(z));
    def(this, '__is2D', z === undefined);
  }, function () {
    return this.__is2D ? 'scale(' + this.__x + ', ' + this.__y + ')'
      : 'scale3d(' + this.__x + ', ' + this.__y + ', ' + this.__z + ')';
  });
  ['x', 'y', 'z'].forEach(function (k) {
    acc(CSSScale.prototype, k, function () { return this['__' + k]; }, function (v) { this['__' + k] = numberish(v); });
  });

  var CSSSkew = component('CSSSkew', function (ax, ay) {
    def(this, '__ax', angle(ax));
    def(this, '__ay', angle(ay));
    def(this, '__is2D', true);
  }, function () {
    return zeroAngle(this.__ay) ? 'skew(' + this.__ax + ')' : 'skew(' + this.__ax + ', ' + this.__ay + ')';
  });
  acc(CSSSkew.prototype, 'ax', function () { return this.__ax; }, function (v) { this.__ax = angle(v); });
  acc(CSSSkew.prototype, 'ay', function () { return this.__ay; }, function (v) { this.__ay = angle(v); });
  acc(CSSSkew.prototype, 'is2D', function () { return true; }, function () {});

  var CSSSkewX = component('CSSSkewX', function (ax) {
    def(this, '__ax', angle(ax));
    def(this, '__is2D', true);
  }, function () { return 'skewX(' + this.__ax + ')'; });
  acc(CSSSkewX.prototype, 'ax', function () { return this.__ax; }, function (v) { this.__ax = angle(v); });
  acc(CSSSkewX.prototype, 'is2D', function () { return true; }, function () {});

  var CSSSkewY = component('CSSSkewY', function (ay) {
    def(this, '__ay', angle(ay));
    def(this, '__is2D', true);
  }, function () { return 'skewY(' + this.__ay + ')'; });
  acc(CSSSkewY.prototype, 'ay', function () { return this.__ay; }, function (v) { this.__ay = angle(v); });
  acc(CSSSkewY.prototype, 'is2D', function () { return true; }, function () {});

  function perspectiveLength(v) {
    if (typeof v === 'string' || v instanceof CSSKeywordValue) {
      var k = keywordish(v);
      if (k.value.toLowerCase() !== 'none') throw new TypeError("The keyword must be 'none'");
      return k;
    }
    return lengthPercentage(v, false);
  }
  var CSSPerspective = component('CSSPerspective', function (length) {
    def(this, '__length', perspectiveLength(length));
    def(this, '__is2D', false);
  }, function () {
    var l = this.__length;
    // A negative length is out of range for perspective(), so it is wrapped in calc().
    var t = l instanceof CSSUnitValue && l.value < 0 ? 'calc(' + l + ')' : String(l);
    return 'perspective(' + t + ')';
  });
  acc(CSSPerspective.prototype, 'length', function () { return this.__length; }, function (v) { this.__length = perspectiveLength(v); });
  acc(CSSPerspective.prototype, 'is2D', function () { return false; }, function () {});

  function checkMatrix(m) {
    var R = g.DOMMatrixReadOnly;
    if (typeof R === 'function' && !(m instanceof R)) throw new TypeError("The matrix must be a DOMMatrixReadOnly");
    return m;
  }
  function numText(v) { return String(v); }
  var CSSMatrixComponent = component('CSSMatrixComponent', function (matrix, options) {
    def(this, '__matrix', checkMatrix(matrix));
    var is2D = options && options.is2D !== undefined ? !!options.is2D : !!matrix.is2D;
    def(this, '__is2D', is2D);
  }, function () {
    var m = this.__matrix;
    if (this.__is2D) return 'matrix(' + [m.a, m.b, m.c, m.d, m.e, m.f].map(numText).join(', ') + ')';
    return 'matrix3d(' + [m.m11, m.m12, m.m13, m.m14, m.m21, m.m22, m.m23, m.m24, m.m31, m.m32, m.m33, m.m34,
      m.m41, m.m42, m.m43, m.m44].map(numText).join(', ') + ')';
  });
  acc(CSSMatrixComponent.prototype, 'matrix', function () { return this.__matrix; }, function (v) { this.__matrix = checkMatrix(v); });
  def(CSSMatrixComponent.prototype, 'toMatrix', function () {
    var m = this.__matrix, D = g.DOMMatrix;
    if (this.__is2D) return new D([m.a, m.b, m.c, m.d, m.e, m.f]);
    return new D([m.m11, m.m12, m.m13, m.m14, m.m21, m.m22, m.m23, m.m24, m.m31, m.m32, m.m33, m.m34,
      m.m41, m.m42, m.m43, m.m44]);
  });

  function checkComponent(c) {
    if (!(c instanceof CSSTransformComponent)) throw new TypeError('The value must be a CSSTransformComponent');
    return c;
  }
  function CSSTransformValue(transforms) {
    needNew(this, CSSTransformValue, 'CSSTransformValue');
    if (transforms === undefined || transforms === null || typeof transforms.length !== 'number') {
      throw new TypeError("Failed to construct 'CSSTransformValue': The provided value cannot be converted to a sequence.");
    }
    var list = Array.prototype.slice.call(transforms).map(checkComponent);
    if (!list.length) throw new TypeError("Failed to construct 'CSSTransformValue': CSSTransformValue must have at least one component");
    def(this, '__list', list);
    if (typeof Proxy !== 'function') return;
    return new Proxy(this, {
      get: function (t, k) {
        if (typeof k === 'string' && /^(0|[1-9]\d*)$/.test(k)) return t.__list[Number(k)];
        return Reflect.get(t, k, t);
      },
      set: function (t, k, v) {
        if (typeof k === 'string' && /^(0|[1-9]\d*)$/.test(k)) {
          var i = Number(k);
          if (i > t.__list.length) throw new RangeError('Index ' + i + ' exceeds the length ' + t.__list.length);
          t.__list[i] = checkComponent(v);
          return true;
        }
        return Reflect.set(t, k, v, t);
      },
      has: function (t, k) {
        if (typeof k === 'string' && /^(0|[1-9]\d*)$/.test(k)) return Number(k) < t.__list.length;
        return k in t;
      },
      ownKeys: function (t) {
        return t.__list.map(function (_, i) { return String(i); }).concat(Reflect.ownKeys(t));
      },
      getOwnPropertyDescriptor: function (t, k) {
        if (typeof k === 'string' && /^(0|[1-9]\d*)$/.test(k)) {
          var i = Number(k);
          if (i >= t.__list.length) return undefined;
          return { value: t.__list[i], writable: true, enumerable: true, configurable: true };
        }
        return Reflect.getOwnPropertyDescriptor(t, k);
      }
    });
  }
  subclass(CSSTransformValue, CSSStyleValue, 'CSSTransformValue');
  acc(CSSTransformValue.prototype, 'length', function () { return this.__list.length; });
  acc(CSSTransformValue.prototype, 'is2D', function () { return this.__list.every(function (c) { return c.is2D; }); });
  if (hasSymbol && Symbol.iterator) {
    def(CSSTransformValue.prototype, Symbol.iterator, function () { return this.__list.slice()[Symbol.iterator](); });
  }
  def(CSSTransformValue.prototype, 'forEach', function (fn, thisArg) {
    var self = this;
    this.__list.slice().forEach(function (v, i) { fn.call(thisArg, v, i, self); });
  });
  def(CSSTransformValue.prototype, 'entries', function () { return this.__list.slice().entries(); });
  def(CSSTransformValue.prototype, 'keys', function () { return this.__list.slice().keys(); });
  def(CSSTransformValue.prototype, 'values', function () { return this.__list.slice().values(); });
  def(CSSTransformValue.prototype, '__text', function () { return this.__list.map(String).join(' '); });
  def(CSSTransformValue.prototype, 'toMatrix', function () {
    var D = g.DOMMatrix, out = new D();
    this.__list.forEach(function (c) { out.multiplySelf(c.toMatrix()); });
    return out;
  });

  // A transform list as Typed OM objects, or null.
  function reifyTransform(text) {
    if (typeof transformNative !== 'function') return null;
    var parts = transformNative('parse', text);
    if (!parts || !parts.length) return null;
    try {
      var comps = parts.map(function (p) {
        var num = function (s) { return CSSNumericValue.parse(s); };
        switch (p[0]) {
          case 'translate': return p[3] === null ? new CSSTranslate(num(p[1]), num(p[2])) : new CSSTranslate(num(p[1]), num(p[2]), num(p[3]));
          case 'rotate': return p[5] ? new CSSRotate(num(p[4])) : new CSSRotate(p[1], p[2], p[3], num(p[4]));
          case 'scale': return p[3] === null ? new CSSScale(p[1], p[2]) : new CSSScale(p[1], p[2], p[3]);
          case 'skew': return new CSSSkew(num(p[1]), num(p[2]));
          case 'skewX': return new CSSSkewX(num(p[1]));
          case 'skewY': return new CSSSkewY(num(p[1]));
          case 'perspective': return new CSSPerspective(num(p[1]));
          case 'matrix': {
            var m = p.slice(2);
            var R = g.DOMMatrixReadOnly;
            var mat = p[1] ? new R([m[0], m[1], m[4], m[5], m[12], m[13]]) : new R(m);
            return new CSSMatrixComponent(mat);
          }
        }
        throw new TypeError('unknown transform');
      });
      return new CSSTransformValue(comps);
    } catch (_) {
      return null;
    }
  }


  // ---------------------------------------------------------------------------------
  // Colors (CSS Typed OM 2 draft): CSSColorValue and its color-space subclasses.
  // ---------------------------------------------------------------------------------

  function syntaxError(msg) {
    if (typeof g.DOMException === 'function') return new g.DOMException(msg, 'SyntaxError');
    var e = new SyntaxError(msg); return e;
  }
  // A channel that is a percentage: a plain number is a fraction (0.5 is 50%).
  // `numberUnit` also lets a CSS number through (rgb() channels take 0-255).
  function pctChannel(v, numberUnit) {
    if (typeof v === 'number') return new CSSUnitValue(v * 100, 'percent');
    var k = numericKind(v);
    if (k === 'percent' || (numberUnit && k === 'number')) return v;
    throw syntaxError('Invalid color channel');
  }
  function numChannel(v) {
    if (typeof v === 'number') return new CSSUnitValue(v, 'number');
    var k = numericKind(v);
    if (k === 'number' || k === 'percent') return v;
    throw syntaxError('Invalid color channel');
  }
  // A hue: an angle, a plain number of degrees, or a keyword (`none`).
  function hueChannel(v) {
    if (typeof v === 'number') return new CSSUnitValue(v, 'deg');
    if (v instanceof CSSNumericValue) {
      if (numericKind(v) !== 'angle') throw syntaxError('A hue must be an angle');
      return v;
    }
    return keywordish(v === undefined ? 'undefined' : String(v));
  }
  function strictHue(v) {
    if (!(v instanceof CSSNumericValue)) throw new TypeError('A hue must be a CSSNumericValue');
    if (numericKind(v) !== 'angle') throw syntaxError('A hue must be an angle');
    return v;
  }
  function alphaChannel(v) {
    return v === undefined ? new CSSUnitValue(100, 'percent') : pctChannel(v, false);
  }

  function CSSColorValue() { illegal(); }
  subclass(CSSColorValue, CSSStyleValue, 'CSSColorValue');

  // One color space: its channel names, a converter for each, and its CSS function.
  function colorClass(name, fn, channels) {
    var C = function () {
      needNew(this, C, name);
      for (var i = 0; i < channels.length; i++) def(this, '__' + channels[i][0], channels[i][1](arguments[i]));
      def(this, '__alpha', alphaChannel(arguments[channels.length]));
    };
    subclass(C, CSSColorValue, name);
    channels.concat([['alpha', alphaChannel]]).forEach(function (ch) {
      acc(C.prototype, ch[0], function () { return this['__' + ch[0]]; }, function (v) { this['__' + ch[0]] = ch[1](v); });
    });
    def(C.prototype, '__text', function () {
      var self = this;
      var parts = channels.map(function (ch) { return String(self['__' + ch[0]]); }).join(' ');
      var a = self.__alpha;
      var opaque = a instanceof CSSUnitValue && a.unit === 'percent' && a.value === 100;
      return fn + '(' + parts + (opaque ? '' : ' / ' + a) + ')';
    });
    return C;
  }
  var rgbChannel = function (v) { return pctChannel(v, true); };
  var strictPct = function (v) { return pctChannel(v, false); };
  var CSSRGB = colorClass('CSSRGB', 'rgb', [['r', rgbChannel], ['g', rgbChannel], ['b', rgbChannel]]);
  var CSSHSL = colorClass('CSSHSL', 'hsl', [['h', hueChannel], ['s', strictPct], ['l', strictPct]]);
  var CSSHWB = colorClass('CSSHWB', 'hwb', [['h', strictHue], ['w', strictPct], ['b', strictPct]]);
  var CSSLab = colorClass('CSSLab', 'lab', [['l', strictPct], ['a', numChannel], ['b', numChannel]]);
  var CSSLCH = colorClass('CSSLCH', 'lch', [['l', strictPct], ['c', strictPct], ['h', hueChannel]]);
  var CSSOKLab = colorClass('CSSOKLab', 'oklab', [['l', strictPct], ['a', numChannel], ['b', numChannel]]);
  var CSSOKLCH = colorClass('CSSOKLCH', 'oklch', [['l', strictPct], ['c', strictPct], ['h', hueChannel]]);

  var SYSTEM_COLORS = /^(accentcolor|accentcolortext|activetext|buttonborder|buttonface|buttontext|canvas|canvastext|field|fieldtext|graytext|highlight|highlighttext|linktext|mark|marktext|selecteditem|selecteditemtext|visitedtext|currentcolor)$/i;

  // The channels of rgb()/hsl()/hwb() as written, comma or space separated.
  function colorArgs(body) {
    var slash = body.split('/');
    if (slash.length > 2) return null;
    var main = slash[0].trim();
    var items = main.indexOf(',') >= 0 ? main.split(',').map(function (x) { return x.trim(); }) : main.split(/\s+/);
    if (slash.length === 2) items.push(slash[1].trim());
    return items.filter(function (x) { return x !== ''; });
  }
  function channelValue(text) {
    try { return CSSNumericValue.parse(text); } catch (_) { return null; }
  }
  function alphaFrom(text) {
    if (text === undefined) return undefined;
    var v = channelValue(text);
    if (!v) throw syntaxError('Invalid alpha');
    return v instanceof CSSUnitValue && v.unit === 'number' ? new CSSUnitValue(v.value * 100, 'percent') : v;
  }
  def(CSSColorValue, 'parse', function parse(cssText) {
    var t = String(cssText).trim();
    if (SYSTEM_COLORS.test(t)) return new CSSKeywordValue(t.toLowerCase());
    var m = /^(rgba?|hsla?|hwb)\(([\s\S]*)\)$/i.exec(t);
    if (m) {
      var fn = m[1].toLowerCase(), args = colorArgs(m[2]);
      if (!args || args.length < 3 || args.length > 4) throw syntaxError('Invalid color: ' + t);
      var v = args.slice(0, 3).map(channelValue);
      if (v.some(function (x) { return !x; })) throw syntaxError('Invalid color: ' + t);
      var alpha = alphaFrom(args[3]);
      if (fn === 'rgb' || fn === 'rgba') return new CSSRGB(v[0], v[1], v[2], alpha);
      var hue = v[0] instanceof CSSUnitValue && v[0].unit === 'number' ? new CSSUnitValue(v[0].value, 'deg') : v[0];
      if (fn === 'hwb') return new CSSHWB(hue, v[1], v[2], alpha);
      return new CSSHSL(hue, v[1], v[2], alpha);
    }
    var c = typeof transformNative === 'function' ? transformNative('color', t) : null;
    if (!c) throw syntaxError("Failed to execute 'parse' on 'CSSColorValue': Invalid color: " + t);
    return new CSSRGB(new CSSUnitValue(c[0], 'number'), new CSSUnitValue(c[1], 'number'), new CSSUnitValue(c[2], 'number'),
      new CSSUnitValue(c[3] * 100, 'percent'));
  });

  // ---------------------------------------------------------------------------------
  // Reification (CSS Typed OM 1 §5): CSS text to the closest style value object.
  // ---------------------------------------------------------------------------------

  var WIDE = { initial: 1, inherit: 1, unset: 1, revert: 1, 'revert-layer': 1, 'revert-rule': 1 };
  var IMAGE_PROPS = {
    'background-image': 1, 'border-image-source': 1, 'list-style-image': 1, 'mask-image': 1,
    '-webkit-mask-image': 1, 'shape-outside': 1, 'mask-border-source': 1
  };
  var TRANSFORM_PROPS = { transform: 1 };
  var IMAGE_FN = /^(url|(repeating-)?(linear|radial|conic)-gradient|image-set|-webkit-image-set|cross-fade|image|element|paint)\(/i;
  // Properties whose value is a comma-separated list of items.
  var LIST_PROPS = /^(transition(-(property|duration|timing-function|delay|behavior))?|animation(-(name|duration|timing-function|delay|iteration-count|direction|fill-mode|play-state|composition|timeline|range-start|range-end))?|background-(image|position|position-x|position-y|size|repeat|attachment|origin|clip|blend-mode)|mask(-(image|position|size|repeat|origin|clip|composite|mode))?|box-shadow|text-shadow|will-change|scroll-timeline(-(name|axis))?|view-timeline(-(name|axis|inset))?|timeline-scope|transition-behavior|font-feature-settings|font-variation-settings)$/;

  function isListValued(prop) { return LIST_PROPS.test(prop); }
  var shorthandCache = {};
  function isShorthand(prop) {
    if (prop.slice(0, 2) === '--' || typeof transformNative !== 'function') return false;
    // The two-value logical shorthands (`margin-block`, `border-inline-width`) reify
    // like their longhands when both sides are equal.
    if (!(prop in shorthandCache)) {
      shorthandCache[prop] = !!transformNative('shorthand', prop) && !/-(block|inline)(-(width|style|color))?$/.test(prop);
    }
    return shorthandCache[prop];
  }
  var colorCache = {};
  function takesColor(prop) {
    if (!(prop in colorCache)) colorCache[prop] = supports(prop, '#123456');
    return colorCache[prop];
  }
  function singleToken(t) { return !/[\s,\/]/.test(t.replace(/\([^()]*\)/g, '()')); }

  function reify(prop, text) {
    var t = String(text).trim();
    if (prop.slice(0, 2) === '--') return new CSSUnparsedValue(parseUnparsed(t));
    if (/var\(/i.test(t)) return new CSSUnparsedValue(parseUnparsed(t));
    var lower = t.toLowerCase();
    if (WIDE[lower]) return new CSSKeywordValue(lower);
    if (TRANSFORM_PROPS[prop] && lower !== 'none') {
      var tv = reifyTransform(t);
      if (tv) return tv;
      return baseValue(t, prop);
    }
    // Shorthands have no typed form of their own.
    if (isShorthand(prop)) return baseValue(t, prop);
    if (singleToken(t)) {
      if (/^-?([A-Za-z_]|\\|[^\u0000-\u007f])[\w\-]*$/.test(t) && !/^-?\d/.test(t)) {
        // A named color is a color value, which Typed OM 1 leaves as a plain value.
        if (lower !== 'currentcolor' && takesColor(prop) && supports('color', t)) return baseValue(t, prop);
        return new CSSKeywordValue(t);
      }
      if (IMAGE_PROPS[prop] && IMAGE_FN.test(t)) return imageValue(t, prop);
      if (/^[+\-]?(\d|\.\d)/.test(t) || /^(calc|min|max|clamp)\(/i.test(t)) {
        try {
          var v = CSSNumericValue.parse(t);
          // A top-level calc() reifies as a sum, even of a single value.
          if (/^calc\(/i.test(t) && !(v instanceof CSSMathSum)) v = new CSSMathSum(v);
          return v;
        } catch (_) { /* fall through to the base class */ }
      }
    }
    return baseValue(t, prop);
  }
  function reifyAll(prop, text) {
    var t = String(text).trim();
    if (t === '') return [];
    if (isListValued(prop) && !/var\(/i.test(t)) {
      return splitTopLevel(t).map(function (item) { return reify(prop, item); });
    }
    return [reify(prop, t)];
  }

  // ---------------------------------------------------------------------------------
  // Property names and value checking
  // ---------------------------------------------------------------------------------

  function propertyName(p) {
    var s = String(p);
    if (s.length > 2 && s.slice(0, 2) === '--') return s;
    var lower = s.toLowerCase();
    if (!lower || !supports(lower, 'inherit')) throw new TypeError("Invalid propertyName: " + s);
    return lower;
  }

  // Which numeric types a property takes, found by probing its grammar once.
  var probeCache = {};
  var PROBES = {
    length: ['1.5px'], percent: ['1.5%'], angle: ['1.5deg'], time: ['1.5s'], frequency: ['1.5Hz'],
    resolution: ['1.5dppx'], flex: ['1.5fr'], number: ['1.5', '2']
  };
  function accepts(prop, kind) {
    var key = prop + '|' + kind;
    if (!(key in probeCache)) {
      var probes = PROBES[kind] || [];
      probeCache[key] = probes.some(function (p) { return supports(prop, p); });
    }
    return probeCache[key];
  }
  function numericFits(prop, v) {
    var k = numericKind(v);
    if (k === 'length-percentage') return accepts(prop, 'length') && accepts(prop, 'percent');
    if (!k || k === 'other') return false;
    return accepts(prop, k);
  }

  // The CSS text for one value set on `prop`, or a TypeError.
  function valueText(prop, v, many) {
    var custom = prop.slice(0, 2) === '--';
    if (typeof v === 'string' || !(v instanceof CSSStyleValue)) {
      var s = String(v);
      if (many && /var\(/i.test(s)) throw new TypeError('A var() reference cannot be one item of a list');
      if (custom ? s.trim() === '' : !supports(prop, s)) throw new TypeError("Invalid value for '" + prop + "': " + s);
      return s;
    }
    if (v instanceof CSSUnparsedValue) {
      if (many) throw new TypeError('A CSSUnparsedValue cannot be one item of a list');
      return v.toString();
    }
    if (custom) throw new TypeError('A custom property takes a CSSUnparsedValue');
    // A shorthand takes only a CSS-wide keyword or text; its parts have no typed form.
    if (isShorthand(prop) && v.__prop === undefined && !(v instanceof CSSKeywordValue && WIDE[v.value.toLowerCase()])) {
      throw new TypeError("'" + prop + "' is a shorthand and takes no typed value");
    }
    if (v instanceof CSSKeywordValue) {
      if (!supports(prop, v.value)) throw new TypeError("'" + v.value + "' is not a valid keyword for '" + prop + "'");
      return v.value;
    }
    if (v instanceof CSSNumericValue) {
      if (!numericFits(prop, v)) throw new TypeError("The value's type does not match '" + prop + "'");
      var txt = v.toString();
      if (supports(prop, txt)) return txt;
      // Out of range (a negative width): calc() takes it and clamps at computed time.
      var wrapped = v instanceof CSSUnitValue ? 'calc(' + txt + ')' : txt;
      if (supports(prop, wrapped)) return wrapped;
      throw new TypeError("Invalid value for '" + prop + "': " + txt);
    }
    if (v instanceof CSSTransformValue) {
      if (!TRANSFORM_PROPS[prop] || !supports(prop, v.toString())) throw new TypeError("'" + prop + "' does not take a transform");
      return v.toString();
    }
    if (v.__prop !== undefined && v.__prop !== prop) {
      throw new TypeError("The value was parsed for '" + v.__prop + "', not '" + prop + "'");
    }
    var text = v.toString();
    if (!supports(prop, text)) throw new TypeError("Invalid value for '" + prop + "': " + text);
    return text;
  }

  // ---------------------------------------------------------------------------------
  // CSSStyleValue.parse / parseAll
  // ---------------------------------------------------------------------------------

  function parseFor(prop, text, all) {
    var name = propertyName(prop);
    var s = String(text);
    if (name.slice(0, 2) === '--' ? s.trim() === '' : !supports(name, s)) {
      throw new TypeError("Failed to execute 'parse' on 'CSSStyleValue': The value provided ('" + s + "') could not be parsed as a '" + name + "'.");
    }
    var list = reifyAll(name, s);
    if (all) return list;
    // A list-valued property parses to its first item only when the list has one.
    if (isListValued(name) && list.length > 1) return baseValue(s.trim(), name);
    return list[0];
  }
  def(CSSStyleValue, 'parse', function parse(property, cssText) { return parseFor(property, cssText, false); });
  def(CSSStyleValue, 'parseAll', function parseAll(property, cssText) { return parseFor(property, cssText, true); });

  // ---------------------------------------------------------------------------------
  // StylePropertyMapReadOnly / StylePropertyMap
  // ---------------------------------------------------------------------------------

  // `source()` returns the CSSStyleDeclaration the map reads.
  function makeMap(proto, source, computed) {
    var m = Object.create(proto);
    def(m, '__source', source);
    def(m, '__computed', !!computed);
    return m;
  }
  function decl(map) {
    if (!map || typeof map.__source !== 'function') throw new TypeError('Illegal invocation');
    return map.__source();
  }
  function textOf(d, name) {
    var v = d.getPropertyValue(name);
    return v === null || v === undefined ? '' : String(v);
  }
  // The property names present, custom properties last and (for computed maps) sorted.
  function namesOf(map) {
    var d = decl(map), names = [], seen = {};
    for (var i = 0; i < d.length; i++) {
      var n = d.item ? d.item(i) : d[i];
      if (n && !seen[n]) { seen[n] = 1; names.push(n); }
    }
    if (map.__computed) {
      var std = names.filter(function (n) { return n.slice(0, 2) !== '--'; }).sort();
      var custom = names.filter(function (n) { return n.slice(0, 2) === '--'; }).sort();
      names = std.concat(custom);
    }
    return names;
  }

  function StylePropertyMapReadOnly() { illegal(); }
  subclass(StylePropertyMapReadOnly, Object, 'StylePropertyMapReadOnly');
  var RP = StylePropertyMapReadOnly.prototype;
  def(RP, 'get', function get(property) {
    var d = decl(this);
    var name = propertyName(property);
    var text = textOf(d, name);
    if (text === '') return this.__computed ? null : undefined;
    var all = reifyAll(name, text);
    return all.length ? all[0] : undefined;
  });
  def(RP, 'getAll', function getAll(property) {
    var d = decl(this);
    var name = propertyName(property);
    return reifyAll(name, textOf(d, name));
  });
  def(RP, 'has', function has(property) {
    var d = decl(this);
    return textOf(d, propertyName(property)) !== '';
  });
  acc(RP, 'size', function () { return namesOf(this).length; });
  function entriesOf(map) {
    var d = decl(map);
    return namesOf(map).map(function (n) { return [n, reifyAll(n, textOf(d, n))]; });
  }
  def(RP, 'entries', function () { return entriesOf(this)[Symbol.iterator](); });
  def(RP, 'keys', function () { return namesOf(this)[Symbol.iterator](); });
  def(RP, 'values', function () { return entriesOf(this).map(function (e) { return e[1]; })[Symbol.iterator](); });
  def(RP, 'forEach', function (fn, thisArg) {
    var self = this;
    entriesOf(this).forEach(function (e) { fn.call(thisArg, e[1], e[0], self); });
  });
  if (hasSymbol && Symbol.iterator) def(RP, Symbol.iterator, RP.entries);

  function StylePropertyMap() { illegal(); }
  subclass(StylePropertyMap, StylePropertyMapReadOnly, 'StylePropertyMap');
  var WP = StylePropertyMap.prototype;
  def(WP, 'set', function set(property) {
    var d = decl(this);
    var name = propertyName(property);
    var values = Array.prototype.slice.call(arguments, 1);
    if (!values.length) throw new TypeError("Failed to execute 'set' on 'StylePropertyMap': 2 arguments required.");
    var list = isListValued(name);
    if (values.length > 1 && !list) throw new TypeError("'" + name + "' takes a single value");
    var texts = values.map(function (v) { return valueText(name, v, values.length > 1); });
    var text = texts.join(', ');
    if (!list && name.slice(0, 2) !== '--' && texts.length === 1 && /,/.test(text) && !supports(name, text)) {
      throw new TypeError("Invalid value for '" + name + "'");
    }
    d.setProperty(name, text);
  });
  def(WP, 'append', function append(property) {
    var d = decl(this);
    var name = propertyName(property);
    if (!isListValued(name)) throw new TypeError("'" + name + "' is not a list-valued property");
    var values = Array.prototype.slice.call(arguments, 1);
    var texts = values.map(function (v) { return valueText(name, v, true); });
    if (!texts.length) return;
    var old = textOf(d, name);
    if (/var\(/i.test(old)) throw new TypeError('Cannot append to a value with var() references');
    d.setProperty(name, (old ? old + ', ' : '') + texts.join(', '));
  });
  def(WP, 'delete', function (property) {
    var d = decl(this);
    d.removeProperty(propertyName(property));
  });
  def(WP, 'clear', function clear() {
    var d = decl(this);
    d.cssText = '';
  });

  // element.attributeStyleMap, element.computedStyleMap(), CSSStyleRule.styleMap.
  var mapCache = typeof WeakMap === 'function' ? new WeakMap() : null;
  function defineOn(proto) {
    if (!proto || Object.prototype.hasOwnProperty.call(proto, 'attributeStyleMap')) return;
    Object.defineProperty(proto, 'attributeStyleMap', {
      get: function () {
        var el = this;
        var m = mapCache && mapCache.get(el);
        if (!m) {
          m = makeMap(WP, function () { return el.style; }, false);
          if (mapCache) mapCache.set(el, m);
        }
        return m;
      },
      enumerable: true, configurable: true
    });
    def(proto, 'computedStyleMap', function computedStyleMap() {
      var el = this;
      return makeMap(RP, function () { return g.getComputedStyle(el); }, true);
    });
  }
  if (g.Element && g.Element.prototype) defineOn(g.Element.prototype);
  else if (g.HTMLElement && g.HTMLElement.prototype) defineOn(g.HTMLElement.prototype);
  if (g.CSSStyleRule && g.CSSStyleRule.prototype && !('styleMap' in g.CSSStyleRule.prototype)) {
    Object.defineProperty(g.CSSStyleRule.prototype, 'styleMap', {
      get: function () {
        var rule = this;
        var m = mapCache && mapCache.get(rule);
        if (!m) {
          m = makeMap(WP, function () { return rule.style; }, false);
          if (mapCache) mapCache.set(rule, m);
        }
        return m;
      },
      enumerable: true, configurable: true
    });
  }

  [['CSSKeywordValue', CSSKeywordValue], ['CSSUnparsedValue', CSSUnparsedValue],
    ['CSSVariableReferenceValue', CSSVariableReferenceValue], ['CSSImageValue', CSSImageValue],
    ['CSSTransformValue', CSSTransformValue], ['CSSTransformComponent', CSSTransformComponent],
    ['CSSTranslate', CSSTranslate], ['CSSRotate', CSSRotate], ['CSSScale', CSSScale], ['CSSSkew', CSSSkew],
    ['CSSSkewX', CSSSkewX], ['CSSSkewY', CSSSkewY], ['CSSPerspective', CSSPerspective],
    ['CSSMatrixComponent', CSSMatrixComponent], ['StylePropertyMapReadOnly', StylePropertyMapReadOnly],
    ['CSSColorValue', CSSColorValue], ['CSSRGB', CSSRGB], ['CSSHSL', CSSHSL], ['CSSHWB', CSSHWB],
    ['CSSLab', CSSLab], ['CSSLCH', CSSLCH], ['CSSOKLab', CSSOKLab], ['CSSOKLCH', CSSOKLCH],
    ['StylePropertyMap', StylePropertyMap]].forEach(function (e) { def(g, e[0], e[1]); });
})(typeof globalThis !== 'undefined' ? globalThis : this);
