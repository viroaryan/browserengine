// Canvas 2D for Nirvana.
//
// Scripts draw through a CanvasRenderingContext2D that records commands. Path points are
// transformed when they are added (as the spec requires), so the engine only ever sees
// device-space geometry. `__nirvanaCanvasFlush()` hands the engine every canvas that
// changed since the last frame; the engine rasterises them with tiny-skia and paints the
// bitmap like an image. Pixel read-back (getImageData, toDataURL, toBlob) rasterises the
// recorded commands through the engine (`__nirvanaCanvasRead` / `__nirvanaCanvasPng`); a
// canvas that drew an image from another origin can't be read (it is not origin-clean).
(function (g) {
  'use strict';
  if (!g.HTMLCanvasElement || g.__nirvanaCanvasInstalled) return;
  Object.defineProperty(g, '__nirvanaCanvasInstalled', { value: true });

  var MAX_OPS = 20000;
  var canvases = [];
  var nextKey = 1;
  var measureNative = g.__nirvanaMeasureText;

  function esc(s) { return encodeURIComponent(String(s)); }
  function fmt(n) { n = +n; return isFinite(n) ? String(Math.round(n * 100) / 100) : '0'; }
  function dimAttr(el, name, dflt) {
    var v = parseInt(el.getAttribute(name), 10);
    return isNaN(v) || v < 0 ? dflt : v;
  }

  // ---- Font parsing: "italic bold 12px/1.2 Arial, sans-serif" ----
  function parseFont(str) {
    var out = { size: 10, weight: 400, italic: false, family: 'sans-serif' };
    var m = /(?:^|\s)([\d.]+)(px|pt|em|rem|%)?(?:\s*\/\s*[^\s]+)?\s+(.+)$/.exec(String(str || '').trim());
    if (!m) return out;
    var size = parseFloat(m[1]), unit = m[2] || 'px';
    if (unit === 'pt') size = size * 4 / 3;
    else if (unit === 'em' || unit === 'rem') size = size * 16;
    else if (unit === '%') size = size * 16 / 100;
    out.size = size > 0 ? size : 10;
    out.family = m[3];
    var pre = String(str || '').trim().slice(0, m.index).toLowerCase();
    if (/\bitalic\b|\boblique\b/.test(pre)) out.italic = true;
    var w = /\b([1-9]00)\b/.exec(pre);
    if (w) out.weight = +w[1];
    else if (/\bbold(er)?\b/.test(pre)) out.weight = 700;
    else if (/\blighter\b/.test(pre)) out.weight = 300;
    return out;
  }
  function measure(fontStr, text) {
    var f = parseFont(fontStr);
    if (typeof measureNative === 'function') {
      var w = measureNative(f.family, f.weight, f.italic, f.size, String(text));
      if (typeof w === 'number' && isFinite(w)) return w;
    }
    return String(text).length * f.size * 0.55;
  }

  // ---- Matrices: [a, b, c, d, e, f] ----
  function mul(m, n) {
    return [m[0] * n[0] + m[2] * n[1], m[1] * n[0] + m[3] * n[1],
            m[0] * n[2] + m[2] * n[3], m[1] * n[2] + m[3] * n[3],
            m[0] * n[4] + m[2] * n[5] + m[4], m[1] * n[4] + m[3] * n[5] + m[5]];
  }
  function apply(m, x, y) { return [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]; }
  function finite() { for (var i = 0; i < arguments.length; i++) if (!isFinite(arguments[i])) return false; return true; }

  // ---- Gradients and patterns ----
  function CanvasGradient(kind, coords) { this._k = kind; this._c = coords; this._s = []; }
  CanvasGradient.prototype.addColorStop = function (offset, color) {
    offset = +offset;
    if (!(offset >= 0 && offset <= 1)) throw new g.DOMException('Offset out of range', 'IndexSizeError');
    this._s.push([offset, String(color)]);
  };
  // A pattern keeps its image, its repetition and its own transform (setTransform), which
  // applies in pattern space before the context's transform at the time of the fill.
  function CanvasPattern(src, rep) {
    this._src = src; this._rep = rep; this._m = [1, 0, 0, 1, 0, 0]; this._tainted = !!(src && src.tainted);
  }
  CanvasPattern.prototype.setTransform = function (t) {
    var geom = g.__nirvanaGeometry, el;
    if (geom) el = geom.matrix2DInit(t);
    else {
      t = t || {};
      el = [t.a === undefined ? 1 : +t.a, t.b === undefined ? 0 : +t.b, 0, 0, t.c === undefined ? 0 : +t.c, t.d === undefined ? 1 : +t.d, 0, 0, 0, 0, 1, 0, t.e === undefined ? 0 : +t.e, t.f === undefined ? 0 : +t.f, 0, 1];
    }
    if (finite(el[0], el[1], el[4], el[5], el[12], el[13])) this._m = [el[0], el[1], el[4], el[5], el[12], el[13]];
  };
  g.CanvasGradient = CanvasGradient;
  g.CanvasPattern = CanvasPattern;

  function styleToken(style, m) {
    if (style instanceof CanvasGradient) {
      var parts = [style._k + ':' + style._c.map(fmt).join(',') + ':' + m.map(fmt).join(',')];
      for (var i = 0; i < style._s.length; i++) parts.push(fmt(style._s[i][0]) + '|' + style._s[i][1]);
      return esc(parts.join(';'));
    }
    if (style instanceof CanvasPattern) return esc('p:' + style._rep + ':' + mul(m, style._m).map(fmt).join(',') + ':' + style._src.key);
    return esc('c:' + style);
  }

  // ---- Path2D: device-space segments once a transform is applied ----
  function Path2D(init) {
    this._ops = []; // user-space ops: [cmd, ...numbers]
    if (init instanceof Path2D) this._ops = init._ops.slice();
    else if (typeof init === 'string') parseSvgPath(this, init);
  }
  function pathMethods(P, push) {
    P.moveTo = function (x, y) { if (finite(x, y)) push(this, ['M', +x, +y]); };
    P.lineTo = function (x, y) { if (finite(x, y)) push(this, ['L', +x, +y]); };
    P.closePath = function () { push(this, ['Z']); };
    P.quadraticCurveTo = function (cx, cy, x, y) { if (finite(cx, cy, x, y)) push(this, ['Q', +cx, +cy, +x, +y]); };
    P.bezierCurveTo = function (a, b, c, d, x, y) { if (finite(a, b, c, d, x, y)) push(this, ['C', +a, +b, +c, +d, +x, +y]); };
    P.rect = function (x, y, w, h) {
      if (!finite(x, y, w, h)) return;
      push(this, ['M', +x, +y]); push(this, ['L', x + w, +y]); push(this, ['L', x + w, y + h]);
      push(this, ['L', +x, y + h]); push(this, ['Z']); push(this, ['M', +x, +y]);
    };
    P.roundRect = function (x, y, w, h, radii) {
      var r = radii;
      if (Array.isArray(r)) r = r.length ? r[0] : 0;
      if (r && typeof r === 'object') r = r.x || 0;
      r = Math.max(0, Math.min(+r || 0, Math.abs(w) / 2, Math.abs(h) / 2));
      if (!r) return this.rect(x, y, w, h);
      this.moveTo(x + r, y);
      this.arcTo(x + w, y, x + w, y + h, r);
      this.arcTo(x + w, y + h, x, y + h, r);
      this.arcTo(x, y + h, x, y, r);
      this.arcTo(x, y, x + w, y, r);
      this.closePath();
    };
    P.arc = function (cx, cy, r, a0, a1, ccw) { this.ellipse(cx, cy, r, r, 0, a0, a1, ccw); };
    P.ellipse = function (cx, cy, rx, ry, rot, a0, a1, ccw) {
      if (!finite(cx, cy, rx, ry, rot, a0, a1)) return;
      if (rx < 0 || ry < 0) throw new g.DOMException('Negative radius', 'IndexSizeError');
      var tau = Math.PI * 2, sweep = a1 - a0;
      if (!ccw && sweep >= tau) sweep = tau;
      else if (ccw && -sweep >= tau) sweep = -tau;
      else {
        if (!ccw) { sweep = ((sweep % tau) + tau) % tau; }
        else { sweep = -(((-sweep % tau) + tau) % tau); }
      }
      var cosR = Math.cos(rot), sinR = Math.sin(rot);
      function pt(t) {
        var x = rx * Math.cos(t), y = ry * Math.sin(t);
        return [cx + x * cosR - y * sinR, cy + x * sinR + y * cosR];
      }
      var start = pt(a0);
      push(this, [this.__hasPoint && this.__hasPoint() ? 'L' : 'M', start[0], start[1]]);
      var segs = Math.max(1, Math.ceil(Math.abs(sweep) / (Math.PI / 2)));
      var step = sweep / segs, k = 4 / 3 * Math.tan(step / 4);
      for (var i = 0; i < segs; i++) {
        var t0 = a0 + i * step, t1 = t0 + step;
        var d0 = [-rx * Math.sin(t0), ry * Math.cos(t0)], d1 = [-rx * Math.sin(t1), ry * Math.cos(t1)];
        var p0 = pt(t0), p1 = pt(t1);
        var c0 = [p0[0] + k * (d0[0] * cosR - d0[1] * sinR), p0[1] + k * (d0[0] * sinR + d0[1] * cosR)];
        var c1 = [p1[0] - k * (d1[0] * cosR - d1[1] * sinR), p1[1] - k * (d1[0] * sinR + d1[1] * cosR)];
        push(this, ['C', c0[0], c0[1], c1[0], c1[1], p1[0], p1[1]]);
      }
    };
    P.arcTo = function (x1, y1, x2, y2, r) {
      if (!finite(x1, y1, x2, y2, r)) return;
      var p0 = this.__lastUserPoint ? this.__lastUserPoint() : null;
      if (!p0) { this.moveTo(x1, y1); return; }
      var x0 = p0[0], y0 = p0[1];
      var v1x = x0 - x1, v1y = y0 - y1, v2x = x2 - x1, v2y = y2 - y1;
      var l1 = Math.hypot(v1x, v1y), l2 = Math.hypot(v2x, v2y);
      var cross = v1x * v2y - v1y * v2x;
      if (!r || l1 === 0 || l2 === 0 || Math.abs(cross) < 1e-9) { this.lineTo(x1, y1); return; }
      var angle = Math.acos(Math.max(-1, Math.min(1, (v1x * v2x + v1y * v2y) / (l1 * l2))));
      var dist = r / Math.tan(angle / 2);
      var t1x = x1 + v1x / l1 * dist, t1y = y1 + v1y / l1 * dist;
      var t2x = x1 + v2x / l2 * dist, t2y = y1 + v2y / l2 * dist;
      var bis = r / Math.sin(angle / 2);
      var bx = v1x / l1 + v2x / l2, by = v1y / l1 + v2y / l2, bl = Math.hypot(bx, by);
      var ccx = x1 + bx / bl * bis, ccy = y1 + by / bl * bis;
      var a0 = Math.atan2(t1y - ccy, t1x - ccx), a1 = Math.atan2(t2y - ccy, t2x - ccx);
      this.lineTo(t1x, t1y);
      this.arc(ccx, ccy, r, a0, a1, cross > 0);
    };
  }
  function pathPush(p, op) { p._ops.push(op); }
  pathMethods(Path2D.prototype, pathPush);
  Path2D.prototype.__lastUserPoint = function () {
    for (var i = this._ops.length - 1; i >= 0; i--) {
      var o = this._ops[i];
      if (o[0] !== 'Z' && o.length >= 3) return [o[o.length - 2], o[o.length - 1]];
    }
    return null;
  };
  Path2D.prototype.__hasPoint = function () { return this._ops.length > 0; };
  // addPath(path, optional DOMMatrix2DInit transform = {}): the dictionary is
  // validated (TypeError on conflicting members); a non-finite or missing
  // transform adds the path unchanged per the spec's "ignore" rule.
  Path2D.prototype.addPath = function (p, transform) {
    if (!(p instanceof Path2D)) throw new TypeError("Failed to execute 'addPath' on 'Path2D': parameter 1 is not of type 'Path2D'.");
    var geom = g.__nirvanaGeometry;
    var el = geom ? geom.matrix2DInit(transform) : null;
    var ops = p._ops;
    if (!el || !finite(el[0], el[1], el[4], el[5], el[12], el[13]) ||
        (el[0] === 1 && el[1] === 0 && el[4] === 0 && el[5] === 1 && el[12] === 0 && el[13] === 0)) {
      this._ops = this._ops.concat(ops.map(function (o) { return o.slice(); }));
      return;
    }
    var a = el[0], b = el[1], c = el[4], d = el[5], e = el[12], f = el[13];
    for (var i = 0; i < ops.length; i++) {
      var o = ops[i].slice();
      for (var k = 1; k + 1 < o.length; k += 2) {
        var x = o[k], y = o[k + 1];
        o[k] = a * x + c * y + e;
        o[k + 1] = b * x + d * y + f;
      }
      this._ops.push(o);
    }
  };
  g.Path2D = Path2D;

  function parseSvgPath(path, d) {
    var re = /([MmLlHhVvCcSsQqTtZzAa])|(-?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?)/g, tok, cmd = null, nums = [];
    var cx = 0, cy = 0, sx = 0, sy = 0;
    var tokens = [];
    while ((tok = re.exec(d))) tokens.push(tok[1] || +tok[2]);
    var i = 0;
    function n() { return +tokens[i++]; }
    while (i < tokens.length) {
      if (typeof tokens[i] === 'string') cmd = tokens[i++];
      if (!cmd) break;
      var rel = cmd === cmd.toLowerCase() && cmd !== 'z' ? 1 : 0;
      switch (cmd.toUpperCase()) {
        case 'M': cx = n() + (rel ? cx : 0); cy = n() + (rel ? cy : 0); sx = cx; sy = cy; path.moveTo(cx, cy); cmd = rel ? 'l' : 'L'; break;
        case 'L': cx = n() + (rel ? cx : 0); cy = n() + (rel ? cy : 0); path.lineTo(cx, cy); break;
        case 'H': cx = n() + (rel ? cx : 0); path.lineTo(cx, cy); break;
        case 'V': cy = n() + (rel ? cy : 0); path.lineTo(cx, cy); break;
        case 'C': { var a = n() + (rel ? cx : 0), b = n() + (rel ? cy : 0), c = n() + (rel ? cx : 0), e = n() + (rel ? cy : 0);
          cx = n() + (rel ? cx : 0); cy = n() + (rel ? cy : 0); path.bezierCurveTo(a, b, c, e, cx, cy); break; }
        case 'Q': { var qa = n() + (rel ? cx : 0), qb = n() + (rel ? cy : 0);
          cx = n() + (rel ? cx : 0); cy = n() + (rel ? cy : 0); path.quadraticCurveTo(qa, qb, cx, cy); break; }
        case 'Z': path.closePath(); cx = sx; cy = sy; cmd = null; break;
        default: // S, T, A: approximate with a straight segment to the end point.
          var count = { S: 4, T: 2, A: 7 }[cmd.toUpperCase()] || 2;
          var vals = []; for (var k = 0; k < count; k++) vals.push(n());
          cx = vals[count - 2] + (rel ? cx : 0); cy = vals[count - 1] + (rel ? cy : 0); path.lineTo(cx, cy);
      }
      if (i < tokens.length && typeof tokens[i] !== 'string' && cmd === null) break;
    }
  }

  // ---- The context ----
  function defaultState() {
    return {
      m: [1, 0, 0, 1, 0, 0], fill: '#000000', stroke: '#000000', alpha: 1, lw: 1,
      cap: 'butt', join: 'miter', miter: 10, dash: [], dashOff: 0, font: '10px sans-serif',
      align: 'start', baseline: 'alphabetic', comp: 'source-over', direction: 'inherit',
      shadowBlur: 0, shadowColor: 'rgba(0, 0, 0, 0)', shadowOffsetX: 0, shadowOffsetY: 0,
      smoothing: true, filter: 'none', letterSpacing: '0px', wordSpacing: '0px', fontKerning: 'auto'
    };
  }
  function copyState(s) {
    var o = {}; for (var k in s) o[k] = s[k];
    o.m = s.m.slice(); o.dash = s.dash.slice();
    return o;
  }

  function Ctx(canvas) {
    Object.defineProperty(this, 'canvas', { value: canvas, enumerable: true });
    this._st = defaultState();
    this._stack = [];
    this._path = []; // device-space ops
    this._user = null; // last user-space point, for arcTo
    this._rec = canvas.__nirvanaCanvas;
  }
  var C = Ctx.prototype;
  g.CanvasRenderingContext2D = Ctx;

  function rec(ctx, line) {
    var r = ctx._rec;
    if (r.ops.length >= MAX_OPS) return;
    // Drawing ops carry the shadow in force: an `H` line before them when it changed.
    var c0 = line.charAt(0);
    if ((c0 === 'F' || c0 === 'S' || c0 === 'T' || c0 === 'I') && line.charAt(1) === ' ') {
      var st = ctx._st;
      // ... and the filter in force (`G <css filter>`).
      var gl = 'G ' + esc(String(st.filter));
      if (r.lastFilter !== gl) { r.ops.push(gl); r.lastFilter = gl; }
      var h = 'H ' + fmt(st.shadowBlur) + ' ' + esc(String(st.shadowColor)) + ' ' + fmt(st.shadowOffsetX) + ' ' + fmt(st.shadowOffsetY);
      if (r.lastShadow !== h) { r.ops.push(h); r.lastShadow = h; }
    }
    r.ops.push(line);
    r.dirty = true;
    r.ver = (r.ver | 0) + 1;
  }
  function devicePath(ctx, ops, m) {
    var out = [];
    for (var i = 0; i < ops.length; i++) {
      var o = ops[i], seg = [o[0]];
      for (var j = 1; j < o.length; j += 2) {
        var p = apply(m, o[j], o[j + 1]);
        seg.push(fmt(p[0]), fmt(p[1]));
      }
      out.push(seg.join(','));
    }
    return out.join(';');
  }
  function lineScale(m) { return Math.sqrt(Math.abs(m[0] * m[3] - m[1] * m[2])) || 0; }

  // Path building on the context transforms points into device space immediately.
  function ctxPush(ctx, op) {
    var m = ctx._st.m, seg = [op[0]];
    for (var j = 1; j < op.length; j += 2) {
      var p = apply(m, op[j], op[j + 1]);
      seg.push(p[0], p[1]);
    }
    ctx._path.push(seg);
    if (op.length >= 3) ctx._user = [op[op.length - 2], op[op.length - 1]];
  }
  pathMethods(C, ctxPush);
  C.__lastUserPoint = function () { return this._path.length ? this._user : null; };
  C.__hasPoint = function () { return this._path.length > 0; };
  C.beginPath = function () { this._path = []; this._user = null; };

  function encodeDevice(segs) {
    var out = [];
    for (var i = 0; i < segs.length; i++) {
      var s = segs[i], parts = [s[0]];
      for (var j = 1; j < s.length; j++) parts.push(fmt(s[j]));
      out.push(parts.join(','));
    }
    return out.join(';');
  }
  function common(ctx) { return fmt(ctx._st.alpha) + ' ' + esc(ctx._st.comp); }
  function pathArg(ctx, path) {
    return path instanceof Path2D ? devicePath(ctx, path._ops, ctx._st.m) : encodeDevice(ctx._path);
  }
  function ruleArg(a, b) { return (a === 'evenodd' || b === 'evenodd') ? 'evenodd' : 'nonzero'; }

  C.fill = function (a, b) {
    var path = a instanceof Path2D ? a : null;
    var p = pathArg(this, path);
    if (p) rec(this, 'F ' + common(this) + ' ' + styleToken(this._st.fill, this._st.m) + ' ' + ruleArg(a, b) + ' ' + p);
  };
  C.stroke = function (a) {
    var path = a instanceof Path2D ? a : null;
    var p = pathArg(this, path), s = this._st, sc = lineScale(s.m);
    if (!p) return;
    rec(this, 'S ' + common(this) + ' ' + styleToken(s.stroke, s.m) + ' ' + fmt(s.lw * sc) + ' ' + s.cap + ' ' +
      s.join + ' ' + fmt(s.miter) + ' ' + (s.dash.length ? s.dash.map(function (d) { return fmt(d * sc); }).join(',') : '-') +
      ' ' + fmt(s.dashOff * sc) + ' ' + p);
  };
  C.clip = function (a, b) {
    var path = a instanceof Path2D ? a : null;
    rec(this, 'P ' + ruleArg(a, b) + ' ' + (pathArg(this, path) || 'M,0,0'));
  };
  function rectPath(ctx, x, y, w, h) {
    var m = ctx._st.m;
    return devicePath(ctx, [['M', x, y], ['L', x + w, y], ['L', x + w, y + h], ['L', x, y + h], ['Z']], m);
  }
  C.fillRect = function (x, y, w, h) {
    if (!finite(x, y, w, h) || !w || !h) return;
    var r = this._rec, s = this._st;
    // An opaque fill over the whole canvas hides everything drawn before it.
    if (s.comp === 'source-over' && s.alpha >= 1 && typeof s.fill === 'string' && s.m.join() === '1,0,0,1,0,0' &&
        x <= 0 && y <= 0 && x + w >= r.w && y + h >= r.h && !/rgba|hsla|transparent|#[0-9a-f]{4}\b|#[0-9a-f]{8}\b|\//i.test(s.fill)) {
      r.ops = r.ops.filter(function (l) { return l === 'V' || l === 'W' || l.charAt(0) === 'P' || l.charAt(0) === 'H' || l.charAt(0) === 'G'; });
    }
    rec(this, 'F ' + common(this) + ' ' + styleToken(s.fill, s.m) + ' nonzero ' + rectPath(this, x, y, w, h));
  };
  C.strokeRect = function (x, y, w, h) {
    if (!finite(x, y, w, h)) return;
    var saved = this._path; this._path = [];
    this.rect(x, y, w, h); this.stroke();
    this._path = saved;
  };
  C.clearRect = function (x, y, w, h) {
    if (!finite(x, y, w, h)) return;
    var r = this._rec;
    if (this._st.m.join() === '1,0,0,1,0,0' && x <= 0 && y <= 0 && x + w >= r.w && y + h >= r.h) {
      r.ops = r.ops.filter(function (l) { return l === 'V' || l === 'W' || l.charAt(0) === 'P' || l.charAt(0) === 'H' || l.charAt(0) === 'G'; });
      r.dirty = true;
      return;
    }
    rec(this, 'X ' + rectPath(this, x, y, w, h));
  };
  C.reset = function () {
    this._st = defaultState(); this._stack = []; this._path = [];
    this._rec.ops = []; this._rec.lastShadow = undefined; this._rec.lastFilter = undefined; this._rec.dirty = true;
  };

  // letterSpacing / wordSpacing in px: a px, em or rem length (em against the context's font size).
  function spacingPx(ctx, which) {
    var mm = /^(-?(?:\d+\.?\d*|\.\d+))(px|em|rem)?$/.exec(String(ctx._st[which || 'letterSpacing']).trim());
    if (!mm) return 0;
    var n = +mm[1];
    if (mm[2] === 'em') n *= parseFont(ctx._st.font).size;
    else if (mm[2] === 'rem') n *= 16;
    return isFinite(n) ? n : 0;
  }
  function spacedWidth(ctx, text) {
    var spaces = (text.match(/[ \u00a0]/g) || []).length;
    return measure(ctx._st.font, text) + spacingPx(ctx) * Array.from(text).length + spacingPx(ctx, 'wordSpacing') * spaces;
  }
  function textOp(ctx, kind, text, x, y, maxWidth) {
    if (!finite(x, y)) return;
    var s = ctx._st, m = mul(s.m, [1, 0, 0, 1, +x, +y]);
    var w = spacedWidth(ctx, text), f = parseFont(s.font);
    var scaleX = 1;
    if (maxWidth !== undefined && isFinite(maxWidth) && maxWidth > 0 && w > maxWidth) scaleX = maxWidth / w;
    var align = s.align;
    var rtl = s.direction === 'rtl';
    if (align === 'start') align = rtl ? 'right' : 'left';
    if (align === 'end') align = rtl ? 'left' : 'right';
    var dx = align === 'center' ? -w * scaleX / 2 : align === 'right' ? -w * scaleX : 0;
    // Distance from the requested baseline to the top of the em box.
    var asc = f.size * 0.8, desc = f.size * 0.2, dy;
    switch (s.baseline) {
      case 'top': case 'hanging': dy = 0; break;
      case 'middle': dy = -(asc + desc) / 2; break;
      case 'bottom': case 'ideographic': dy = -(asc + desc); break;
      default: dy = -asc;
    }
    m = mul(m, [scaleX, 0, 0, 1, dx, dy]);
    var style = kind === 'fill' ? s.fill : s.stroke;
    rec(ctx, 'T ' + common(ctx) + ' ' + styleToken(style, s.m) + ' ' + m.map(fmt).join(',') + ' ' +
      esc(f.family) + ' ' + f.weight + ' ' + (f.italic ? 1 : 0) + ' ' + fmt(f.size) + ' ' + esc(text) + ' ' + fmt(spacingPx(ctx)) +
      ' ' + fmt(kind === 'stroke' ? s.lw : 0) + ' ' + fmt(spacingPx(ctx, 'wordSpacing')));
  }
  C.fillText = function (t, x, y, mw) { textOp(this, 'fill', String(t), x, y, mw); };
  C.strokeText = function (t, x, y, mw) { textOp(this, 'stroke', String(t), x, y, mw); };
  C.measureText = function (text) {
    var f = parseFont(this._st.font), w = spacedWidth(this, String(text));
    var asc = f.size * 0.8, desc = f.size * 0.2;
    return {
      width: w, actualBoundingBoxLeft: 0, actualBoundingBoxRight: w,
      actualBoundingBoxAscent: asc, actualBoundingBoxDescent: desc,
      fontBoundingBoxAscent: asc, fontBoundingBoxDescent: desc,
      emHeightAscent: asc, emHeightDescent: desc, hangingBaseline: asc * 0.8,
      alphabeticBaseline: 0, ideographicBaseline: -desc
    };
  };

  function imageSource(img) {
    if (!img) return null;
    if (img.__nirvanaCanvas) {
      var cr = img.__nirvanaCanvas;
      // An OffscreenCanvas is not painted by the page's frames: its pixels are taken
      // when it is drawn, and again only after it changed.
      if (cr.offscreen) snapshotOffscreen(cr);
      return { key: cr.key, w: cr.w, h: cr.h, tainted: !!cr.tainted };
    }
    if (img instanceof g.HTMLImageElement || (img.tagName && /^(IMG|IMAGE)$/i.test(img.tagName))) {
      var src = img.currentSrc || img.src || img.getAttribute('src') || '';
      if (!src) return null;
      return { key: src, w: img.naturalWidth || img.width || 0, h: img.naturalHeight || img.height || 0, tainted: crossOrigin(src) };
    }
    if (img instanceof ImageBitmap) {
      var b = bitmapState(img);
      if (!b || b.closed) throw domErr('The image source is detached.', 'InvalidStateError');
      return { key: b.key, w: b.w, h: b.h, tainted: b.tainted };
    }
    return null;
  }
  C.drawImage = function (img) {
    var src = imageSource(img);
    if (!src) return;
    if (src.tainted) this._rec.tainted = true;
    var a = Array.prototype.slice.call(arguments, 1).map(Number);
    var sx = 0, sy = 0, sw = -1, sh = -1, dx, dy, dw = -1, dh = -1;
    if (a.length >= 8) { sx = a[0]; sy = a[1]; sw = a[2]; sh = a[3]; dx = a[4]; dy = a[5]; dw = a[6]; dh = a[7]; }
    else if (a.length >= 4) { dx = a[0]; dy = a[1]; dw = a[2]; dh = a[3]; }
    else if (a.length >= 2) { dx = a[0]; dy = a[1]; }
    else return;
    if (!finite(sx, sy, sw, sh, dx, dy, dw, dh)) return;
    var m = mul(this._st.m, [1, 0, 0, 1, dx, dy]);
    rec(this, 'I ' + common(this) + ' ' + m.map(fmt).join(',') + ' ' + esc(src.key) + ' ' +
      [sx, sy, sw, sh, dw, dh].map(fmt).join(',') + ' ' + (this._st.smoothing ? '1' : '0'));
  };

  C.save = function () { this._stack.push(copyState(this._st)); rec(this, 'V'); };
  C.restore = function () {
    if (!this._stack.length) return;
    this._st = this._stack.pop();
    rec(this, 'W');
  };
  C.translate = function (x, y) { if (finite(x, y)) this._st.m = mul(this._st.m, [1, 0, 0, 1, +x, +y]); };
  C.scale = function (x, y) { if (finite(x, y)) this._st.m = mul(this._st.m, [+x, 0, 0, +y, 0, 0]); };
  C.rotate = function (a) {
    if (!finite(a)) return;
    var c = Math.cos(a), s = Math.sin(a);
    this._st.m = mul(this._st.m, [c, s, -s, c, 0, 0]);
  };
  C.transform = function (a, b, c, d, e, f) { if (finite(a, b, c, d, e, f)) this._st.m = mul(this._st.m, [+a, +b, +c, +d, +e, +f]); };
  C.setTransform = function (a, b, c, d, e, f) {
    if (arguments.length <= 1) {
      // setTransform(optional DOMMatrix2DInit transform = {})
      var geom = g.__nirvanaGeometry;
      var el = geom ? geom.matrix2DInit(a) : (function (o) {
        o = o || {};
        return [o.a === undefined ? 1 : +o.a, o.b === undefined ? 0 : +o.b, 0, 0, o.c === undefined ? 0 : +o.c, o.d === undefined ? 1 : +o.d, 0, 0, 0, 0, 1, 0, o.e === undefined ? 0 : +o.e, o.f === undefined ? 0 : +o.f, 0, 1];
      })(a);
      if (finite(el[0], el[1], el[4], el[5], el[12], el[13])) this._st.m = [el[0], el[1], el[4], el[5], el[12], el[13]];
      return;
    }
    if (finite(a, b, c, d, e, f)) this._st.m = [+a, +b, +c, +d, +e, +f];
  };
  C.resetTransform = function () { this._st.m = [1, 0, 0, 1, 0, 0]; };
  C.getTransform = function () {
    var m = this._st.m;
    if (g.__nirvanaGeometry) return g.__nirvanaGeometry.newMatrix([m[0], m[1], 0, 0, m[2], m[3], 0, 0, 0, 0, 1, 0, m[4], m[5], 0, 1], true);
    return { a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5] };
  };
  C.setLineDash = function (arr) {
    if (!Array.isArray(arr)) return;
    for (var i = 0; i < arr.length; i++) if (!(arr[i] >= 0) || !isFinite(arr[i])) return;
    this._st.dash = arr.length % 2 ? arr.concat(arr) : arr.slice();
  };
  C.getLineDash = function () { return this._st.dash.slice(); };
  C.createLinearGradient = function (x0, y0, x1, y1) { return new CanvasGradient('l', [x0, y0, x1, y1].map(Number)); };
  C.createRadialGradient = function (x0, y0, r0, x1, y1, r1) { return new CanvasGradient('r', [x0, y0, r0, x1, y1, r1].map(Number)); };
  C.createConicGradient = function (a, x, y) { return new CanvasGradient('k', [a, x, y].map(Number)); };
  C.createPattern = function (img, repetition) {
    var rep = repetition === null || repetition === undefined || repetition === '' ? 'repeat' : String(repetition);
    if (!/^(repeat|repeat-x|repeat-y|no-repeat)$/.test(rep)) throw new g.DOMException("Failed to execute 'createPattern' on 'CanvasRenderingContext2D': The provided type ('" + rep + "') is not one of 'repeat', 'no-repeat', 'repeat-x', or 'repeat-y'.", 'SyntaxError');
    var src = imageSource(img);
    // An image that has not loaded (or has no pixels) gives no pattern.
    if (!src || !(src.w > 0 && src.h > 0)) return null;
    return new CanvasPattern(src, rep);
  };
  function ImageData(a, b, c) {
    var w, h, data;
    if (a instanceof Uint8ClampedArray) { data = a; w = b; h = c || (data.length / 4 / w); }
    else { w = a; h = b; data = new Uint8ClampedArray(Math.max(0, w * h * 4)); }
    this.width = w; this.height = h; this.data = data; this.colorSpace = 'srgb';
  }
  if (typeof g.ImageData === 'undefined') g.ImageData = ImageData;
  C.createImageData = function (w, h) { return w && w.width ? new g.ImageData(w.width, w.height) : new g.ImageData(Math.abs(w | 0), Math.abs(h | 0)); };
  // ---- Pixel read-back ----
  function crossOrigin(src) {
    if (!src || /^(data|blob):/i.test(src)) return false;
    try {
      var base = g.document && g.document.baseURI;
      var u = base ? new g.URL(src, base) : new g.URL(src);
      var here = g.location && g.location.origin;
      return !here || here === 'null' || u.origin !== here;
    } catch (e) { return true; }
  }
  function domErr(msg, name) { return new g.DOMException(msg, name); }
  function readPixels(r) {
    var read = g.__nirvanaCanvasRead;
    if (typeof read !== 'function' || !r.ops.length) return null;
    var buf = read(r.w, r.h, r.ops.join('\n'));
    return buf ? new Uint8ClampedArray(buf) : null;
  }
  C.getImageData = function (sx, sy, sw, sh) {
    if (arguments.length < 4) throw new TypeError('getImageData needs 4 arguments');
    sx = Math.floor(+sx); sy = Math.floor(+sy); sw = Math.floor(+sw); sh = Math.floor(+sh);
    if (!finite(sx, sy, sw, sh)) throw new TypeError('getImageData: non-finite argument');
    if (sw === 0 || sh === 0) throw domErr('The source width or height is 0.', 'IndexSizeError');
    var r = this._rec;
    if (r.tainted) throw domErr('The canvas has been tainted by cross-origin data.', 'SecurityError');
    if (sw < 0) { sx += sw; sw = -sw; }
    if (sh < 0) { sy += sh; sh = -sh; }
    var out = new g.ImageData(sw, sh), px = readPixels(r);
    if (!px) return out;
    var W = r.w, H = r.h, dst = out.data;
    for (var y = 0; y < sh; y++) {
      var cy = sy + y;
      if (cy < 0 || cy >= H) continue;
      var x0 = Math.max(0, -sx), x1 = Math.min(sw, W - sx);
      if (x1 <= x0) continue;
      var from = (cy * W + sx + x0) * 4;
      dst.set(px.subarray(from, from + (x1 - x0) * 4), (y * sw + x0) * 4);
    }
    return out;
  };
  function toBase64(bytes) {
    var CH = 0x8000, parts = [];
    for (var i = 0; i < bytes.length; i += CH) {
      parts.push(String.fromCharCode.apply(null, bytes.subarray(i, Math.min(bytes.length, i + CH))));
    }
    return g.btoa(parts.join(''));
  }
  C.putImageData = function (img, dx, dy, dirtyX, dirtyY, dirtyW, dirtyH) {
    if (!img || !img.data || !(img.width > 0)) throw new TypeError('putImageData needs an ImageData');
    dx = +dx; dy = +dy;
    if (!finite(dx, dy)) return;
    var w = img.width, h = img.height;
    var x0 = 0, y0 = 0, x1 = w, y1 = h;
    if (arguments.length >= 7) {
      dirtyX = +dirtyX; dirtyY = +dirtyY; dirtyW = +dirtyW; dirtyH = +dirtyH;
      if (!finite(dirtyX, dirtyY, dirtyW, dirtyH)) return;
      if (dirtyW < 0) { dirtyX += dirtyW; dirtyW = -dirtyW; }
      if (dirtyH < 0) { dirtyY += dirtyH; dirtyH = -dirtyH; }
      x0 = Math.max(0, Math.floor(dirtyX)); y0 = Math.max(0, Math.floor(dirtyY));
      x1 = Math.min(w, Math.floor(dirtyX + dirtyW)); y1 = Math.min(h, Math.floor(dirtyY + dirtyH));
    }
    if (x1 <= x0 || y1 <= y0) return;
    var cw = x1 - x0, ch = y1 - y0, part = new Uint8ClampedArray(cw * ch * 4), src = img.data;
    for (var y = 0; y < ch; y++) {
      var from = ((y0 + y) * w + x0) * 4;
      part.set(src.subarray(from, from + cw * 4), y * cw * 4);
    }
    rec(this, 'D ' + (Math.floor(dx) + x0) + ' ' + (Math.floor(dy) + y0) + ' ' + cw + ' ' + ch + ' ' + toBase64(part));
  };
  // Hit tests run on the device-space path (the point is in canvas coordinates, untransformed).
  function deviceSegs(ctx, path) {
    if (!(path instanceof Path2D)) return ctx._path;
    var m = ctx._st.m, out = [];
    for (var i = 0; i < path._ops.length; i++) {
      var o = path._ops[i], seg = [o[0]];
      for (var j = 1; j < o.length; j += 2) { var p = apply(m, o[j], o[j + 1]); seg.push(p[0], p[1]); }
      out.push(seg);
    }
    return out;
  }
  // Flattens M/L/Q/C/Z segments into polylines: [{pts: [[x, y], ...], closed}].
  function flatten(segs) {
    var subs = [], cur = null, N = 16;
    function start(x, y) { cur = { pts: [[x, y]], closed: false }; subs.push(cur); }
    for (var i = 0; i < segs.length; i++) {
      var s = segs[i], c = s[0];
      if (c === 'M') { start(s[1], s[2]); continue; }
      if (c === 'Z') {
        if (cur) { cur.closed = true; var f = cur.pts[0]; start(f[0], f[1]); }
        continue;
      }
      if (!cur) start(s[1], s[2]);
      var last = cur.pts[cur.pts.length - 1], x0 = last[0], y0 = last[1], k, t, u;
      if (c === 'L') cur.pts.push([s[1], s[2]]);
      else if (c === 'Q') {
        for (k = 1; k <= N; k++) {
          t = k / N; u = 1 - t;
          cur.pts.push([u * u * x0 + 2 * u * t * s[1] + t * t * s[3], u * u * y0 + 2 * u * t * s[2] + t * t * s[4]]);
        }
      } else if (c === 'C') {
        for (k = 1; k <= N; k++) {
          t = k / N; u = 1 - t;
          var a = u * u * u, b = 3 * u * u * t, d = 3 * u * t * t, e = t * t * t;
          cur.pts.push([a * x0 + b * s[1] + d * s[3] + e * s[5], a * y0 + b * s[2] + d * s[4] + e * s[6]]);
        }
      }
    }
    return subs;
  }
  function segDist(px, py, ax, ay, bx, by) {
    var dx = bx - ax, dy = by - ay, l2 = dx * dx + dy * dy;
    var t = l2 ? Math.max(0, Math.min(1, ((px - ax) * dx + (py - ay) * dy) / l2)) : 0;
    return Math.hypot(px - (ax + t * dx), py - (ay + t * dy));
  }
  function hitArgs(args) {
    var a = Array.prototype.slice.call(args), path = a[0] instanceof Path2D ? a.shift() : null;
    return { path: path, x: +a[0], y: +a[1], rule: a[2] };
  }
  // Points on the edge count as inside (HTML canvas "isPointInPath" steps).
  C.isPointInPath = function () {
    var h = hitArgs(arguments);
    if (!finite(h.x, h.y)) return false;
    var subs = flatten(deviceSegs(this, h.path)), wind = 0, cross = 0;
    for (var i = 0; i < subs.length; i++) {
      var p = subs[i].pts, n = p.length;
      if (n < 2) continue;
      for (var j = 0; j < n; j++) {
        var a = p[j], b = p[(j + 1) % n]; // every subpath is implicitly closed for filling
        if (segDist(h.x, h.y, a[0], a[1], b[0], b[1]) < 1e-6) return true;
        if ((a[1] <= h.y) !== (b[1] <= h.y)) {
          var xi = a[0] + (h.y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
          if (xi > h.x) { cross++; wind += b[1] > a[1] ? 1 : -1; }
        }
      }
    }
    return h.rule === 'evenodd' ? (cross & 1) === 1 : wind !== 0;
  };
  C.isPointInStroke = function () {
    var h = hitArgs(arguments);
    if (!finite(h.x, h.y)) return false;
    var half = this._st.lw * lineScale(this._st.m) / 2, subs = flatten(deviceSegs(this, h.path));
    for (var i = 0; i < subs.length; i++) {
      var p = subs[i].pts, n = p.length;
      if (n === 1 && subs[i].closed === false) continue;
      var edges = subs[i].closed ? n : n - 1;
      for (var j = 0; j < edges; j++) {
        var a = p[j], b = p[(j + 1) % n];
        if (segDist(h.x, h.y, a[0], a[1], b[0], b[1]) <= half) return true;
      }
    }
    return false;
  };
  C.drawFocusIfNeeded = function () {};
  C.scrollPathIntoView = function () {};
  C.getContextAttributes = function () { return { alpha: true, desynchronized: false, colorSpace: 'srgb', willReadFrequently: false }; };
  C.isContextLost = function () { return false; };

  function prop(name, key, valid) {
    Object.defineProperty(C, name, {
      get: function () { return this._st[key]; },
      set: function (v) { if (!valid || valid.call(this, v)) this._st[key] = v; },
      configurable: true, enumerable: true
    });
  }
  function isStyle(v) { return typeof v === 'string' || v instanceof CanvasGradient || v instanceof CanvasPattern; }
  function positive(v) { return typeof v === 'number' ? v > 0 && isFinite(v) : +v > 0; }
  function isStyleTaint(v) {
    if (!isStyle(v)) return false;
    // A pattern made from another origin's image taints the canvas it paints.
    if (v instanceof CanvasPattern && v._tainted) this._rec.tainted = true;
    return true;
  }
  prop('fillStyle', 'fill', isStyleTaint);
  prop('strokeStyle', 'stroke', isStyleTaint);
  prop('globalAlpha', 'alpha', function (v) { return +v >= 0 && +v <= 1; });
  prop('lineWidth', 'lw', positive);
  prop('lineCap', 'cap', function (v) { return /^(butt|round|square)$/.test(v); });
  prop('lineJoin', 'join', function (v) { return /^(miter|round|bevel)$/.test(v); });
  prop('miterLimit', 'miter', positive);
  prop('lineDashOffset', 'dashOff', isFinite);
  prop('font', 'font', function (v) { return typeof v === 'string' && v.length > 0; });
  prop('textAlign', 'align', function (v) { return /^(start|end|left|right|center)$/.test(v); });
  prop('textBaseline', 'baseline', function (v) { return /^(top|hanging|middle|alphabetic|ideographic|bottom)$/.test(v); });
  prop('direction', 'direction', function (v) { return /^(ltr|rtl|inherit)$/.test(v); });
  prop('globalCompositeOperation', 'comp', function (v) { return typeof v === 'string'; });
  // Numbers that ignore non-finite values (and, for shadowBlur, negative ones).
  function numProp(name, key, min) {
    Object.defineProperty(C, name, {
      get: function () { return this._st[key]; },
      set: function (v) { v = +v; if (isFinite(v) && !(min !== undefined && v < min)) this._st[key] = v; },
      configurable: true, enumerable: true
    });
  }
  numProp('shadowBlur', 'shadowBlur', 0);
  prop('shadowColor', 'shadowColor', function (v) { return typeof v === 'string'; });
  numProp('shadowOffsetX', 'shadowOffsetX');
  numProp('shadowOffsetY', 'shadowOffsetY');
  Object.defineProperty(C, 'imageSmoothingEnabled', {
    get: function () { return this._st.smoothing; },
    set: function (v) { this._st.smoothing = !!v; },
    configurable: true, enumerable: true
  });
  prop('filter', 'filter', function (v) { return typeof v === 'string'; });
  // A letterSpacing that isn't a length is ignored (the old value stays).
  prop('letterSpacing', 'letterSpacing', function (v) { return /^\s*-?(?:\d+\.?\d*|\.\d+)(px|em|rem)\s*$/.test(String(v)); });
  prop('wordSpacing', 'wordSpacing', function (v) { return /^\s*-?(?:\d+\.?\d*|\.\d+)(px|em|rem)\s*$/.test(String(v)); });
  prop('fontKerning', 'fontKerning', function (v) { return /^(auto|normal|none)$/.test(v); });
  prop('imageSmoothingQuality', 'smoothQuality');

  // ---- HTMLCanvasElement ----
  var CP = g.HTMLCanvasElement.prototype;
  function record(el) {
    if (!el.__nirvanaCanvas) {
      var r = { key: 'nirvana-canvas:' + (nextKey++), ops: [], dirty: false,
                w: dimAttr(el, 'width', 300), h: dimAttr(el, 'height', 150), ctx: null, el: el };
      Object.defineProperty(el, '__nirvanaCanvas', { value: r, configurable: true });
      canvases.push(r);
    }
    return el.__nirvanaCanvas;
  }
  Object.defineProperty(CP, 'getContext', {
    value: function (type, attrs) {
      var t = String(type).toLowerCase();
      if ((t === 'webgl' || t === 'experimental-webgl') && typeof g.__nirvanaCreateWebGLContext === 'function') {
        // HTML §4.12.5: once a canvas is bound to a 2D context, getContext('webgl') returns null.
        if (this.__nirvanaCanvas && this.__nirvanaCanvas.ctx) return null;
        if (!this.__nirvanaWebGLCtx) {
          this.__nirvanaWebGLCtx = g.__nirvanaCreateWebGLContext(this, this.width || 300, this.height || 150, attrs);
        }
        return this.__nirvanaWebGLCtx;
      }
      if (t !== '2d') return null;
      if (this.__nirvanaWebGLCtx) return null;
      var r = record(this);
      if (!r.ctx) {
        r.ctx = new Ctx(this);
        this.setAttribute('data-nirvana-canvas', r.key);
      }
      return r.ctx;
    }, writable: true, configurable: true
  });
  ['width', 'height'].forEach(function (name) {
    Object.defineProperty(CP, name, {
      get: function () { return dimAttr(this, name, name === 'width' ? 300 : 150); },
      set: function (v) {
        v = Math.max(0, parseInt(v, 10) || 0);
        this.setAttribute(name, String(v));
        var r = this.__nirvanaCanvas;
        if (r) {
          r[name === 'width' ? 'w' : 'h'] = v;
          // Setting either dimension clears the bitmap and resets the context state.
          r.ops = []; r.lastShadow = undefined; r.lastFilter = undefined; r.dirty = true; r.ver = (r.ver | 0) + 1;
          if (r.ctx) { r.ctx._st = defaultState(); r.ctx._stack = []; r.ctx._path = []; }
        }
      }, configurable: true, enumerable: true
    });
  });
  // Only PNG is encoded; other types fall back to it, as the spec allows.
  function encodePng(el) {
    var r = el.__nirvanaCanvas;
    if (r && r.tainted) throw domErr('The canvas has been tainted by cross-origin data.', 'SecurityError');
    var w = dimAttr(el, 'width', 300), h = dimAttr(el, 'height', 150);
    if (!w || !h) return null;
    var png = g.__nirvanaCanvasPng;
    if (typeof png !== 'function') return null;
    return png(w, h, r ? r.ops.join('\n') : '');
  }
  Object.defineProperty(CP, 'toDataURL', {
    value: function () {
      var b64 = encodePng(this);
      return b64 ? 'data:image/png;base64,' + b64 : 'data:,';
    }, writable: true, configurable: true
  });
  Object.defineProperty(CP, 'toBlob', {
    value: function (cb) {
      if (typeof cb !== 'function') throw new TypeError('toBlob needs a callback');
      var b64 = encodePng(this), blob = null;
      if (b64 && typeof g.Blob === 'function') {
        var bin = g.atob(b64), bytes = new Uint8Array(bin.length);
        for (var i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
        blob = new g.Blob([bytes], { type: 'image/png' });
      }
      setTimeout(function () { cb(blob); }, 0);
    }, writable: true, configurable: true
  });
  // ---- ImageBitmap, createImageBitmap and OffscreenCanvas (HTML §4.12.5.1.2, §8.10) ----
  // A bitmap is a snapshot: its pixels are rasterised when it is made and kept by the
  // engine under its own key, so drawImage and getImageData read it like any image.
  var nextBitmap = 1;
  var bitmapPriv = typeof WeakMap === 'function' ? new WeakMap() : null;
  function ImageBitmap() { throw new TypeError('Illegal constructor'); }
  function bitmapState(b) { return bitmapPriv && bitmapPriv.get(b); }
  function newBitmap(key, w, h, tainted) {
    var b = Object.create(ImageBitmap.prototype);
    bitmapPriv.set(b, { key: key, w: w, h: h, tainted: !!tainted, closed: false });
    return b;
  }
  Object.defineProperty(ImageBitmap.prototype, 'width', { get: function () { var b = bitmapState(this); return b && !b.closed ? b.w : 0; }, configurable: true, enumerable: true });
  Object.defineProperty(ImageBitmap.prototype, 'height', { get: function () { var b = bitmapState(this); return b && !b.closed ? b.h : 0; }, configurable: true, enumerable: true });
  // A closed bitmap's pixels stay while a canvas that drew it still shows them (drawImage
  // copies pixels; the canvas keeps a reference until it repaints without them).
  var pendingForget = [];
  function bitmapInUse(key) {
    var needle = ' ' + esc(key) + ' ';
    for (var i = 0; i < canvases.length; i++) {
      var ops = canvases[i].ops;
      for (var j = 0; j < ops.length; j++) if (ops[j].indexOf(needle) >= 0) return true;
    }
    return false;
  }
  function forgetUnused() {
    if (!pendingForget.length) return;
    pendingForget = pendingForget.filter(function (k) {
      if (bitmapInUse(k)) return true;
      if (typeof g.__nirvanaImageForget === 'function') g.__nirvanaImageForget(k);
      return false;
    });
  }
  ImageBitmap.prototype.close = function () {
    var b = bitmapState(this);
    if (!b || b.closed) return;
    b.closed = true;
    pendingForget.push(b.key);
    forgetUnused();
  };
  Object.defineProperty(ImageBitmap.prototype, Symbol.toStringTag, { value: 'ImageBitmap', configurable: true });
  g.ImageBitmap = ImageBitmap;

  // A drawing surface that is not an element: the record Ctx draws into.
  function offscreenRecord(w, h) {
    return { key: 'nirvana-bitmap:' + (nextBitmap++), ops: [], dirty: false, ver: 0, snapped: -1,
             w: w, h: h, ctx: null, el: null, offscreen: true };
  }
  function snapshotOffscreen(r) {
    if (r.snapped === r.ver) return;
    r.snapped = r.ver;
    if (typeof g.__nirvanaCanvasSnapshot === 'function' && r.w > 0 && r.h > 0) g.__nirvanaCanvasSnapshot(r.key, r.w, r.h, r.ops.join('\n'));
  }
  // Draws `src` (an imageSource) onto a fresh record of size w x h and keeps the pixels.
  function drawToBitmap(src, sx, sy, sw, sh, w, h, flipY, smooth) {
    var r = offscreenRecord(w, h), holder = { __nirvanaCanvas: r }, ctx = new Ctx(holder);
    ctx.imageSmoothingEnabled = smooth;
    if (flipY) { ctx.translate(0, h); ctx.scale(1, -1); }
    var fake = { __nirvanaCanvas: { key: src.key, w: src.w, h: src.h, tainted: src.tainted } };
    C.drawImage.call(ctx, fake, sx, sy, sw, sh, 0, 0, w, h);
    var ok = typeof g.__nirvanaCanvasSnapshot === 'function' && g.__nirvanaCanvasSnapshot(r.key, w, h, r.ops.join('\n'));
    return ok ? newBitmap(r.key, w, h, src.tainted) : null;
  }
  function isImageEl(x) { return x instanceof g.HTMLImageElement || (x && x.tagName && /^(IMG|IMAGE)$/i.test(x.tagName)); }
  function loadBlobImage(blob) {
    return new Promise(function (resolve, reject) {
      var url = g.URL.createObjectURL(blob), img = new g.Image();
      img.onload = function () { resolve({ img: img, url: url }); };
      img.onerror = function () { g.URL.revokeObjectURL(url); reject(domErr('The source image could not be decoded.', 'InvalidStateError')); };
      img.src = url;
    });
  }
  g.createImageBitmap = function (image, a, b, c, d, e) {
    var args = arguments;
    return new Promise(function (resolve, reject) {
      if (args.length < 1) throw new TypeError("Failed to execute 'createImageBitmap' on 'Window': 1 argument required, but only 0 present.");
      var crop = null, opts = {};
      if (args.length >= 5) { crop = [+a, +b, +c, +d]; opts = e || {}; }
      else if (args.length === 2 || args.length === 3) { opts = a || {}; }
      if (typeof opts !== 'object') opts = {};
      if (crop && (crop[2] === 0 || crop[3] === 0)) throw new RangeError("Failed to execute 'createImageBitmap' on 'Window': The crop rect width or height is 0.");
      if (opts.resizeWidth === 0 || opts.resizeHeight === 0) throw domErr("The resize width or height is 0.", 'InvalidStateError');
      function finish(src, release) {
        try {
          if (!src || !(src.w > 0 && src.h > 0)) throw domErr('The source image has no pixels.', 'InvalidStateError');
          var sx = 0, sy = 0, sw = src.w, sh = src.h;
          if (crop) {
            sx = crop[0]; sy = crop[1]; sw = crop[2]; sh = crop[3];
            if (sw < 0) { sx += sw; sw = -sw; }
            if (sh < 0) { sy += sh; sh = -sh; }
          }
          var w = sw, h = sh, rw = opts.resizeWidth, rh = opts.resizeHeight;
          if (rw !== undefined && rh !== undefined) { w = rw >>> 0; h = rh >>> 0; }
          else if (rw !== undefined) { w = rw >>> 0; h = Math.ceil(sh * w / sw); }
          else if (rh !== undefined) { h = rh >>> 0; w = Math.ceil(sw * h / sh); }
          w = Math.max(1, Math.round(w)); h = Math.max(1, Math.round(h));
          var bm = drawToBitmap(src, sx, sy, sw, sh, w, h, opts.imageOrientation === 'flipY', opts.resizeQuality !== 'pixelated');
          if (release) release();
          if (!bm) throw domErr('The bitmap could not be made.', 'InvalidStateError');
          resolve(bm);
        } catch (err) { if (release) release(); reject(err); }
      }
      if (image instanceof ImageBitmap) {
        var st = bitmapState(image);
        if (!st || st.closed) throw domErr('The image source is detached.', 'InvalidStateError');
        return finish({ key: st.key, w: st.w, h: st.h, tainted: st.tainted });
      }
      if (g.ImageData && image instanceof g.ImageData) {
        var key = 'nirvana-bitmap:' + (nextBitmap++);
        if (!(image.width > 0 && image.height > 0) || typeof g.__nirvanaImagePut !== 'function' || !g.__nirvanaImagePut(key, image.width, image.height, image.data)) {
          throw domErr('The ImageData could not be read.', 'InvalidStateError');
        }
        return finish({ key: key, w: image.width, h: image.height }, function () { g.__nirvanaImageForget(key); });
      }
      if (typeof g.Blob === 'function' && image instanceof g.Blob) {
        return loadBlobImage(image).then(function (o) {
          var src = imageSource(o.img);
          if (src) { src.tainted = false; }
          finish(src, function () { g.URL.revokeObjectURL(o.url); });
        }, reject);
      }
      if (isImageEl(image)) {
        if (!image.complete || !(image.naturalWidth > 0)) throw domErr('The image element contains no image data.', 'InvalidStateError');
        return finish(imageSource(image));
      }
      if (image && image.__nirvanaCanvas) {
        // A canvas is taken as it is now: its own commands, rasterised for the snapshot.
        var cr = image.__nirvanaCanvas, tmp = offscreenRecord(cr.offscreen ? cr.w : dimAttr(cr.el, 'width', 300), cr.offscreen ? cr.h : dimAttr(cr.el, 'height', 150));
        tmp.ops = cr.ops.slice();
        tmp.ver = 1;
        snapshotOffscreen(tmp);
        return finish({ key: tmp.key, w: tmp.w, h: tmp.h, tainted: !!cr.tainted }, function () { g.__nirvanaImageForget(tmp.key); });
      }
      if (image instanceof g.HTMLCanvasElement) {
        // A canvas with no context yet is transparent.
        var blank = offscreenRecord(image.width, image.height);
        blank.ver = 1;
        snapshotOffscreen(blank);
        return finish({ key: blank.key, w: blank.w, h: blank.h }, function () { g.__nirvanaImageForget(blank.key); });
      }
      if (g.HTMLVideoElement && image instanceof g.HTMLVideoElement) {
        throw domErr('Video frames cannot be read yet.', 'InvalidStateError');
      }
      throw new TypeError("Failed to execute 'createImageBitmap' on 'Window': The provided value is not of type '(Blob or HTMLCanvasElement or HTMLImageElement or ImageBitmap or ImageData or OffscreenCanvas or SVGImageElement or VideoFrame)'.");
    });
  };

  function OffscreenCanvas(width, height) {
    if (!(this instanceof OffscreenCanvas)) throw new TypeError("Failed to construct 'OffscreenCanvas': Please use the 'new' operator.");
    if (arguments.length < 2) throw new TypeError("Failed to construct 'OffscreenCanvas': 2 arguments required.");
    Object.defineProperty(this, '__nirvanaCanvas', { value: offscreenRecord(width >>> 0, height >>> 0) });
  }
  var OP = OffscreenCanvas.prototype;
  ['width', 'height'].forEach(function (name) {
    Object.defineProperty(OP, name, {
      get: function () { return this.__nirvanaCanvas[name === 'width' ? 'w' : 'h']; },
      set: function (v) {
        var r = this.__nirvanaCanvas;
        r[name === 'width' ? 'w' : 'h'] = v >>> 0;
        // A new size clears the bitmap and resets the context state, as for <canvas>.
        r.ops = []; r.lastShadow = undefined; r.lastFilter = undefined; r.ver++;
        if (r.ctx) { r.ctx._st = defaultState(); r.ctx._stack = []; r.ctx._path = []; }
      }, configurable: true, enumerable: true
    });
  });
  OP.getContext = function (type) {
    var t = String(type).toLowerCase(), r = this.__nirvanaCanvas;
    if (t !== '2d') return null;
    if (!r.ctx) r.ctx = new Ctx(this);
    return r.ctx;
  };
  OP.transferToImageBitmap = function () {
    var r = this.__nirvanaCanvas;
    if (!(r.w > 0 && r.h > 0)) throw domErr('The canvas has no pixels.', 'InvalidStateError');
    var key = 'nirvana-bitmap:' + (nextBitmap++);
    if (typeof g.__nirvanaCanvasSnapshot === 'function') g.__nirvanaCanvasSnapshot(key, r.w, r.h, r.ops.join('\n'));
    var bm = newBitmap(key, r.w, r.h, r.tainted);
    // The canvas starts over with a blank bitmap.
    r.ops = []; r.lastShadow = undefined; r.lastFilter = undefined; r.ver++;
    return bm;
  };
  OP.convertToBlob = function (options) {
    var r = this.__nirvanaCanvas;
    return new Promise(function (resolve, reject) {
      if (r.tainted) throw domErr('The canvas has been tainted by cross-origin data.', 'SecurityError');
      if (!(r.w > 0 && r.h > 0)) throw domErr('The canvas has no pixels.', 'IndexSizeError');
      var png = typeof g.__nirvanaCanvasPng === 'function' ? g.__nirvanaCanvasPng(r.w, r.h, r.ops.join('\n')) : null;
      if (!png) throw domErr('The canvas could not be encoded.', 'EncodingError');
      var bin = g.atob(png), bytes = new Uint8Array(bin.length);
      for (var i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      resolve(new g.Blob([bytes], { type: 'image/png' }));
    });
  };
  Object.defineProperty(OP, Symbol.toStringTag, { value: 'OffscreenCanvas', configurable: true });
  g.OffscreenCanvas = OffscreenCanvas;
  g.OffscreenCanvasRenderingContext2D = Ctx;


  // Engine hook: "#canvas <key> <w> <h>" followed by that canvas's ops, for every changed canvas.
  Object.defineProperty(g, '__nirvanaCanvasFlush', {
    value: function () {
      var out = [];
      for (var i = 0; i < canvases.length; i++) {
        var r = canvases[i];
        if (!r.dirty) continue;
        r.dirty = false;
        r.w = dimAttr(r.el, 'width', 300); r.h = dimAttr(r.el, 'height', 150);
        out.push('#canvas ' + r.key + ' ' + r.w + ' ' + r.h);
        for (var j = 0; j < r.ops.length; j++) out.push(r.ops[j]);
      }
      forgetUnused();
      return out.join('\n');
    }
  });
})(globalThis);
