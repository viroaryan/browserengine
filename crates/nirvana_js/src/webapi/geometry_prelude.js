// Geometry Interfaces Module Level 1 (https://drafts.fxtf.org/geometry/):
// DOMPointReadOnly, DOMPoint, DOMRectReadOnly, DOMRect, DOMRectList, DOMQuad,
// DOMMatrixReadOnly and DOMMatrix.
//
// Each object keeps exactly the state the spec defines in a WeakMap slot, so
// own properties, getters a page defines on an instance and subclassing all
// behave as in other engines. Matrix operations and the transform-list parser
// are native (`__nirvanaGeomOp`, `__nirvanaGeomParse`); attribute reads stay in
// script.
(function () {
  'use strict';
  var g = globalThis;
  var parseNative = g.__nirvanaGeomParse;
  var opNative = g.__nirvanaGeomOp;
  try { delete g.__nirvanaGeomParse; delete g.__nirvanaGeomOp; } catch (e) {}

  // True once the DOM prelude says this realm is a Window: only there does
  // DOMMatrix take strings, stringify, have setMatrixValue, and have the
  // WebKitCSSMatrix alias.
  var windowRealm = false;
  var slots = new WeakMap();

  function defineGlobal(name, value) {
    Object.defineProperty(g, name, { value: value, writable: true, configurable: true, enumerable: false });
  }

  function domError(message, name) {
    if (typeof g.DOMException === 'function') return new g.DOMException(message, name);
    var e = new Error(message);
    e.name = name;
    return e;
  }

  // WebIDL: interface members are enumerable, the prototype carries
  // @@toStringTag, and the interface object's prototype is not writable.
  function finishInterface(ctor, name) {
    [ctor.prototype, ctor].forEach(function (target) {
      Object.getOwnPropertyNames(target).forEach(function (key) {
        if (key === 'constructor') return;
        if (target === ctor && (key === 'prototype' || key === 'length' || key === 'name')) return;
        var d = Object.getOwnPropertyDescriptor(target, key);
        d.enumerable = true;
        Object.defineProperty(target, key, d);
      });
    });
    Object.defineProperty(ctor.prototype, Symbol.toStringTag, { value: name, configurable: true });
    defineGlobal(name, ctor);
  }

  function slotOf(obj, kind, what) {
    var s = (obj !== null && (typeof obj === 'object' || typeof obj === 'function')) ? slots.get(obj) : undefined;
    if (s === undefined || s.kind !== kind) {
      throw new TypeError('Illegal invocation: ' + what + ' called on an object that is not a ' + kind);
    }
    return s;
  }

  // WebIDL dictionary conversion: undefined/null are an empty dictionary,
  // other non-objects are a TypeError.
  function dict(value, name) {
    if (value === undefined || value === null) return {};
    if (typeof value !== 'object' && typeof value !== 'function') {
      throw new TypeError('Failed to convert value to \'' + name + '\'.');
    }
    return value;
  }

  function num(v) { return +v; }
  function optNum(v, dflt) { return v === undefined ? dflt : +v; }

  // ---------------------------------------------------------------------------
  // DOMPointReadOnly / DOMPoint

  function pointInit(value) {
    var d = dict(value, 'DOMPointInit');
    var w = optNum(d.w, 1), x = optNum(d.x, 0), y = optNum(d.y, 0), z = optNum(d.z, 0);
    return { x: x, y: y, z: z, w: w };
  }

  function makePoint(proto, iface, x, y, z, w) {
    var p = Object.create(proto);
    slots.set(p, { kind: 'point', iface: iface, x: x, y: y, z: z, w: w });
    return p;
  }

  function pt(obj, what) { return slotOf(obj, 'point', what); }

  class DOMPointReadOnly {
    constructor(x = 0, y = 0, z = 0, w = 1) {
      slots.set(this, { kind: 'point', iface: 'DOMPointReadOnly', x: +x, y: +y, z: +z, w: +w });
    }
    static fromPoint(other = {}) {
      var p = pointInit(other);
      return makePoint(DOMPointReadOnly.prototype, 'DOMPointReadOnly', p.x, p.y, p.z, p.w);
    }
    get x() { return pt(this, 'x').x; }
    get y() { return pt(this, 'y').y; }
    get z() { return pt(this, 'z').z; }
    get w() { return pt(this, 'w').w; }
    matrixTransform(matrix = {}) {
      var s = pt(this, 'matrixTransform');
      var m = matrixInit(matrix);
      return transformPoint(m.m, s);
    }
    toJSON() {
      var s = pt(this, 'toJSON');
      return { x: s.x, y: s.y, z: s.z, w: s.w };
    }
  }

  class DOMPoint extends DOMPointReadOnly {
    constructor(x = 0, y = 0, z = 0, w = 1) {
      super(x, y, z, w);
      slots.get(this).iface = 'DOMPoint';
    }
    static fromPoint(other = {}) {
      var p = pointInit(other);
      return makePoint(DOMPoint.prototype, 'DOMPoint', p.x, p.y, p.z, p.w);
    }
    get x() { return pt(this, 'x').x; }
    set x(v) { pt(this, 'x').x = +v; }
    get y() { return pt(this, 'y').y; }
    set y(v) { pt(this, 'y').y = +v; }
    get z() { return pt(this, 'z').z; }
    set z(v) { pt(this, 'z').z = +v; }
    get w() { return pt(this, 'w').w; }
    set w(v) { pt(this, 'w').w = +v; }
  }

  // "Transform a point with a matrix": the point as a column vector,
  // pre-multiplied by the 4x4 matrix (summed in the spec's order).
  function transformPoint(m, p) {
    var x = p.x * m[0] + p.y * m[4] + p.z * m[8] + p.w * m[12];
    var y = p.x * m[1] + p.y * m[5] + p.z * m[9] + p.w * m[13];
    var z = p.x * m[2] + p.y * m[6] + p.z * m[10] + p.w * m[14];
    var w = p.x * m[3] + p.y * m[7] + p.z * m[11] + p.w * m[15];
    return makePoint(DOMPoint.prototype, 'DOMPoint', x, y, z, w);
  }

  // ---------------------------------------------------------------------------
  // DOMRectReadOnly / DOMRect

  function rectInit(value) {
    var d = dict(value, 'DOMRectInit');
    var height = optNum(d.height, 0), width = optNum(d.width, 0), x = optNum(d.x, 0), y = optNum(d.y, 0);
    return { x: x, y: y, width: width, height: height };
  }

  function makeRect(proto, iface, x, y, width, height) {
    var r = Object.create(proto);
    slots.set(r, { kind: 'rect', iface: iface, x: x, y: y, width: width, height: height });
    return r;
  }

  function rc(obj, what) { return slotOf(obj, 'rect', what); }

  class DOMRectReadOnly {
    constructor(x = 0, y = 0, width = 0, height = 0) {
      slots.set(this, { kind: 'rect', iface: 'DOMRectReadOnly', x: +x, y: +y, width: +width, height: +height });
    }
    static fromRect(other = {}) {
      var r = rectInit(other);
      return makeRect(DOMRectReadOnly.prototype, 'DOMRectReadOnly', r.x, r.y, r.width, r.height);
    }
    get x() { return rc(this, 'x').x; }
    get y() { return rc(this, 'y').y; }
    get width() { return rc(this, 'width').width; }
    get height() { return rc(this, 'height').height; }
    get top() { var s = rc(this, 'top'); return Math.min(s.y, s.y + s.height); }
    get right() { var s = rc(this, 'right'); return Math.max(s.x, s.x + s.width); }
    get bottom() { var s = rc(this, 'bottom'); return Math.max(s.y, s.y + s.height); }
    get left() { var s = rc(this, 'left'); return Math.min(s.x, s.x + s.width); }
    toJSON() {
      var s = rc(this, 'toJSON');
      return {
        x: s.x, y: s.y, width: s.width, height: s.height,
        top: Math.min(s.y, s.y + s.height), right: Math.max(s.x, s.x + s.width),
        bottom: Math.max(s.y, s.y + s.height), left: Math.min(s.x, s.x + s.width)
      };
    }
  }

  class DOMRect extends DOMRectReadOnly {
    constructor(x = 0, y = 0, width = 0, height = 0) {
      super(x, y, width, height);
      slots.get(this).iface = 'DOMRect';
    }
    static fromRect(other = {}) {
      var r = rectInit(other);
      return makeRect(DOMRect.prototype, 'DOMRect', r.x, r.y, r.width, r.height);
    }
    get x() { return rc(this, 'x').x; }
    set x(v) { rc(this, 'x').x = +v; }
    get y() { return rc(this, 'y').y; }
    set y(v) { rc(this, 'y').y = +v; }
    get width() { return rc(this, 'width').width; }
    set width(v) { rc(this, 'width').width = +v; }
    get height() { return rc(this, 'height').height; }
    set height(v) { rc(this, 'height').height = +v; }
  }

  // ---------------------------------------------------------------------------
  // DOMRectList

  var buildingList = false;
  class DOMRectList {
    constructor() {
      if (!buildingList) throw new TypeError('Illegal constructor');
    }
    get length() { return slotOf(this, 'rectlist', 'length').rects.length; }
    item(index) {
      var rects = slotOf(this, 'rectlist', 'item').rects;
      if (arguments.length < 1) throw new TypeError("Failed to execute 'item' on 'DOMRectList': 1 argument required, but only 0 present.");
      var i = index >>> 0;
      return i < rects.length ? rects[i] : null;
    }
  }
  if (typeof Symbol !== 'undefined' && Symbol.iterator) {
    DOMRectList.prototype[Symbol.iterator] = Array.prototype[Symbol.iterator];
  }

  function makeRectList(rects) {
    buildingList = true;
    var list;
    try { list = new DOMRectList(); } finally { buildingList = false; }
    var own = [];
    for (var i = 0; i < rects.length; i++) {
      var r = rects[i];
      own.push(slots.has(r) ? r : makeRect(DOMRect.prototype, 'DOMRect', +r.x || 0, +r.y || 0, +r.width || 0, +r.height || 0));
    }
    slots.set(list, { kind: 'rectlist', rects: own });
    for (var j = 0; j < own.length; j++) {
      Object.defineProperty(list, j, { value: own[j], enumerable: true, configurable: true, writable: false });
    }
    return list;
  }

  // ---------------------------------------------------------------------------
  // DOMQuad

  function qd(obj, what) { return slotOf(obj, 'quad', what); }

  function makeQuad(p1, p2, p3, p4) {
    var q = Object.create(DOMQuad.prototype);
    slots.set(q, { kind: 'quad', iface: 'DOMQuad', p1: p1, p2: p2, p3: p3, p4: p4 });
    return q;
  }

  function newPoint(init) {
    return makePoint(DOMPoint.prototype, 'DOMPoint', init.x, init.y, init.z, init.w);
  }

  class DOMQuad {
    constructor(p1 = {}, p2 = {}, p3 = {}, p4 = {}) {
      var a = pointInit(p1), b = pointInit(p2), c = pointInit(p3), d = pointInit(p4);
      slots.set(this, { kind: 'quad', iface: 'DOMQuad', p1: newPoint(a), p2: newPoint(b), p3: newPoint(c), p4: newPoint(d) });
    }
    static fromRect(other = {}) {
      var r = rectInit(other);
      return makeQuad(
        makePoint(DOMPoint.prototype, 'DOMPoint', r.x, r.y, 0, 1),
        makePoint(DOMPoint.prototype, 'DOMPoint', r.x + r.width, r.y, 0, 1),
        makePoint(DOMPoint.prototype, 'DOMPoint', r.x + r.width, r.y + r.height, 0, 1),
        makePoint(DOMPoint.prototype, 'DOMPoint', r.x, r.y + r.height, 0, 1));
    }
    static fromQuad(other = {}) {
      var d = dict(other, 'DOMQuadInit');
      var p1 = pointInit(d.p1), p2 = pointInit(d.p2), p3 = pointInit(d.p3), p4 = pointInit(d.p4);
      return makeQuad(newPoint(p1), newPoint(p2), newPoint(p3), newPoint(p4));
    }
    get p1() { return qd(this, 'p1').p1; }
    get p2() { return qd(this, 'p2').p2; }
    get p3() { return qd(this, 'p3').p3; }
    get p4() { return qd(this, 'p4').p4; }
    getBounds() {
      var s = qd(this, 'getBounds');
      var a = slots.get(s.p1), b = slots.get(s.p2), c = slots.get(s.p3), d = slots.get(s.p4);
      var left = Math.min(a.x, b.x, c.x, d.x), top = Math.min(a.y, b.y, c.y, d.y);
      var right = Math.max(a.x, b.x, c.x, d.x), bottom = Math.max(a.y, b.y, c.y, d.y);
      return makeRect(DOMRect.prototype, 'DOMRect', left, top, right - left, bottom - top);
    }
    toJSON() {
      var s = qd(this, 'toJSON');
      return { p1: s.p1, p2: s.p2, p3: s.p3, p4: s.p4 };
    }
  }

  // ---------------------------------------------------------------------------
  // DOMMatrixReadOnly / DOMMatrix

  // Column-major element order: m11 m12 m13 m14 m21 … m44.
  var ELEMENT = {
    m11: 0, m12: 1, m13: 2, m14: 3, m21: 4, m22: 5, m23: 6, m24: 7,
    m31: 8, m32: 9, m33: 10, m34: 11, m41: 12, m42: 13, m43: 14, m44: 15
  };
  var ALIAS = { a: 0, b: 1, c: 4, d: 5, e: 12, f: 13 };
  // Setting one of these to anything but ±0 makes the matrix 3D …
  var ZERO_3D = ['m13', 'm14', 'm23', 'm24', 'm31', 'm32', 'm34', 'm43'];
  // … and these to anything but 1.
  var ONE_3D = ['m33', 'm44'];

  function identityElements() { return [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]; }

  function elements2D(a, b, c, d, e, f) { return [a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, e, f, 0, 1]; }

  function mx(obj, what) { return slotOf(obj, 'matrix', what); }

  function makeMatrix(proto, iface, m, is2D) {
    var o = Object.create(proto);
    slots.set(o, { kind: 'matrix', iface: iface, m: m, is2D: !!is2D });
    return o;
  }

  function newDOMMatrix(m, is2D) { return makeMatrix(DOMMatrix.prototype, 'DOMMatrix', m, is2D); }

  function sameValueZero(a, b) { return a === b || (a !== a && b !== b); }

  // "Validate and fixup (2D)": a..f alias m11..m42 and must agree with them.
  function fixup2D(d) {
    var pairs = [['a', 'm11', 1], ['b', 'm12', 0], ['c', 'm21', 0], ['d', 'm22', 1], ['e', 'm41', 0], ['f', 'm42', 0]];
    for (var i = 0; i < pairs.length; i++) {
      var alias = d[pairs[i][0]], full = d[pairs[i][1]];
      if (alias !== undefined && full !== undefined && !sameValueZero(alias, full)) {
        throw new TypeError('DOMMatrixInit: ' + pairs[i][0] + ' and ' + pairs[i][1] + ' disagree');
      }
    }
    for (var j = 0; j < pairs.length; j++) {
      var p = pairs[j];
      if (d[p[1]] === undefined) d[p[1]] = d[p[0]] !== undefined ? d[p[0]] : p[2];
    }
    return d;
  }

  // Reads a DOMMatrix2DInit dictionary (members in lexicographic order).
  function read2DInit(value) {
    var src = dict(value, 'DOMMatrix2DInit');
    var d = {};
    ['a', 'b', 'c', 'd', 'e', 'f', 'm11', 'm12', 'm21', 'm22', 'm41', 'm42'].forEach(function (k) {
      d[k] = optNum(src[k], undefined);
    });
    return { src: src, d: d };
  }

  // DOMMatrix2DInit → validated 2D elements (used by canvas setTransform and
  // Path2D.addPath, which never look at the 3D members).
  function matrix2DInit(value) {
    var d = fixup2D(read2DInit(value).d);
    return elements2D(d.m11, d.m12, d.m21, d.m22, d.m41, d.m42);
  }

  // "Create a DOMMatrix from the dictionary": DOMMatrixInit → {m, is2D}.
  function matrixInit(value) {
    var r = read2DInit(value), src = r.src, d = r.d;
    var is2D = src.is2D === undefined ? undefined : !!src.is2D;
    ['m13', 'm14', 'm23', 'm24', 'm31', 'm32', 'm33', 'm34', 'm43', 'm44'].forEach(function (k) {
      d[k] = optNum(src[k], ONE_3D.indexOf(k) >= 0 ? 1 : 0);
    });
    fixup2D(d);
    var threeD = ZERO_3D.some(function (k) { return d[k] !== 0; }) || d.m33 !== 1 || d.m44 !== 1;
    if (is2D === true && threeD) {
      throw new TypeError('DOMMatrixInit: is2D is true but a 3D member is set');
    }
    if (is2D === undefined) is2D = !threeD;
    if (is2D) return { m: elements2D(d.m11, d.m12, d.m21, d.m22, d.m41, d.m42), is2D: true };
    return {
      m: [d.m11, d.m12, d.m13, d.m14, d.m21, d.m22, d.m23, d.m24, d.m31, d.m32, d.m33, d.m34, d.m41, d.m42, d.m43, d.m44],
      is2D: false
    };
  }

  function parseString(text) {
    if (!windowRealm) throw new TypeError('DOMMatrix: string arguments are only supported in Window');
    var r = parseNative(text);
    if (typeof r === 'string') throw domError('Failed to parse \'' + text + '\': ' + r, 'SyntaxError');
    return { m: Array.prototype.slice.call(r, 1), is2D: r[0] };
  }

  function fromSequence(seq) {
    if (seq.length === 6) return { m: elements2D(seq[0], seq[1], seq[2], seq[3], seq[4], seq[5]), is2D: true };
    if (seq.length === 16) return { m: seq.slice(0, 16), is2D: false };
    throw new TypeError('DOMMatrix: a sequence must have 6 or 16 elements, not ' + seq.length);
  }

  // The (DOMString or sequence<unrestricted double>) constructor argument.
  function initState(init) {
    if (init === undefined) return { m: identityElements(), is2D: true };
    if (init !== null && (typeof init === 'object' || typeof init === 'function')) {
      var iter = init[Symbol.iterator];
      if (iter !== undefined && iter !== null) {
        if (typeof iter !== 'function') throw new TypeError('DOMMatrix: @@iterator is not callable');
        var seq = [];
        var it = iter.call(init);
        for (;;) {
          var step = it.next();
          if (step.done) break;
          seq.push(+step.value);
        }
        return fromSequence(seq);
      }
    }
    return parseString(String(init));
  }

  function typedArrayState(arr, kind) {
    if (Object.prototype.toString.call(arr) !== '[object ' + kind + ']') {
      throw new TypeError('Argument is not a ' + kind);
    }
    return fromSequence(Array.prototype.slice.call(arr));
  }

  // Applies one native operation to a copy of `s` (or to `s` itself).
  function applyOp(s, op, args, inPlace) {
    var r = opNative(op, s.is2D, s.m, args);
    var m = Array.prototype.slice.call(r, 1);
    if (inPlace) {
      s.m = m;
      s.is2D = r[0];
      return null;
    }
    return { m: m, is2D: r[0] };
  }

  function result(s, op, args) {
    var r = applyOp(s, op, args, false);
    return newDOMMatrix(r.m, r.is2D);
  }

  function rotateArgs(rotX, rotY, rotZ) {
    var x = +rotX;
    var y = rotY === undefined ? undefined : +rotY;
    var z = rotZ === undefined ? undefined : +rotZ;
    if (y === undefined && z === undefined) return [0, 0, x];
    return [x, y === undefined ? 0 : y, z === undefined ? 0 : z];
  }

  function scaleArgs(scaleX, scaleY, scaleZ, originX, originY, originZ) {
    var sx = +scaleX;
    var sy = scaleY === undefined ? sx : +scaleY;
    return [sx, sy, +scaleZ, +originX, +originY, +originZ];
  }

  function multiplyArgs(other) {
    var o = matrixInit(other);
    var list = o.m.slice();
    list.push(o.is2D);
    return list;
  }

  function stringify(s) {
    var m = s.m;
    for (var i = 0; i < 16; i++) {
      if (!isFinite(m[i])) throw domError('Cannot stringify a matrix with non-finite values', 'InvalidStateError');
    }
    if (s.is2D) return 'matrix(' + [m[0], m[1], m[4], m[5], m[12], m[13]].map(String).join(', ') + ')';
    return 'matrix3d(' + m.map(String).join(', ') + ')';
  }

  function isIdentity(m) {
    return m[0] === 1 && m[1] === 0 && m[2] === 0 && m[3] === 0 &&
      m[4] === 0 && m[5] === 1 && m[6] === 0 && m[7] === 0 &&
      m[8] === 0 && m[9] === 0 && m[10] === 1 && m[11] === 0 &&
      m[12] === 0 && m[13] === 0 && m[14] === 0 && m[15] === 1;
  }

  class DOMMatrixReadOnly {
    // `init` is optional, so the interface object's length is 0.
    constructor(init = undefined) {
      var st = initState(init);
      slots.set(this, { kind: 'matrix', iface: 'DOMMatrixReadOnly', m: st.m, is2D: st.is2D });
    }
    static fromMatrix(other = {}) {
      var st = matrixInit(other);
      return makeMatrix(DOMMatrixReadOnly.prototype, 'DOMMatrixReadOnly', st.m, st.is2D);
    }
    static fromFloat32Array(array32) {
      var st = typedArrayState(array32, 'Float32Array');
      return makeMatrix(DOMMatrixReadOnly.prototype, 'DOMMatrixReadOnly', st.m, st.is2D);
    }
    static fromFloat64Array(array64) {
      var st = typedArrayState(array64, 'Float64Array');
      return makeMatrix(DOMMatrixReadOnly.prototype, 'DOMMatrixReadOnly', st.m, st.is2D);
    }
    get is2D() { return mx(this, 'is2D').is2D; }
    get isIdentity() { return isIdentity(mx(this, 'isIdentity').m); }
    translate(tx = 0, ty = 0, tz = 0) {
      return result(mx(this, 'translate'), 'translate', [+tx, +ty, +tz]);
    }
    scale(scaleX = 1, scaleY, scaleZ = 1, originX = 0, originY = 0, originZ = 0) {
      return result(mx(this, 'scale'), 'scale', scaleArgs(scaleX, scaleY, scaleZ, originX, originY, originZ));
    }
    scaleNonUniform(scaleX = 1, scaleY = 1) {
      return result(mx(this, 'scaleNonUniform'), 'scale', [+scaleX, +scaleY, 1, 0, 0, 0]);
    }
    scale3d(scale = 1, originX = 0, originY = 0, originZ = 0) {
      return result(mx(this, 'scale3d'), 'scale3d', [+scale, +originX, +originY, +originZ]);
    }
    rotate(rotX = 0, rotY, rotZ) {
      return result(mx(this, 'rotate'), 'rotate', rotateArgs(rotX, rotY, rotZ));
    }
    rotateFromVector(x = 0, y = 0) {
      return result(mx(this, 'rotateFromVector'), 'rotateFromVector', [+x, +y]);
    }
    rotateAxisAngle(x = 0, y = 0, z = 0, angle = 0) {
      return result(mx(this, 'rotateAxisAngle'), 'rotateAxisAngle', [+x, +y, +z, +angle]);
    }
    skewX(sx = 0) { return result(mx(this, 'skewX'), 'skewX', [+sx]); }
    skewY(sy = 0) { return result(mx(this, 'skewY'), 'skewY', [+sy]); }
    multiply(other = {}) {
      var s = mx(this, 'multiply');
      return result(s, 'multiply', multiplyArgs(other));
    }
    flipX() { return result(mx(this, 'flipX'), 'flipX', []); }
    flipY() { return result(mx(this, 'flipY'), 'flipY', []); }
    inverse() { return result(mx(this, 'inverse'), 'invert', []); }
    transformPoint(point = {}) {
      var s = mx(this, 'transformPoint');
      return transformPoint(s.m, pointInit(point));
    }
    toFloat32Array() { return new Float32Array(mx(this, 'toFloat32Array').m); }
    toFloat64Array() { return new Float64Array(mx(this, 'toFloat64Array').m); }
    toJSON() {
      var s = mx(this, 'toJSON'), m = s.m;
      return {
        a: m[0], b: m[1], c: m[4], d: m[5], e: m[12], f: m[13],
        m11: m[0], m12: m[1], m13: m[2], m14: m[3], m21: m[4], m22: m[5], m23: m[6], m24: m[7],
        m31: m[8], m32: m[9], m33: m[10], m34: m[11], m41: m[12], m42: m[13], m43: m[14], m44: m[15],
        is2D: s.is2D, isIdentity: isIdentity(m)
      };
    }
  }

  // Read-only element accessors a..f and m11..m44.
  Object.keys(ALIAS).concat(Object.keys(ELEMENT)).forEach(function (name) {
    var index = name in ALIAS ? ALIAS[name] : ELEMENT[name];
    Object.defineProperty(DOMMatrixReadOnly.prototype, name, {
      get: Object.defineProperty(function () { return mx(this, name).m[index]; }, 'name', { value: 'get ' + name }),
      configurable: true, enumerable: true
    });
  });

  class DOMMatrix extends DOMMatrixReadOnly {
    constructor(init = undefined) {
      super(init);
      slots.get(this).iface = 'DOMMatrix';
    }
    static fromMatrix(other = {}) {
      var st = matrixInit(other);
      return newDOMMatrix(st.m, st.is2D);
    }
    static fromFloat32Array(array32) {
      var st = typedArrayState(array32, 'Float32Array');
      return newDOMMatrix(st.m, st.is2D);
    }
    static fromFloat64Array(array64) {
      var st = typedArrayState(array64, 'Float64Array');
      return newDOMMatrix(st.m, st.is2D);
    }
    multiplySelf(other = {}) {
      var s = mx(this, 'multiplySelf');
      applyOp(s, 'multiply', multiplyArgs(other), true);
      return this;
    }
    preMultiplySelf(other = {}) {
      var s = mx(this, 'preMultiplySelf');
      applyOp(s, 'preMultiply', multiplyArgs(other), true);
      return this;
    }
    translateSelf(tx = 0, ty = 0, tz = 0) {
      applyOp(mx(this, 'translateSelf'), 'translate', [+tx, +ty, +tz], true);
      return this;
    }
    scaleSelf(scaleX = 1, scaleY, scaleZ = 1, originX = 0, originY = 0, originZ = 0) {
      applyOp(mx(this, 'scaleSelf'), 'scale', scaleArgs(scaleX, scaleY, scaleZ, originX, originY, originZ), true);
      return this;
    }
    scale3dSelf(scale = 1, originX = 0, originY = 0, originZ = 0) {
      applyOp(mx(this, 'scale3dSelf'), 'scale3d', [+scale, +originX, +originY, +originZ], true);
      return this;
    }
    rotateSelf(rotX = 0, rotY, rotZ) {
      applyOp(mx(this, 'rotateSelf'), 'rotate', rotateArgs(rotX, rotY, rotZ), true);
      return this;
    }
    rotateFromVectorSelf(x = 0, y = 0) {
      applyOp(mx(this, 'rotateFromVectorSelf'), 'rotateFromVector', [+x, +y], true);
      return this;
    }
    rotateAxisAngleSelf(x = 0, y = 0, z = 0, angle = 0) {
      applyOp(mx(this, 'rotateAxisAngleSelf'), 'rotateAxisAngle', [+x, +y, +z, +angle], true);
      return this;
    }
    skewXSelf(sx = 0) {
      applyOp(mx(this, 'skewXSelf'), 'skewX', [+sx], true);
      return this;
    }
    skewYSelf(sy = 0) {
      applyOp(mx(this, 'skewYSelf'), 'skewY', [+sy], true);
      return this;
    }
    invertSelf() {
      applyOp(mx(this, 'invertSelf'), 'invert', [], true);
      return this;
    }
  }

  // Writable element accessors; writing a 3D-only element can only ever
  // clear "is 2D".
  Object.keys(ALIAS).concat(Object.keys(ELEMENT)).forEach(function (name) {
    var index = name in ALIAS ? ALIAS[name] : ELEMENT[name];
    var zero3D = ZERO_3D.indexOf(name) >= 0, one3D = ONE_3D.indexOf(name) >= 0;
    Object.defineProperty(DOMMatrix.prototype, name, {
      get: Object.defineProperty(function () { return mx(this, name).m[index]; }, 'name', { value: 'get ' + name }),
      set: Object.defineProperty(function (v) {
        var s = mx(this, name);
        var n = +v;
        s.m[index] = n;
        if ((zero3D && n !== 0) || (one3D && n !== 1)) s.is2D = false;
      }, 'name', { value: 'set ' + name }),
      configurable: true, enumerable: true
    });
  });

  [
    [DOMPointReadOnly, 'DOMPointReadOnly'], [DOMPoint, 'DOMPoint'],
    [DOMRectReadOnly, 'DOMRectReadOnly'], [DOMRect, 'DOMRect'], [DOMRectList, 'DOMRectList'],
    [DOMQuad, 'DOMQuad'], [DOMMatrixReadOnly, 'DOMMatrixReadOnly'], [DOMMatrix, 'DOMMatrix']
  ].forEach(function (pair) { finishInterface(pair[0], pair[1]); });

  // ---------------------------------------------------------------------------
  // Structured serialization (used by structuredClone/postMessage).

  function serialize(obj) {
    var s = (obj !== null && typeof obj === 'object') ? slots.get(obj) : undefined;
    if (s === undefined) return undefined;
    switch (s.kind) {
      case 'point': return [s.iface, s.x, s.y, s.z, s.w];
      case 'rect': return [s.iface, s.x, s.y, s.width, s.height];
      case 'quad': {
        var out = ['DOMQuad'];
        [s.p1, s.p2, s.p3, s.p4].forEach(function (p) {
          var ps = slots.get(p);
          out.push(ps.x, ps.y, ps.z, ps.w);
        });
        return out;
      }
      // A 2D matrix serializes only a..f; the other elements come back as identity.
      // Branded but not serializable: the clone throws DataCloneError.
      case 'rectlist': return null;
      case 'matrix':
        if (s.is2D) return [s.iface, 1, s.m[0], s.m[1], s.m[4], s.m[5], s.m[12], s.m[13]];
        return [s.iface, 0].concat(s.m);
      default: return undefined;
    }
  }

  // The 16 elements of a serialized matrix ([is2D, a..f] or [is2D, m11..m44]).
  function clonedElements(v) {
    if (v[0] !== 1) return Array.prototype.slice.call(v, 1, 17);
    return [v[1], v[2], 0, 0, v[3], v[4], 0, 0, 0, 0, 1, 0, v[5], v[6], 0, 1];
  }

  function deserialize(iface, v) {
    switch (iface) {
      case 'DOMPointReadOnly': return makePoint(DOMPointReadOnly.prototype, iface, v[0], v[1], v[2], v[3]);
      case 'DOMPoint': return makePoint(DOMPoint.prototype, iface, v[0], v[1], v[2], v[3]);
      case 'DOMRectReadOnly': return makeRect(DOMRectReadOnly.prototype, iface, v[0], v[1], v[2], v[3]);
      case 'DOMRect': return makeRect(DOMRect.prototype, iface, v[0], v[1], v[2], v[3]);
      case 'DOMQuad': {
        var ps = [];
        for (var i = 0; i < 4; i++) {
          ps.push(makePoint(DOMPoint.prototype, 'DOMPoint', v[i * 4], v[i * 4 + 1], v[i * 4 + 2], v[i * 4 + 3]));
        }
        return makeQuad(ps[0], ps[1], ps[2], ps[3]);
      }
      case 'DOMMatrixReadOnly':
        return makeMatrix(DOMMatrixReadOnly.prototype, iface, clonedElements(v), v[0] === 1);
      case 'DOMMatrix':
        return makeMatrix(DOMMatrix.prototype, iface, clonedElements(v), v[0] === 1);
      default: return undefined;
    }
  }

  Object.defineProperty(g, '__nirvanaPlatformSerialize', { value: serialize, configurable: true });
  Object.defineProperty(g, '__nirvanaPlatformDeserialize', {
    value: function (iface, values) { return deserialize(String(iface), values); },
    configurable: true
  });

  // Hooks for other bindings (canvas transforms, layout rects).
  Object.defineProperty(g, '__nirvanaGeometry', {
    value: {
      matrixInit: matrixInit,
      matrix2DInit: matrix2DInit,
      newMatrix: function (m, is2D) { return newDOMMatrix(m.slice(0, 16), is2D); },
      elementsOf: function (matrix) { return mx(matrix, 'elements').m.slice(); },
      rect: function (x, y, w, h) { return makeRect(DOMRect.prototype, 'DOMRect', +x, +y, +w, +h); },
      rectList: makeRectList,
      quadFromRect: function (x, y, w, h) { return DOMQuad.fromRect({ x: x, y: y, width: w, height: h }); }
    },
    configurable: true
  });

  Object.defineProperty(g, '__nirvanaMakeDOMRect', {
    value: function (x, y, w, h) { return makeRect(DOMRect.prototype, 'DOMRect', +x, +y, +w, +h); },
    configurable: true
  });

  // Window-only members; the DOM prelude calls this once in a Window realm.
  Object.defineProperty(g, '__nirvanaGeomWindow', {
    configurable: true,
    value: function () {
      if (windowRealm) return;
      windowRealm = true;
      Object.defineProperty(DOMMatrixReadOnly.prototype, 'toString', {
        value: function toString() { return stringify(mx(this, 'toString')); },
        writable: true, enumerable: true, configurable: true
      });
      Object.defineProperty(DOMMatrix.prototype, 'setMatrixValue', {
        value: function setMatrixValue(transformList) {
          var s = mx(this, 'setMatrixValue');
          if (arguments.length < 1) throw new TypeError("Failed to execute 'setMatrixValue' on 'DOMMatrix': 1 argument required, but only 0 present.");
          var st = parseString(String(transformList));
          s.m = st.m;
          s.is2D = st.is2D;
          return this;
        },
        writable: true, enumerable: true, configurable: true
      });
      defineGlobal('WebKitCSSMatrix', DOMMatrix);
      // [LegacyWindowAlias]
      defineGlobal('SVGPoint', DOMPoint);
      defineGlobal('SVGRect', DOMRect);
      defineGlobal('SVGMatrix', DOMMatrix);
    }
  });
})();
