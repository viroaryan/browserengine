// SVG DOM geometry (SVG 2 §4, §5, §8, §9): getBBox, getCTM / getScreenCTM,
// getTotalLength / getPointAtLength, getBoundingClientRect for shapes inside an <svg>,
// viewBox and the createSVG* factories, worked out from the elements' attributes.
// Chart, map and drawing libraries (Leaflet, Chart/ApexCharts-style SVG charts, Raphael,
// drag-and-drop on SVG) feature-detect SVG with these and position things with them;
// Leaflet found no `createSVGRect` and drew no vector layers.
(function (g) {
  var SE = g.SVGElement, GE = g.SVGGraphicsElement, SVG = g.SVGSVGElement, GEO = g.SVGGeometryElement;
  if (!SE || !GE || !SVG || !g.DOMMatrix || g.__nirvanaSvgReady) return;
  Object.defineProperty(g, '__nirvanaSvgReady', { value: true });
  var DM = g.DOMMatrix, DP = g.DOMPoint, DR = g.DOMRect;

  function def(proto, name, fn) { if (proto) Object.defineProperty(proto, name, { value: fn, writable: true, configurable: true, enumerable: true }); }
  function getter(proto, name, fn) { if (proto) Object.defineProperty(proto, name, { get: fn, configurable: true, enumerable: true }); }
  function tag(el) { return String(el.localName || el.nodeName || '').toLowerCase(); }
  function num(v, d) { var n = parseFloat(v); return isFinite(n) ? n : d; }
  function attr(el, name) { return el.getAttribute ? el.getAttribute(name) : null; }

  // Nearest <svg> viewport size, for percentage lengths.
  function viewportSize(el) {
    for (var p = el.parentNode; p && p.nodeType === 1; p = p.parentNode) {
      if (tag(p) === 'svg') {
        var vb = parseViewBox(attr(p, 'viewBox'));
        if (vb) return [vb[2], vb[3]];
        var r = isSvgChild(p) ? null : layoutRect(p);
        return [num(attr(p, 'width'), r ? r.width : 300), num(attr(p, 'height'), r ? r.height : 150)];
      }
    }
    return [300, 150];
  }
  function len(el, name, axis, d) {
    var v = attr(el, name);
    if (v == null || v === '') return d || 0;
    v = String(v).trim();
    if (/%$/.test(v)) {
      var vp = viewportSize(el), p = parseFloat(v) / 100;
      return axis === 'x' ? p * vp[0] : axis === 'y' ? p * vp[1] : p * Math.sqrt((vp[0] * vp[0] + vp[1] * vp[1]) / 2);
    }
    var n = parseFloat(v);
    if (!isFinite(n)) return d || 0;
    if (/em$/.test(v)) return n * 16;
    return n;
  }
  function parseViewBox(v) {
    if (!v) return null;
    var p = String(v).trim().split(/[\s,]+/).map(Number);
    return p.length === 4 && p.every(isFinite) && p[2] >= 0 && p[3] >= 0 ? p : null;
  }

  // ---- transform="..." ------------------------------------------------------------------
  function parseTransform(s) {
    var m = new DM();
    if (!s) return m;
    var re = /(matrix|translate|scale|rotate|skewX|skewY)\s*\(([^)]*)\)/g, x;
    while ((x = re.exec(s))) {
      var a = x[2].trim().split(/[\s,]+/).filter(Boolean).map(Number);
      switch (x[1]) {
        case 'matrix': if (a.length === 6) m = m.multiply(new DM(a)); break;
        case 'translate': m = m.translate(a[0] || 0, a[1] || 0); break;
        case 'scale': m = m.scale(a[0], a.length > 1 ? a[1] : a[0]); break;
        case 'rotate':
          if (a.length === 3) m = m.translate(a[1], a[2]).rotate(a[0]).translate(-a[1], -a[2]);
          else m = m.rotate(a[0] || 0);
          break;
        case 'skewX': m = m.skewX(a[0] || 0); break;
        case 'skewY': m = m.skewY(a[0] || 0); break;
      }
    }
    return m;
  }
  function ownTransform(el) {
    var t = parseTransform(attr(el, 'transform'));
    if (tag(el) === 'use') t = t.translate(len(el, 'x', 'x'), len(el, 'y', 'y'));
    return t;
  }
  // The mapping a nested <svg> viewport (or the outermost one) makes from its user space:
  // x/y offset for nested ones, then viewBox with preserveAspectRatio (xMidYMid meet or none).
  function viewportTransform(svg, outer) {
    var m = new DM();
    if (!outer) m = m.translate(len(svg, 'x', 'x'), len(svg, 'y', 'y'));
    var vb = parseViewBox(attr(svg, 'viewBox'));
    if (!vb || !vb[2] || !vb[3]) return m;
    var w, h;
    if (outer) { var r = layoutRect(svg); if (r) { w = r.width; h = r.height; } }
    if (!w) w = len(svg, 'width', 'x', vb[2]);
    if (!h) h = len(svg, 'height', 'y', vb[3]);
    var par = String(attr(svg, 'preserveAspectRatio') || 'xMidYMid meet').trim();
    var sx = w / vb[2], sy = h / vb[3], tx = -vb[0], ty = -vb[1];
    if (par.indexOf('none') !== 0) {
      var slice = /slice/.test(par), s = slice ? Math.max(sx, sy) : Math.min(sx, sy);
      var ax = /xMin/.test(par) ? 0 : /xMax/.test(par) ? 1 : 0.5, ay = /YMin/.test(par) ? 0 : /YMax/.test(par) ? 1 : 0.5;
      m = m.translate((w - vb[2] * s) * ax, (h - vb[3] * s) * ay);
      sx = sy = s;
    }
    return m.scale(sx, sy).translate(tx, ty);
  }

  // ---- shapes as point lists ------------------------------------------------------------
  // Each shape becomes one or more polylines in its own user space: curves and arcs are
  // flattened finely enough for bounding boxes and lengths to match to a fraction of a unit.
  var STEPS = 24;
  function pathSubpaths(d) {
    var toks = String(d || '').match(/[a-zA-Z]|[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?/g) || [];
    var out = [], cur = null, i = 0, cmd = '', x = 0, y = 0, sx = 0, sy = 0, lcx = 0, lcy = 0, lq = null;
    function n() { return parseFloat(toks[i++]); }
    function move(nx, ny) { cur = [[nx, ny]]; out.push(cur); x = sx = nx; y = sy = ny; }
    function line(nx, ny) { if (!cur) move(x, y); cur.push([nx, ny]); x = nx; y = ny; }
    function cubic(x1, y1, x2, y2, ex, ey) {
      if (!cur) move(x, y);
      for (var k = 1; k <= STEPS; k++) {
        var t = k / STEPS, u = 1 - t;
        cur.push([u * u * u * x + 3 * u * u * t * x1 + 3 * u * t * t * x2 + t * t * t * ex, u * u * u * y + 3 * u * u * t * y1 + 3 * u * t * t * y2 + t * t * t * ey]);
      }
      lcx = x2; lcy = y2; x = ex; y = ey;
    }
    function quad(x1, y1, ex, ey) {
      if (!cur) move(x, y);
      for (var k = 1; k <= STEPS; k++) { var t = k / STEPS, u = 1 - t; cur.push([u * u * x + 2 * u * t * x1 + t * t * ex, u * u * y + 2 * u * t * y1 + t * t * ey]); }
      lq = [x1, y1]; x = ex; y = ey;
    }
    function arc(rx, ry, rot, large, sweep, ex, ey) {
      if (!cur) move(x, y);
      if (rx === 0 || ry === 0 || (ex === x && ey === y)) { line(ex, ey); return; }
      rx = Math.abs(rx); ry = Math.abs(ry);
      var phi = rot * Math.PI / 180, cs = Math.cos(phi), sn = Math.sin(phi);
      var dx = (x - ex) / 2, dy = (y - ey) / 2, x1p = cs * dx + sn * dy, y1p = -sn * dx + cs * dy;
      var lam = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
      if (lam > 1) { rx *= Math.sqrt(lam); ry *= Math.sqrt(lam); }
      var sign = large === sweep ? -1 : 1;
      var num2 = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p, den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
      var co = sign * Math.sqrt(Math.max(0, num2 / den));
      var cxp = co * rx * y1p / ry, cyp = -co * ry * x1p / rx;
      var cx = cs * cxp - sn * cyp + (x + ex) / 2, cy = sn * cxp + cs * cyp + (y + ey) / 2;
      function ang(ux, uy, vx, vy) { var a = Math.atan2(ux * vy - uy * vx, ux * vx + uy * vy); return a; }
      var t1 = ang(1, 0, (x1p - cxp) / rx, (y1p - cyp) / ry), dt = ang((x1p - cxp) / rx, (y1p - cyp) / ry, (-x1p - cxp) / rx, (-y1p - cyp) / ry);
      if (!sweep && dt > 0) dt -= 2 * Math.PI; else if (sweep && dt < 0) dt += 2 * Math.PI;
      var steps = Math.max(4, Math.ceil(Math.abs(dt) / (Math.PI / 24)));
      for (var k = 1; k <= steps; k++) {
        var a = t1 + dt * k / steps;
        cur.push([cx + rx * Math.cos(a) * cs - ry * Math.sin(a) * sn, cy + rx * Math.cos(a) * sn + ry * Math.sin(a) * cs]);
      }
      x = ex; y = ey;
    }
    while (i < toks.length) {
      if (/[a-zA-Z]/.test(toks[i])) cmd = toks[i++];
      else if (!cmd) { i++; continue; }
      var rel = cmd === cmd.toLowerCase(), C = cmd.toUpperCase(), ox = rel ? x : 0, oy = rel ? y : 0;
      var prevCubic = lcx, prevCubicY = lcy, prevQ = lq;
      if (C !== 'C' && C !== 'S') { lcx = NaN; }
      if (C !== 'Q' && C !== 'T') lq = null;
      switch (C) {
        case 'M': move(ox + n(), oy + n()); cmd = rel ? 'l' : 'L'; break;
        case 'L': line(ox + n(), oy + n()); break;
        case 'H': line(ox + n(), y); break;
        case 'V': line(x, oy + n()); break;
        case 'C': cubic(ox + n(), oy + n(), ox + n(), oy + n(), ox + n(), oy + n()); break;
        case 'S': {
          var rx1 = isNaN(prevCubic) ? x : 2 * x - prevCubic, ry1 = isNaN(prevCubic) ? y : 2 * y - prevCubicY;
          cubic(rx1, ry1, ox + n(), oy + n(), ox + n(), oy + n()); break;
        }
        case 'Q': quad(ox + n(), oy + n(), ox + n(), oy + n()); break;
        case 'T': { var q = prevQ ? [2 * x - prevQ[0], 2 * y - prevQ[1]] : [x, y]; quad(q[0], q[1], ox + n(), oy + n()); break; }
        case 'A': { var a1 = n(), a2 = n(), a3 = n(), a4 = n(), a5 = n(); arc(a1, a2, a3, a4 ? 1 : 0, a5 ? 1 : 0, ox + n(), oy + n()); break; }
        case 'Z': if (cur) { cur.push([sx, sy]); cur.closed = true; } x = sx; y = sy; cur = null; cmd = ''; break;
        default: i++; cmd = '';
      }
    }
    return out;
  }
  function ellipsePoints(cx, cy, rx, ry) {
    var pts = [];
    for (var k = 0; k <= 96; k++) { var a = 2 * Math.PI * k / 96; pts.push([cx + rx * Math.cos(a), cy + ry * Math.sin(a)]); }
    pts.closed = true;
    return pts;
  }
  function pointsAttr(el) {
    var v = (String(attr(el, 'points') || '').match(/[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?/g) || []).map(Number), pts = [];
    for (var k = 0; k + 1 < v.length; k += 2) pts.push([v[k], v[k + 1]]);
    return pts;
  }
  // The shape's outline as polylines in its own user space, or null when it has none.
  function outline(el) {
    switch (tag(el)) {
      case 'rect': {
        var x = len(el, 'x', 'x'), y = len(el, 'y', 'y'), w = len(el, 'width', 'x'), h = len(el, 'height', 'y');
        var rx = attr(el, 'rx') != null ? len(el, 'rx', 'x') : NaN, ry = attr(el, 'ry') != null ? len(el, 'ry', 'y') : NaN;
        if (isNaN(rx)) rx = isNaN(ry) ? 0 : ry; if (isNaN(ry)) ry = rx;
        rx = Math.min(rx, w / 2); ry = Math.min(ry, h / 2);
        if (!rx || !ry) { var p = [[x, y], [x + w, y], [x + w, y + h], [x, y + h], [x, y]]; p.closed = true; return [p]; }
        return pathSubpaths('M' + (x + rx) + ',' + y + 'H' + (x + w - rx) + 'A' + rx + ',' + ry + ' 0 0 1 ' + (x + w) + ',' + (y + ry) + 'V' + (y + h - ry) + 'A' + rx + ',' + ry + ' 0 0 1 ' + (x + w - rx) + ',' + (y + h) + 'H' + (x + rx) + 'A' + rx + ',' + ry + ' 0 0 1 ' + x + ',' + (y + h - ry) + 'V' + (y + ry) + 'A' + rx + ',' + ry + ' 0 0 1 ' + (x + rx) + ',' + y + 'Z');
      }
      case 'circle': { var r = len(el, 'r', 'r'); return [ellipsePoints(len(el, 'cx', 'x'), len(el, 'cy', 'y'), r, r)]; }
      case 'ellipse': return [ellipsePoints(len(el, 'cx', 'x'), len(el, 'cy', 'y'), len(el, 'rx', 'x'), len(el, 'ry', 'y'))];
      case 'line': return [[[len(el, 'x1', 'x'), len(el, 'y1', 'y')], [len(el, 'x2', 'x'), len(el, 'y2', 'y')]]];
      case 'polyline': return [pointsAttr(el)];
      case 'polygon': { var pg = pointsAttr(el); if (pg.length) { pg.push(pg[0]); pg.closed = true; } return [pg]; }
      case 'path': return pathSubpaths(attr(el, 'd'));
    }
    return null;
  }
  function textBox(el) {
    var fs = 16;
    try { fs = parseFloat(g.getComputedStyle(el).fontSize) || num(attr(el, 'font-size'), 16); } catch (_) { fs = num(attr(el, 'font-size'), 16); }
    var text = el.textContent || '', w = 0;
    if (typeof g.__nirvanaMeasureText === 'function') {
      try { w = g.__nirvanaMeasureText('sans-serif', 400, false, fs, text); } catch (_) { w = 0; }
    }
    if (!w) w = text.length * fs * 0.55;
    var x = len(el, 'x', 'x'), y = len(el, 'y', 'y'), anchor = attr(el, 'text-anchor');
    if (anchor === 'middle') x -= w / 2; else if (anchor === 'end') x -= w;
    return text ? [x, y - fs * 0.8, w, fs] : null;
  }

  // ---- bounding boxes -------------------------------------------------------------------
  function boxOfPoints(lists, m) {
    var x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
    lists.forEach(function (pts) {
      pts.forEach(function (p) {
        var x = p[0], y = p[1];
        if (m) { var tx = m.a * x + m.c * y + m.e, ty = m.b * x + m.d * y + m.f; x = tx; y = ty; }
        if (x < x0) x0 = x; if (y < y0) y0 = y; if (x > x1) x1 = x; if (y > y1) y1 = y;
      });
    });
    return x0 === Infinity ? null : [x0, y0, x1 - x0, y1 - y0];
  }
  function unite(a, b) {
    if (!a) return b; if (!b) return a;
    var x0 = Math.min(a[0], b[0]), y0 = Math.min(a[1], b[1]);
    return [x0, y0, Math.max(a[0] + a[2], b[0] + b[2]) - x0, Math.max(a[1] + a[3], b[1] + b[3]) - y0];
  }
  function boxCorners(b) { return [[[b[0], b[1]], [b[0] + b[2], b[1]], [b[0], b[1] + b[3]], [b[0] + b[2], b[1] + b[3]]]]; }
  var CONTAINERS = { g: 1, svg: 1, a: 1, 'switch': 1, symbol: 1, use: 1, defs: 0 };
  // The box in the element's own user space (no transform of its own applied).
  function bbox(el, depth) {
    if (depth > 64) return null;
    var t = tag(el);
    var o = outline(el);
    if (o) return boxOfPoints(o);
    if (t === 'text' || t === 'tspan' || t === 'textpath') return textBox(el);
    if (t === 'image' || t === 'foreignobject') return [len(el, 'x', 'x'), len(el, 'y', 'y'), len(el, 'width', 'x'), len(el, 'height', 'y')];
    if (t === 'use') {
      var href = attr(el, 'href') || (el.getAttributeNS ? el.getAttributeNS('http://www.w3.org/1999/xlink', 'href') : null) || attr(el, 'xlink:href');
      var ref = href && href.charAt(0) === '#' && el.ownerDocument ? el.ownerDocument.getElementById(href.slice(1)) : null;
      if (!ref || ref === el) return null;
      var rb = tag(ref) === 'symbol' ? childrenBox(ref, depth) : bbox(ref, depth + 1);
      return rb && tag(ref) !== 'symbol' ? boxOfPoints(boxCorners(rb), ownTransformNoUse(ref)) : rb;
    }
    if (CONTAINERS[t]) return childrenBox(el, depth);
    return null;
  }
  function ownTransformNoUse(el) { return parseTransform(attr(el, 'transform')); }
  function childrenBox(el, depth) {
    var box = null;
    for (var c = el.firstElementChild; c; c = c.nextElementSibling) {
      var ct = tag(c);
      if (ct === 'defs' || ct === 'clippath' || ct === 'mask' || ct === 'lineargradient' || ct === 'radialgradient' || ct === 'pattern' || ct === 'marker' || ct === 'filter' || ct === 'symbol' || ct === 'title' || ct === 'desc' || ct === 'style' || ct === 'script') continue;
      if (attr(c, 'display') === 'none') continue;
      var cb = bbox(c, depth + 1);
      if (!cb) continue;
      var m = ct === 'svg' ? viewportTransform(c, false) : ownTransform(c);
      box = unite(box, boxOfPoints(boxCorners(cb), m));
    }
    return box;
  }

  // ---- coordinate systems ---------------------------------------------------------------
  function svgAncestors(el) { var out = []; for (var p = el; p && p.nodeType === 1; p = p.parentNode) { out.push(p); if (tag(p) === 'svg' && !isSvgChild(p)) break; } return out; }
  function isSvgChild(el) { var p = el.parentNode; return !!(p && p.nodeType === 1 && (p instanceof SE)); }
  // getCTM (SVG 2 §8.7): user space of `el` to the viewport of its nearest <svg>.
  function ctm(el) {
    var m = new DM();
    var p = el;
    if (tag(el) === 'svg') return isSvgChild(el) ? viewportTransform(el, false) : viewportTransform(el, true);
    while (p && p.nodeType === 1) {
      var t = tag(p);
      if (t === 'svg') { m = (isSvgChild(p) ? viewportTransform(p, false) : viewportTransform(p, true)).multiply(m); break; }
      m = ownTransform(p).multiply(m);
      p = p.parentNode;
    }
    return m;
  }
  function screenCTM(el) {
    var chain = svgAncestors(el), m = new DM(), k;
    for (k = 0; k < chain.length; k++) {
      var n = chain[k], t = tag(n);
      if (t === 'svg') {
        var outer = !isSvgChild(n);
        m = viewportTransform(n, outer).multiply(m);
        if (outer) {
          var r = layoutRect(n) || { left: 0, top: 0 };
          var cs = null; try { cs = g.getComputedStyle(n); } catch (_) {}
          var bl = cs ? num(cs.borderLeftWidth, 0) + num(cs.paddingLeft, 0) : 0, bt = cs ? num(cs.borderTopWidth, 0) + num(cs.paddingTop, 0) : 0;
          m = new DM().translate(r.left + bl, r.top + bt).multiply(m);
          break;
        }
      } else m = ownTransform(n).multiply(m);
    }
    return m;
  }

  // ---- interfaces -----------------------------------------------------------------------
  function rectOf(b) { return new DR(b ? b[0] : 0, b ? b[1] : 0, b ? b[2] : 0, b ? b[3] : 0); }
  def(GE.prototype, 'getBBox', function () { return rectOf(bbox(this, 0)); });
  def(GE.prototype, 'getCTM', function () { return this.isConnected === false ? null : ctm(this); });
  def(GE.prototype, 'getScreenCTM', function () { return this.isConnected === false ? null : screenCTM(this); });
  // Shapes inside an <svg> take their client box from their geometry; the outer <svg>
  // keeps the layout box.
  // The layout box, from the element prototypes above SVGElement (read at call time: the
  // natives move onto Node.prototype after this prelude has run).
  function layoutRect(el) {
    var f = Object.getPrototypeOf(SE.prototype).getBoundingClientRect;
    return typeof f === 'function' && !f.__nirvanaKeep ? f.call(el) : null;
  }
  def(GE.prototype, 'getBoundingClientRect', function () {
    if (!isSvgChild(this)) return layoutRect(this) || new DR(0, 0, 0, 0);
    var b = bbox(this, 0);
    if (!b) return new DR(0, 0, 0, 0);
    var m = screenCTM(this);
    var box = boxOfPoints(boxCorners(b), m);
    return rectOf(box);
  });
  def(GE.prototype, 'getClientRects', function () { return [this.getBoundingClientRect()]; });
  // Natives moved onto Node.prototype later must not take these off again.
  GE.prototype.getBoundingClientRect.__nirvanaKeep = true;
  GE.prototype.getClientRects.__nirvanaKeep = true;

  function totalLength(el) {
    var o = outline(el), total = 0;
    if (!o) return 0;
    o.forEach(function (pts) { for (var k = 1; k < pts.length; k++) total += Math.hypot(pts[k][0] - pts[k - 1][0], pts[k][1] - pts[k - 1][1]); });
    return total;
  }
  if (GEO) {
    def(GEO.prototype, 'getTotalLength', function () { return totalLength(this); });
    def(GEO.prototype, 'getPointAtLength', function (d) {
      var o = outline(this) || [], left = Math.max(0, Number(d) || 0), last = null;
      for (var s = 0; s < o.length; s++) {
        var pts = o[s];
        for (var k = 1; k < pts.length; k++) {
          var seg = Math.hypot(pts[k][0] - pts[k - 1][0], pts[k][1] - pts[k - 1][1]);
          if (left <= seg && seg > 0) { var t = left / seg; return new DP(pts[k - 1][0] + (pts[k][0] - pts[k - 1][0]) * t, pts[k - 1][1] + (pts[k][1] - pts[k - 1][1]) * t); }
          left -= seg; last = pts[k];
        }
        if (!last && pts.length) last = pts[0];
      }
      return new DP(last ? last[0] : 0, last ? last[1] : 0);
    });
    def(GEO.prototype, 'isPointInFill', function (pt) {
      var o = outline(this) || [], x = pt.x, y = pt.y, inside = false;
      o.forEach(function (pts) { for (var k = 0, j = pts.length - 1; k < pts.length; j = k++) { var a = pts[k], b = pts[j]; if ((a[1] > y) !== (b[1] > y) && x < (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0]) inside = !inside; } });
      return inside;
    });
    def(GEO.prototype, 'isPointInStroke', function (pt) {
      var o = outline(this) || [], w = num(attr(this, 'stroke-width'), 1) / 2 + 0.5;
      return o.some(function (pts) { for (var k = 1; k < pts.length; k++) { var a = pts[k - 1], b = pts[k], dx = b[0] - a[0], dy = b[1] - a[1], l2 = dx * dx + dy * dy, t = l2 ? Math.max(0, Math.min(1, ((pt.x - a[0]) * dx + (pt.y - a[1]) * dy) / l2)) : 0; if (Math.hypot(pt.x - a[0] - t * dx, pt.y - a[1] - t * dy) <= w) return true; } return false; });
    });
    getter(GEO.prototype, 'pathLength', function () { var v = attr(this, 'pathLength'); return { baseVal: v == null ? 0 : Number(v), animVal: v == null ? 0 : Number(v) }; });
  }
  // SVGTextContentElement: text measuring.
  var TCE = g.SVGTextContentElement;
  if (TCE) {
    def(TCE.prototype, 'getComputedTextLength', function () { var b = textBox(this); return b ? b[2] : 0; });
    def(TCE.prototype, 'getNumberOfChars', function () { return (this.textContent || '').length; });
    def(TCE.prototype, 'getSubStringLength', function (from, n) { var t = this.textContent || '', b = textBox(this); return t.length && b ? b[2] * Math.min(n, t.length - from) / t.length : 0; });
  }

  // <svg>: factories, viewBox, current time.
  def(SVG.prototype, 'createSVGPoint', function () { return new DP(0, 0); });
  def(SVG.prototype, 'createSVGMatrix', function () { return new DM(); });
  def(SVG.prototype, 'createSVGRect', function () { return new DR(0, 0, 0, 0); });
  def(SVG.prototype, 'createSVGNumber', function () { return { value: 0 }; });
  def(SVG.prototype, 'createSVGAngle', function () { return { value: 0, unitType: 1, valueInSpecifiedUnits: 0, valueAsString: '0' }; });
  def(SVG.prototype, 'createSVGLength', function () { return makeLength(0); });
  def(SVG.prototype, 'createSVGTransform', function () { return makeTransform(new DM()); });
  def(SVG.prototype, 'createSVGTransformFromMatrix', function (m) { return makeTransform(DM.fromMatrix ? DM.fromMatrix(m) : new DM([m.a, m.b, m.c, m.d, m.e, m.f])); });
  def(SVG.prototype, 'getCurrentTime', function () { return 0; });
  def(SVG.prototype, 'setCurrentTime', function () {});
  def(SVG.prototype, 'pauseAnimations', function () {});
  def(SVG.prototype, 'unpauseAnimations', function () {});
  def(SVG.prototype, 'animationsPaused', function () { return false; });
  def(SVG.prototype, 'suspendRedraw', function () { return 1; });
  def(SVG.prototype, 'unsuspendRedraw', function () {});
  def(SVG.prototype, 'unsuspendRedrawAll', function () {});
  def(SVG.prototype, 'forceRedraw', function () {});
  def(SVG.prototype, 'getElementById', function (id) { return this.querySelector('[id="' + String(id).replace(/["\\]/g, '\\$&') + '"]'); });
  def(SVG.prototype, 'checkIntersection', function (el, r) { var b = el.getBBox(); return !(b.x > r.x + r.width || b.x + b.width < r.x || b.y > r.y + r.height || b.y + b.height < r.y); });
  def(SVG.prototype, 'checkEnclosure', function (el, r) { var b = el.getBBox(); return b.x >= r.x && b.y >= r.y && b.x + b.width <= r.x + r.width && b.y + b.height <= r.y + r.height; });
  function animatedRect(el, name) {
    function read() { var v = parseViewBox(attr(el, name)); return v ? new DR(v[0], v[1], v[2], v[3]) : null; }
    return { get baseVal() { return read() || new DR(0, 0, 0, 0); }, get animVal() { return read() || new DR(0, 0, 0, 0); } };
  }
  getter(SVG.prototype, 'viewBox', function () { return animatedRect(this, 'viewBox'); });
  getter(SVG.prototype, 'currentScale', function () { return 1; });
  getter(SVG.prototype, 'currentTranslate', function () { return new DP(0, 0); });

  // Animated lengths (el.width.baseVal.value) on the elements that have them.
  function makeLength(v, el, name, axis) {
    var o = {
      unitType: 1, SVG_LENGTHTYPE_NUMBER: 1, SVG_LENGTHTYPE_PERCENTAGE: 2, SVG_LENGTHTYPE_PX: 5,
      get value() { return el ? len(el, name, axis) : v; },
      set value(x) { if (el) el.setAttribute(name, String(x)); else v = Number(x); },
      get valueInSpecifiedUnits() { return el ? num(attr(el, name), 0) : v; },
      get valueAsString() { return el ? String(attr(el, name) || '0') : String(v); },
      newValueSpecifiedUnits: function (t, x) { this.value = x; },
      convertToSpecifiedUnits: function () {}
    };
    return o;
  }
  function animLength(proto, name, axis) {
    if (!proto || Object.prototype.hasOwnProperty.call(proto, name)) return;
    getter(proto, name, function () { var el = this; return { baseVal: makeLength(0, el, name, axis), animVal: makeLength(0, el, name, axis) }; });
  }
  [[SVG, ['x', 'y'], ['width', 'height']], [g.SVGRectElement, ['x', 'y', 'rx', 'ry'], ['width', 'height']], [g.SVGCircleElement, ['cx', 'cy'], ['r']],
   [g.SVGEllipseElement, ['cx', 'cy', 'rx', 'ry'], []], [g.SVGLineElement, ['x1', 'y1', 'x2', 'y2'], []], [g.SVGUseElement, ['x', 'y'], ['width', 'height']],
   [g.SVGImageElement && g.SVGImageElement.prototype && g.SVGImageElement, ['x', 'y'], ['width', 'height']], [g.SVGForeignObjectElement, ['x', 'y'], ['width', 'height']]
  ].forEach(function (d) {
    if (!d[0]) return;
    d[1].forEach(function (n) { animLength(d[0].prototype, n, /y/.test(n) ? 'y' : 'x'); });
    d[2].forEach(function (n) { animLength(d[0].prototype, n, n === 'height' ? 'y' : n === 'r' ? 'r' : 'x'); });
  });

  // el.transform.baseVal: the transform attribute as a list (consolidate() merges it).
  function makeTransform(m) {
    return { type: 1, matrix: m, angle: 0, setMatrix: function (x) { this.matrix = DM.fromMatrix ? DM.fromMatrix(x) : x; },
      setTranslate: function (x, y) { this.matrix = new DM().translate(x, y); this.type = 2; },
      setScale: function (x, y) { this.matrix = new DM().scale(x, y); this.type = 3; },
      setRotate: function (a, cx, cy) { this.matrix = new DM().translate(cx || 0, cy || 0).rotate(a).translate(-(cx || 0), -(cy || 0)); this.type = 4; this.angle = a; } };
  }
  function matrixString(m) { return 'matrix(' + [m.a, m.b, m.c, m.d, m.e, m.f].join(' ') + ')'; }
  function transformList(el) {
    var items = [];
    var src = attr(el, 'transform');
    if (src) items.push(makeTransform(parseTransform(src)));
    function commit() { if (items.length) el.setAttribute('transform', items.map(function (t) { return matrixString(t.matrix); }).join(' ')); else el.removeAttribute('transform'); }
    return {
      get numberOfItems() { return items.length; }, get length() { return items.length; },
      getItem: function (i) { return items[i]; },
      clear: function () { items.length = 0; commit(); },
      initialize: function (t) { items.length = 0; items.push(t); commit(); return t; },
      appendItem: function (t) { items.push(t); commit(); return t; },
      insertItemBefore: function (t, i) { items.splice(i, 0, t); commit(); return t; },
      replaceItem: function (t, i) { items[i] = t; commit(); return t; },
      removeItem: function (i) { var t = items.splice(i, 1)[0]; commit(); return t; },
      createSVGTransformFromMatrix: function (m) { return makeTransform(DM.fromMatrix ? DM.fromMatrix(m) : m); },
      consolidate: function () { if (!items.length) return null; var m = items.reduce(function (a, t) { return a.multiply(t.matrix); }, new DM()); items.length = 0; var t = makeTransform(m); items.push(t); return t; }
    };
  }
  if (!Object.prototype.hasOwnProperty.call(GE.prototype, 'transform')) {
    getter(GE.prototype, 'transform', function () { var el = this, list = transformList(el); return { baseVal: list, animVal: list }; });
  }
  getter(SE.prototype, 'ownerSVGElement', function () { for (var p = this.parentNode; p && p.nodeType === 1; p = p.parentNode) if (tag(p) === 'svg') return p; return null; });
  getter(SE.prototype, 'viewportElement', function () { for (var p = this.parentNode; p && p.nodeType === 1; p = p.parentNode) { var t = tag(p); if (t === 'svg' || t === 'symbol') return p; } return null; });
  if (!g.SVGPoint) g.SVGPoint = DP;
  if (!g.SVGMatrix) g.SVGMatrix = DM;
  if (!g.SVGRect) g.SVGRect = DR;
})(globalThis);
