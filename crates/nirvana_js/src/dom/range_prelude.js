// DOM Ranges, Selection and CharacterData (WHATWG DOM §4.10, §5; Selection API).
//
// A live Range keeps only an id: its boundary points live in the document tree, which
// moves them on every insertion, removal, text change, split and normalize. The
// algorithms defined in terms of node operations (deleteContents, extractContents,
// cloneContents, insertNode, surroundContents) run here on top of the node methods,
// so the tree's own bookkeeping keeps every other live range right as they mutate.
// Natives: __nirvanaRangeNew/Drop/Get/Set, __nirvanaBoundaryCompare, __nirvanaNodeLength,
// __nirvanaNodeIndex, __nirvanaTreeRoot, __nirvanaReplaceData, __nirvanaSplitText,
// __nirvanaNormalize.
(function () {
  var g = globalThis;
  var doc = g.document;
  if (typeof g.__nirvanaRangeNew !== 'function') return;
  var rangeNew = g.__nirvanaRangeNew, rangeDrop = g.__nirvanaRangeDrop;
  var rangeGet = g.__nirvanaRangeGet, rangeSet = g.__nirvanaRangeSet;
  var bcmp = g.__nirvanaBoundaryCompare, nodeLen = g.__nirvanaNodeLength;
  var nodeIdx = g.__nirvanaNodeIndex, treeRoot = g.__nirvanaTreeRoot;
  var replaceDataNative = g.__nirvanaReplaceData, splitTextNative = g.__nirvanaSplitText;
  var normalizeNative = g.__nirvanaNormalize;

  function DOMEx(message, name) { return new g.DOMException(message, name); }
  function method(proto, name, fn) {
    Object.defineProperty(proto, name, { value: fn, writable: true, configurable: true, enumerable: true });
  }
  function accessor(proto, name, get) {
    Object.defineProperty(proto, name, { get: get, configurable: true, enumerable: true });
  }
  function need(args, n, iface, name) {
    if (args.length < n) {
      throw new TypeError("Failed to execute '" + name + "' on '" + iface + "': " + n + ' argument' + (n > 1 ? 's' : '') + ' required, but only ' + args.length + ' present.');
    }
  }
  function isNode(n) {
    if (!n || typeof n !== 'object') return false;
    if (g.Node && n instanceof g.Node) return true;
    return n === doc || typeof n.nodeType === 'number' && n.__nodeId !== undefined;
  }
  function needNode(n, iface, name, i) {
    if (!isNode(n)) throw new TypeError("Failed to execute '" + name + "' on '" + iface + "': parameter " + i + " is not of type 'Node'.");
  }
  // WebIDL unsigned long / unsigned short.
  function u32(v) { return Number(v) >>> 0; }
  function u16(v) { return (Number(v) >>> 0) & 0xFFFF; }
  function isDoctype(n) { return n && n.nodeType === 10; }
  function isCharData(n) { var t = n && n.nodeType; return t === 3 || t === 4 || t === 7 || t === 8; }
  function isPI(n) { return n && n.nodeType === 7; }
  function isText(n) { var t = n && n.nodeType; return t === 3 || t === 4; }
  function lengthOf(n) { return isDoctype(n) ? 0 : nodeLen(n); }
  function indexOf(n) { return nodeIdx(n); }
  // A node outside the tree (the scripted doctype) is its own root.
  function rootOf(n) { return isDoctype(n) && n.__nodeId === undefined ? n : treeRoot(n); }
  function inclusiveAncestor(a, b) {
    for (var n = b, i = 0; n && i < 100000; n = n.parentNode, i++) if (n === a) return true;
    return false;
  }
  // Tree order position of boundary point (a, ao) relative to (b, bo).
  function cmp(a, ao, b, bo) { var r = bcmp(a, ao, b, bo); return r === null ? NaN : r; }

  // ---- AbstractRange / StaticRange ------------------------------------------------------
  function AbstractRange() { throw new TypeError('Illegal constructor'); }
  g.AbstractRange = AbstractRange;

  function StaticRange(init) {
    if (!new.target) throw new TypeError("Failed to construct 'StaticRange': Please use the 'new' operator.");
    if (!init || typeof init !== 'object') throw new TypeError("Failed to construct 'StaticRange': The provided value is not of type 'StaticRangeInit'.");
    ['startContainer', 'startOffset', 'endContainer', 'endOffset'].forEach(function (k) {
      if (!(k in init)) throw new TypeError("Failed to construct 'StaticRange': required member " + k + ' is undefined.');
    });
    needNode(init.startContainer, 'StaticRange', 'constructor', 1);
    needNode(init.endContainer, 'StaticRange', 'constructor', 1);
    if (isDoctype(init.startContainer) || isDoctype(init.endContainer) || init.startContainer.nodeType === 2 || init.endContainer.nodeType === 2) {
      throw DOMEx('Failed to construct \'StaticRange\': The supplied node is an Attr or DocumentType.', 'InvalidNodeTypeError');
    }
    Object.defineProperty(this, '__sr', { value: [init.startContainer, u32(init.startOffset), init.endContainer, u32(init.endOffset)] });
  }
  StaticRange.prototype = Object.create(AbstractRange.prototype, { constructor: { value: StaticRange, writable: true, configurable: true } });
  Object.setPrototypeOf(StaticRange, AbstractRange);
  accessor(StaticRange.prototype, 'startContainer', function () { return this.__sr[0]; });
  accessor(StaticRange.prototype, 'startOffset', function () { return this.__sr[1]; });
  accessor(StaticRange.prototype, 'endContainer', function () { return this.__sr[2]; });
  accessor(StaticRange.prototype, 'endOffset', function () { return this.__sr[3]; });
  accessor(StaticRange.prototype, 'collapsed', function () { var s = this.__sr; return s[0] === s[2] && s[1] === s[3]; });
  g.StaticRange = StaticRange;

  // ---- Range ----------------------------------------------------------------------------
  var reaper = typeof g.FinalizationRegistry === 'function' ? new g.FinalizationRegistry(function (id) { rangeDrop(id); }) : null;

  function Range() {
    if (!new.target) throw new TypeError("Failed to construct 'Range': Please use the 'new' operator.");
    var id = rangeNew();
    Object.defineProperty(this, '__rid', { value: id });
    if (reaper) reaper.register(this, id);
  }
  Range.prototype = Object.create(AbstractRange.prototype, { constructor: { value: Range, writable: true, configurable: true } });
  Object.setPrototypeOf(Range, AbstractRange);
  var RP = Range.prototype;
  [['START_TO_START', 0], ['START_TO_END', 1], ['END_TO_END', 2], ['END_TO_START', 3]].forEach(function (c) {
    Object.defineProperty(Range, c[0], { value: c[1], enumerable: true });
    Object.defineProperty(RP, c[0], { value: c[1], enumerable: true });
  });
  function pts(r) {
    if (!r || r.__rid === undefined) throw new TypeError('Illegal invocation');
    return rangeGet(r.__rid) || [doc, 0, doc, 0];
  }
  function setPts(r, sn, so, en, eo) { rangeSet(r.__rid, sn, so, en, eo); }
  function rangeRoot(r) { return rootOf(pts(r)[0]); }

  accessor(RP, 'startContainer', function () { return pts(this)[0]; });
  accessor(RP, 'startOffset', function () { return pts(this)[1]; });
  accessor(RP, 'endContainer', function () { return pts(this)[2]; });
  accessor(RP, 'endOffset', function () { return pts(this)[3]; });
  accessor(RP, 'collapsed', function () { var p = pts(this); return p[0] === p[2] && p[1] === p[3]; });
  function commonAncestor(p) {
    var n = p[0];
    while (n && !inclusiveAncestor(n, p[2])) n = n.parentNode;
    return n || p[0];
  }
  accessor(RP, 'commonAncestorContainer', function () { return commonAncestor(pts(this)); });

  // "Set the start or end" (DOM §5.5).
  function setBoundary(r, node, offset, isStart) {
    if (isDoctype(node)) throw DOMEx('The node provided is of type \'DocumentType\'.', 'InvalidNodeTypeError');
    if (offset > lengthOf(node)) throw DOMEx('The offset ' + offset + ' is larger than the node\'s length (' + lengthOf(node) + ').', 'IndexSizeError');
    var p = pts(r), sameRoot = rangeRoot(r) === rootOf(node);
    if (isStart) {
      if (!sameRoot || cmp(node, offset, p[2], p[3]) > 0) setPts(r, node, offset, node, offset);
      else setPts(r, node, offset, p[2], p[3]);
    } else if (!sameRoot || cmp(node, offset, p[0], p[1]) < 0) {
      setPts(r, node, offset, node, offset);
    } else {
      setPts(r, p[0], p[1], node, offset);
    }
  }
  method(RP, 'setStart', function setStart(node, offset) {
    need(arguments, 2, 'Range', 'setStart'); needNode(node, 'Range', 'setStart', 1);
    setBoundary(this, node, u32(offset), true);
  });
  method(RP, 'setEnd', function setEnd(node, offset) {
    need(arguments, 2, 'Range', 'setEnd'); needNode(node, 'Range', 'setEnd', 1);
    setBoundary(this, node, u32(offset), false);
  });
  function parentOrThrow(node) {
    var parent = node.parentNode;
    if (!parent) throw DOMEx('the given Node has no parent.', 'InvalidNodeTypeError');
    return parent;
  }
  method(RP, 'setStartBefore', function setStartBefore(node) {
    need(arguments, 1, 'Range', 'setStartBefore'); needNode(node, 'Range', 'setStartBefore', 1);
    setBoundary(this, parentOrThrow(node), indexOf(node), true);
  });
  method(RP, 'setStartAfter', function setStartAfter(node) {
    need(arguments, 1, 'Range', 'setStartAfter'); needNode(node, 'Range', 'setStartAfter', 1);
    setBoundary(this, parentOrThrow(node), indexOf(node) + 1, true);
  });
  method(RP, 'setEndBefore', function setEndBefore(node) {
    need(arguments, 1, 'Range', 'setEndBefore'); needNode(node, 'Range', 'setEndBefore', 1);
    setBoundary(this, parentOrThrow(node), indexOf(node), false);
  });
  method(RP, 'setEndAfter', function setEndAfter(node) {
    need(arguments, 1, 'Range', 'setEndAfter'); needNode(node, 'Range', 'setEndAfter', 1);
    setBoundary(this, parentOrThrow(node), indexOf(node) + 1, false);
  });
  method(RP, 'collapse', function collapse(toStart) {
    var p = pts(this);
    if (toStart) setPts(this, p[0], p[1], p[0], p[1]);
    else setPts(this, p[2], p[3], p[2], p[3]);
  });
  function selectNode(r, node) {
    var parent = parentOrThrow(node), i = indexOf(node);
    setPts(r, parent, i, parent, i + 1);
  }
  method(RP, 'selectNode', function (node) {
    need(arguments, 1, 'Range', 'selectNode'); needNode(node, 'Range', 'selectNode', 1);
    selectNode(this, node);
  });
  function selectContents(r, node) {
    if (isDoctype(node)) throw DOMEx('The node provided is of type \'DocumentType\'.', 'InvalidNodeTypeError');
    setPts(r, node, 0, node, lengthOf(node));
  }
  method(RP, 'selectNodeContents', function selectNodeContents(node) {
    need(arguments, 1, 'Range', 'selectNodeContents'); needNode(node, 'Range', 'selectNodeContents', 1);
    selectContents(this, node);
  });
  method(RP, 'compareBoundaryPoints', function compareBoundaryPoints(how, source) {
    need(arguments, 2, 'Range', 'compareBoundaryPoints');
    if (!source || source.__rid === undefined) throw new TypeError("Failed to execute 'compareBoundaryPoints' on 'Range': parameter 2 is not of type 'Range'.");
    how = u16(how);
    if (how > 3) throw DOMEx('The comparison method provided must be one of \'START_TO_START\', \'START_TO_END\', \'END_TO_END\', or \'END_TO_START\'.', 'NotSupportedError');
    if (rangeRoot(this) !== rangeRoot(source)) throw DOMEx('The two Ranges are not in the same tree.', 'WrongDocumentError');
    var a = pts(this), b = pts(source), r;
    if (how === 0) r = cmp(a[0], a[1], b[0], b[1]);
    else if (how === 1) r = cmp(a[2], a[3], b[0], b[1]);
    else if (how === 2) r = cmp(a[2], a[3], b[2], b[3]);
    else r = cmp(a[0], a[1], b[2], b[3]);
    return r;
  });
  function checkPoint(node, offset) {
    if (isDoctype(node)) throw DOMEx('The node provided is of type \'DocumentType\'.', 'InvalidNodeTypeError');
    if (offset > lengthOf(node)) throw DOMEx('The offset ' + offset + ' is larger than the node\'s length (' + lengthOf(node) + ').', 'IndexSizeError');
  }
  method(RP, 'comparePoint', function comparePoint(node, offset) {
    need(arguments, 2, 'Range', 'comparePoint'); needNode(node, 'Range', 'comparePoint', 1);
    offset = u32(offset);
    if (rootOf(node) !== rangeRoot(this)) throw DOMEx('The node provided and the Range are not in the same tree.', 'WrongDocumentError');
    checkPoint(node, offset);
    var p = pts(this);
    if (cmp(node, offset, p[0], p[1]) < 0) return -1;
    if (cmp(node, offset, p[2], p[3]) > 0) return 1;
    return 0;
  });
  method(RP, 'isPointInRange', function isPointInRange(node, offset) {
    need(arguments, 2, 'Range', 'isPointInRange'); needNode(node, 'Range', 'isPointInRange', 1);
    offset = u32(offset);
    if (rootOf(node) !== rangeRoot(this)) return false;
    checkPoint(node, offset);
    var p = pts(this);
    return !(cmp(node, offset, p[0], p[1]) < 0 || cmp(node, offset, p[2], p[3]) > 0);
  });
  method(RP, 'intersectsNode', function intersectsNode(node) {
    need(arguments, 1, 'Range', 'intersectsNode'); needNode(node, 'Range', 'intersectsNode', 1);
    if (rootOf(node) !== rangeRoot(this)) return false;
    var parent = node.parentNode;
    if (!parent) return true;
    var i = indexOf(node), p = pts(this);
    return cmp(parent, i, p[2], p[3]) < 0 && cmp(parent, i + 1, p[0], p[1]) > 0;
  });
  method(RP, 'cloneRange', function cloneRange() {
    var p = pts(this), r = new Range();
    setPts(r, p[0], p[1], p[2], p[3]);
    return r;
  });
  method(RP, 'detach', function detach() {});

  // "Contained" and "partially contained" (DOM §5.5).
  function contained(node, p, root) {
    return rootOf(node) === root && cmp(node, 0, p[0], p[1]) > 0 && cmp(node, lengthOf(node), p[2], p[3]) < 0;
  }
  function partiallyContained(node, p) {
    var s = inclusiveAncestor(node, p[0]), e = inclusiveAncestor(node, p[2]);
    return s !== e;
  }
  function kids(n) { var out = [], c = n.firstChild; while (c) { out.push(c); c = c.nextSibling; } return out; }
  function nextInTree(n, stop) {
    if (n.firstChild) return n.firstChild;
    while (n && n !== stop) {
      if (n.nextSibling) return n.nextSibling;
      n = n.parentNode;
    }
    return null;
  }
  function nextSkipping(n, stop) {
    while (n && n !== stop) {
      if (n.nextSibling) return n.nextSibling;
      n = n.parentNode;
    }
    return null;
  }

  method(RP, 'toString', function toString() {
    var p = pts(this), s = '';
    if (p[0] === p[2] && isText(p[0])) return String(p[0].data).substring(p[1], p[3]);
    if (isText(p[0])) s += String(p[0].data).substring(p[1]);
    var root = rootOf(p[0]), top = commonAncestor(p);
    for (var n = nextInTree(top, top); n; n = nextInTree(n, top)) {
      if (isText(n) && contained(n, p, root)) s += n.data;
    }
    if (isText(p[2])) s += String(p[2].data).substring(0, p[3]);
    return s;
  });

  function cloneShallow(n) { return n.cloneNode(false); }
  function newFragment() { return doc.createDocumentFragment(); }
  function replaceData(node, offset, count, data) {
    var err = replaceDataNative(node, offset, count, data);
    if (err) throw DOMEx('The offset ' + offset + ' is larger than the node\'s length.', err);
  }
  function remove(n) { if (n.parentNode) n.parentNode.removeChild(n); }

  // The new collapsed point after removing the contents (deleteContents/extract step).
  function collapsePoint(sn, so, en) {
    if (inclusiveAncestor(sn, en)) return [sn, so];
    var ref = sn;
    while (ref.parentNode && !inclusiveAncestor(ref.parentNode, en)) ref = ref.parentNode;
    return [ref.parentNode, indexOf(ref) + 1];
  }

  method(RP, 'deleteContents', function deleteContents() {
    var p = pts(this);
    if (p[0] === p[2] && p[1] === p[3]) return;
    var sn = p[0], so = p[1], en = p[2], eo = p[3];
    if (sn === en && isCharData(sn)) { replaceData(sn, so, eo - so, ''); return; }
    var root = rootOf(sn), top = commonAncestor(p), doomed = [];
    for (var n = nextInTree(top, top); n;) {
      if (contained(n, p, root)) { doomed.push(n); n = nextSkipping(n, top); } else n = nextInTree(n, top);
    }
    var at = collapsePoint(sn, so, en);
    if (isCharData(sn)) replaceData(sn, so, lengthOf(sn) - so, '');
    doomed.forEach(remove);
    if (isCharData(en)) replaceData(en, 0, eo, '');
    setPts(this, at[0], at[1], at[0], at[1]);
  });

  function childrenInfo(top, p, root) {
    var first = null, last = null, inside = [], list = kids(top);
    if (!inclusiveAncestor(p[0], p[2])) {
      for (var i = 0; i < list.length; i++) if (partiallyContained(list[i], p)) { first = list[i]; break; }
    }
    if (!inclusiveAncestor(p[2], p[0])) {
      for (var j = list.length - 1; j >= 0; j--) if (partiallyContained(list[j], p)) { last = list[j]; break; }
    }
    for (var k = 0; k < list.length; k++) if (contained(list[k], p, root)) inside.push(list[k]);
    for (var d = 0; d < inside.length; d++) {
      if (isDoctype(inside[d])) throw DOMEx('The Range contains a DocumentType node.', 'HierarchyRequestError');
    }
    return { first: first, last: last, inside: inside };
  }
  function subrange(sn, so, en, eo) { var r = new Range(); setPts(r, sn, so, en, eo); return r; }

  // "Extract" (DOM §5.5).
  function extract(r) {
    var frag = newFragment(), p = pts(r);
    if (p[0] === p[2] && p[1] === p[3]) return frag;
    var sn = p[0], so = p[1], en = p[2], eo = p[3], clone;
    if (sn === en && isCharData(sn)) {
      clone = cloneShallow(sn);
      clone.data = String(sn.data).substring(so, eo);
      frag.appendChild(clone);
      replaceData(sn, so, eo - so, '');
      return frag;
    }
    var root = rootOf(sn), top = commonAncestor(p), info = childrenInfo(top, p, root);
    var at = collapsePoint(sn, so, en);
    if (info.first && isCharData(info.first)) {
      clone = cloneShallow(sn);
      clone.data = String(sn.data).substring(so);
      frag.appendChild(clone);
      replaceData(sn, so, lengthOf(sn) - so, '');
    } else if (info.first) {
      clone = cloneShallow(info.first);
      frag.appendChild(clone);
      clone.appendChild(extract(subrange(sn, so, info.first, lengthOf(info.first))));
    }
    info.inside.forEach(function (c) { frag.appendChild(c); });
    if (info.last && isCharData(info.last)) {
      clone = cloneShallow(en);
      clone.data = String(en.data).substring(0, eo);
      frag.appendChild(clone);
      replaceData(en, 0, eo, '');
    } else if (info.last) {
      clone = cloneShallow(info.last);
      frag.appendChild(clone);
      clone.appendChild(extract(subrange(info.last, 0, en, eo)));
    }
    setPts(r, at[0], at[1], at[0], at[1]);
    return frag;
  }
  method(RP, 'extractContents', function extractContents() { pts(this); return extract(this); });

  // "Clone the contents" (DOM §5.5).
  function cloneContents(r) {
    var frag = newFragment(), p = pts(r);
    if (p[0] === p[2] && p[1] === p[3]) return frag;
    var sn = p[0], so = p[1], en = p[2], eo = p[3], clone;
    if (sn === en && isCharData(sn)) {
      clone = cloneShallow(sn);
      clone.data = String(sn.data).substring(so, eo);
      frag.appendChild(clone);
      return frag;
    }
    var root = rootOf(sn), top = commonAncestor(p), info = childrenInfo(top, p, root);
    if (info.first && isCharData(info.first)) {
      clone = cloneShallow(sn);
      clone.data = String(sn.data).substring(so);
      frag.appendChild(clone);
    } else if (info.first) {
      clone = cloneShallow(info.first);
      frag.appendChild(clone);
      clone.appendChild(cloneContents(subrange(sn, so, info.first, lengthOf(info.first))));
    }
    info.inside.forEach(function (c) { frag.appendChild(c.cloneNode(true)); });
    if (info.last && isCharData(info.last)) {
      clone = cloneShallow(en);
      clone.data = String(en.data).substring(0, eo);
      frag.appendChild(clone);
    } else if (info.last) {
      clone = cloneShallow(info.last);
      frag.appendChild(clone);
      clone.appendChild(cloneContents(subrange(info.last, 0, en, eo)));
    }
    return frag;
  }
  method(RP, 'cloneContents', function () { pts(this); return cloneContents(this); });

  // "Insert" a node into a range (DOM §5.5).
  function insertInto(r, node) {
    var p = pts(r), sn = p[0], so = p[1];
    var t = sn.nodeType;
    if (t === 7 || t === 8 || (isText(sn) && !sn.parentNode) || sn === node) {
      throw DOMEx('The Range starts in a node that cannot hold the new node.', 'HierarchyRequestError');
    }
    var ref = isText(sn) ? sn : (kids(sn)[so] || null);
    var parent = ref ? ref.parentNode : sn;
    // Pre-insertion validity (DOM §4.2.3) before anything is split.
    if (inclusiveAncestor(node, parent)) throw DOMEx('The new child element contains the parent.', 'HierarchyRequestError');
    if (isDoctype(node) || (node.nodeType === 3 && parent.nodeType === 9)) {
      throw DOMEx('Nodes of this type may not be inserted here.', 'HierarchyRequestError');
    }
    if (isText(sn)) {
      ref = sn.splitText(so);
    }
    if (node === ref) ref = ref.nextSibling;
    if (node.parentNode) remove(node);
    var newOffset = ref ? indexOf(ref) : lengthOf(parent);
    newOffset += node.nodeType === 11 ? lengthOf(node) : 1;
    parent.insertBefore(node, ref);
    var q = pts(r);
    if (q[0] === q[2] && q[1] === q[3]) setPts(r, q[0], q[1], parent, newOffset);
  }
  method(RP, 'insertNode', function insertNode(node) {
    need(arguments, 1, 'Range', 'insertNode'); needNode(node, 'Range', 'insertNode', 1);
    insertInto(this, node);
  });
  method(RP, 'surroundContents', function surroundContents(newParent) {
    need(arguments, 1, 'Range', 'surroundContents'); needNode(newParent, 'Range', 'surroundContents', 1);
    var p = pts(this);
    for (var n = p[0]; n; n = n.parentNode) {
      if (!inclusiveAncestor(n, p[2]) && !isText(n)) throw DOMEx('The Range has partially selected a non-Text node.', 'InvalidStateError');
    }
    for (var m = p[2]; m; m = m.parentNode) {
      if (!inclusiveAncestor(m, p[0]) && !isText(m)) throw DOMEx('The Range has partially selected a non-Text node.', 'InvalidStateError');
    }
    var t = newParent.nodeType;
    if (t === 9 || t === 10 || t === 11) throw DOMEx('The node provided is a Document, DocumentType or DocumentFragment.', 'InvalidNodeTypeError');
    var frag = extract(this);
    while (newParent.firstChild) newParent.removeChild(newParent.firstChild);
    insertInto(this, newParent);
    newParent.appendChild(frag);
    selectNode(this, newParent);
  });

  var oldRange = g.Range && g.Range.prototype;
  var ccf = oldRange && oldRange.createContextualFragment;
  method(RP, 'createContextualFragment', function createContextualFragment(html) {
    need(arguments, 1, 'Range', 'createContextualFragment');
    var p = pts(this), node = p[0];
    var ctx = node.nodeType === 1 ? node : node.parentNode;
    if (!ctx || ctx.nodeType !== 1 || /^html$/i.test(ctx.nodeName)) ctx = doc.createElement('body');
    if (ccf) return ccf.call(this, html);
    var t = doc.createElement(ctx.nodeName.toLowerCase());
    t.innerHTML = String(html);
    var f = newFragment();
    while (t.firstChild) f.appendChild(t.firstChild);
    return f;
  });
  // Geometry is filled in once layout can answer (see the geometry section below).
  method(RP, 'getClientRects', function getClientRects() { return rectList(rangeRects(this)); });
  method(RP, 'getBoundingClientRect', function getBoundingClientRect() { return unionRect(rangeRects(this)); });
  function textRects(node, from, to) { return flatRects(typeof g.__nirvanaTextRects === 'function' ? g.__nirvanaTextRects(node, from, to) : []); }
  g.Range = Range;
  if (doc) {
    method(doc, 'createRange', function createRange() { return new Range(); });
  }

  // ---- Range geometry -------------------------------------------------------------------
  function makeRect(x, y, w, h) {
    if (typeof g.DOMRect === 'function') { try { return new g.DOMRect(x, y, w, h); } catch (e) {} }
    return { x: x, y: y, width: w, height: h, left: Math.min(x, x + w), top: Math.min(y, y + h), right: Math.max(x, x + w), bottom: Math.max(y, y + h) };
  }
  function unionRect(list) {
    var any = null;
    for (var i = 0; i < list.length; i++) {
      var r = list[i];
      if (!(r.width || r.height)) continue;
      if (!any) { any = [r.left, r.top, r.right, r.bottom]; continue; }
      any[0] = Math.min(any[0], r.left); any[1] = Math.min(any[1], r.top);
      any[2] = Math.max(any[2], r.right); any[3] = Math.max(any[3], r.bottom);
    }
    if (!any) return list.length ? list[0] : makeRect(0, 0, 0, 0);
    return makeRect(any[0], any[1], any[2] - any[0], any[3] - any[1]);
  }
  function elementRects(el) { return el.getClientRects ? Array.prototype.slice.call(el.getClientRects()) : []; }
  function rectList(list) {
    if (g.__nirvanaGeometry) return g.__nirvanaGeometry.rectList(list);
    Object.defineProperty(list, 'item', { value: function (i) { return this[i >>> 0] || null; }, configurable: true });
    return list;
  }
  function flatRects(raw) {
    var out = [];
    for (var i = 0; raw && i + 3 < raw.length; i += 4) out.push(makeRect(raw[i], raw[i + 1], raw[i + 2], raw[i + 3]));
    return out;
  }

  // Element.getClientRects (CSSOM View §6.1): an inline box split over lines has one box
  // per line; any other box has its border box.
  var EP = g.Element && g.Element.prototype;
  if (EP && typeof g.__nirvanaLineRects === 'function') {
    method(EP, 'getClientRects', function getClientRects() {
      if (!this.isConnected) return rectList([]);
      var cs = g.getComputedStyle ? g.getComputedStyle(this) : null;
      var display = cs ? cs.display : '';
      if (display === 'none') return rectList([]);
      if (display === 'inline') {
        var lines = flatRects(g.__nirvanaLineRects(this));
        if (lines.length) return rectList(lines);
      }
      var r = this.getBoundingClientRect();
      if (display === 'contents' || (!r.width && !r.height && display === 'inline')) return rectList([]);
      return rectList([makeRect(r.x, r.y, r.width, r.height)]);
    });
  }

  // CaretPosition and document.caretPositionFromPoint / caretRangeFromPoint (CSSOM View §5.1).
  function CaretPosition() { throw new TypeError('Illegal constructor'); }
  g.CaretPosition = CaretPosition;
  accessor(CaretPosition.prototype, 'offsetNode', function () { return this.__cp[0]; });
  accessor(CaretPosition.prototype, 'offset', function () { return this.__cp[1]; });
  method(CaretPosition.prototype, 'getClientRect', function getClientRect() {
    var n = this.__cp[0], o = this.__cp[1];
    if (!isText(n)) return n.getBoundingClientRect ? n.getBoundingClientRect() : null;
    var r = textRects(n, o, o);
    return r.length ? r[0] : null;
  });
  function caretAt(x, y) {
    if (typeof g.__nirvanaCaretAt !== 'function') return null;
    return g.__nirvanaCaretAt(x, y);
  }
  if (doc) {
    method(doc, 'caretPositionFromPoint', function caretPositionFromPoint(x, y) {
      need(arguments, 2, 'Document', 'caretPositionFromPoint');
      var hit = caretAt(Number(x), Number(y));
      if (!hit) return null;
      var cp = Object.create(CaretPosition.prototype);
      Object.defineProperty(cp, '__cp', { value: [hit[0], hit[1]] });
      return cp;
    });
    method(doc, 'caretRangeFromPoint', function caretRangeFromPoint(x, y) {
      var hit = caretAt(Number(x), Number(y));
      if (!hit) return null;
      var r = new Range();
      setPts(r, hit[0], hit[1], hit[0], hit[1]);
      return r;
    });
  }
  // CSSOM View §6.2: the border boxes of elements selected whole (whose parent is not),
  // then the boxes of the selected part of each Text node.
  function rangeRects(r) {
    var p = pts(r), out = [];
    var sn = p[0], so = p[1], en = p[2], eo = p[3];
    if (sn === en && isText(sn)) return textRects(sn, so, eo);
    var root = rootOf(sn), top = commonAncestor(p);
    if (isText(sn)) out = out.concat(textRects(sn, so, lengthOf(sn)));
    for (var n = nextInTree(top, top); n; n = nextInTree(n, top)) {
      if (!contained(n, p, root)) continue;
      if (n.nodeType === 1 && !(n.parentNode && contained(n.parentNode, p, root))) out = out.concat(elementRects(n));
      else if (isText(n)) out = out.concat(textRects(n, 0, lengthOf(n)));
    }
    if (isText(en) && en !== sn) out = out.concat(textRects(en, 0, eo));
    return out;
  }

  // ---- CharacterData, Text, Node.normalize ------------------------------------------------
  var CDP = g.CharacterData && g.CharacterData.prototype;
  if (CDP) {
    method(CDP, 'substringData', function substringData(offset, count) {
      need(arguments, 2, 'CharacterData', 'substringData');
      offset = u32(offset); count = u32(count);
      var d = String(this.data);
      if (offset > d.length) throw DOMEx('The offset ' + offset + ' is greater than the node\'s length (' + d.length + ').', 'IndexSizeError');
      return d.substring(offset, offset + count);
    });
    method(CDP, 'appendData', function appendData(data) {
      need(arguments, 1, 'CharacterData', 'appendData');
      replaceData(this, String(this.data).length, 0, String(data));
    });
    method(CDP, 'insertData', function insertData(offset, data) {
      need(arguments, 2, 'CharacterData', 'insertData');
      replaceData(this, u32(offset), 0, String(data));
    });
    method(CDP, 'deleteData', function deleteData(offset, count) {
      need(arguments, 2, 'CharacterData', 'deleteData');
      replaceData(this, u32(offset), u32(count), '');
    });
    method(CDP, 'replaceData', function (offset, count, data) {
      need(arguments, 3, 'CharacterData', 'replaceData');
      replaceData(this, u32(offset), u32(count), String(data));
    });
  }
  var TP = g.Text && g.Text.prototype;
  if (TP) {
    method(TP, 'splitText', function splitText(offset) {
      need(arguments, 1, 'Text', 'splitText');
      var res = splitTextNative(this, u32(offset));
      if (typeof res === 'string') throw DOMEx('The offset ' + u32(offset) + ' is larger than the Text node\'s length.', res);
      return res;
    });
    accessor(TP, 'wholeText', function () {
      var first = this;
      while (first.previousSibling && isText(first.previousSibling)) first = first.previousSibling;
      var s = '';
      for (var n = first; n && isText(n); n = n.nextSibling) s += n.data;
      return s;
    });
  }
  if (g.Node && g.Node.prototype) {
    method(g.Node.prototype, 'normalize', function normalize() { normalizeNative(this); });
  }

  // ---- Node comparison and namespace lookup (DOM §4.4) -------------------------------------
  var XML_NS = 'http://www.w3.org/XML/1998/namespace', XMLNS_NS = 'http://www.w3.org/2000/xmlns/';
  var fakeIds = typeof WeakMap === 'function' ? new WeakMap() : null, nextFakeId = 1;
  function fakeId(n) {
    if (!fakeIds) return 0;
    var id = fakeIds.get(n);
    if (id === undefined) { id = nextFakeId++; fakeIds.set(n, id); }
    return id;
  }
  // The document's doctype is a script object, not a tree node: it is the document's first
  // child, so it sits after the document and before everything else in the document's tree.
  function isDocDoctype(n) { return isDoctype(n) && n.__nodeId === undefined && doc && doc.doctype === n; }
  function disconnected(n1, n2) {
    // Consistent and antisymmetric: script-only nodes order before tree nodes, then by id.
    var t1 = n1 && n1.__nodeId !== undefined || n1 === doc, t2 = n2 && n2.__nodeId !== undefined || n2 === doc;
    var before = t1 === t2 ? (t1 ? n1.__nodeId < n2.__nodeId : fakeId(n1) < fakeId(n2)) : !t1;
    return 1 | 32 | (before ? 2 : 4);
  }
  function comparePosition(n2, n1) {
    // Where `n1` (other) sits relative to `n2` (reference), both element-or-node, no attrs.
    if (isDocDoctype(n1) || isDocDoctype(n2)) {
      var dt = isDocDoctype(n1) ? n1 : n2, rest = dt === n1 ? n2 : n1;
      if (dt === rest) return 0;
      if (isDocDoctype(rest) || treeRoot(rest) !== doc) return disconnected(n1, n2);
      if (rest === doc) return dt === n1 ? 16 | 4 : 8 | 2;
      return dt === n1 ? 2 : 4;
    }
    var r = typeof g.__nirvanaComparePosition === 'function' ? g.__nirvanaComparePosition(n2, n1) : null;
    return r === null ? disconnected(n1, n2) : r;
  }
  if (g.Node && g.Node.prototype) {
    var NPx = g.Node.prototype;
    function needNodeOrAttr(n, name) {
      if (isNode(n) || n && typeof n === 'object' && typeof n.nodeType === 'number') return;
      throw new TypeError("Failed to execute '" + name + "' on 'Node': parameter 1 is not of type 'Node'.");
    }
    method(NPx, 'compareDocumentPosition', function compareDocumentPosition(other) {
      need(arguments, 1, 'Node', 'compareDocumentPosition'); needNodeOrAttr(other, 'compareDocumentPosition');
      if (other === this) return 0;
      var node1 = other, node2 = this, attr1 = null, attr2 = null;
      if (node1.nodeType === 2) { attr1 = node1; node1 = attr1.ownerElement || null; }
      if (node2.nodeType === 2) {
        attr2 = node2; node2 = attr2.ownerElement || null;
        if (attr1 && node1 && node2 === node1) {
          if (attr1.name === attr2.name && attr1.namespaceURI === attr2.namespaceURI) return 0;
          var names = node2.getAttributeNames ? node2.getAttributeNames() : [];
          for (var i = 0; i < names.length; i++) {
            if (names[i] === attr1.name) return 32 | 2;
            if (names[i] === attr2.name) return 32 | 4;
          }
        }
      }
      if (!node1 || !node2) return disconnected(attr1 || node1, attr2 || node2);
      if (node1 === node2) {
        if (attr2 && !attr1) return 8 | 2;
        if (attr1 && !attr2) return 16 | 4;
        return 0;
      }
      var r = comparePosition(node2, node1);
      if (r & 1) return r;
      if (r & 8 && attr1) return 2;
      if (r & 16 && attr2) return 4;
      return r;
    });

    function sameNode(a, b) {
      if (a === b) return true;
      if (!b || typeof b !== 'object' || a.nodeType !== b.nodeType) return false;
      switch (a.nodeType) {
        case 10:
          if (a.name !== b.name || a.publicId !== b.publicId || a.systemId !== b.systemId) return false;
          break;
        case 1: {
          if (a.namespaceURI !== b.namespaceURI || a.prefix !== b.prefix || a.localName !== b.localName) return false;
          var an = a.getAttributeNames(), bn = b.getAttributeNames();
          if (an.length !== bn.length) return false;
          for (var i = 0; i < an.length; i++) {
            if (!b.hasAttribute(an[i]) || b.getAttribute(an[i]) !== a.getAttribute(an[i])) return false;
          }
          break;
        }
        case 2:
          if (a.namespaceURI !== b.namespaceURI || a.localName !== b.localName || a.value !== b.value) return false;
          return true;
        case 7:
          if (a.target !== b.target || a.data !== b.data) return false;
          break;
        case 3: case 4: case 8:
          if (a.data !== b.data) return false;
          break;
      }
      var ac = a.childNodes, bc = b.childNodes;
      var al = ac ? ac.length : 0, bl = bc ? bc.length : 0;
      if (al !== bl) return false;
      for (var j = 0; j < al; j++) if (!sameNode(ac[j], bc[j])) return false;
      return true;
    }
    method(NPx, 'isEqualNode', function isEqualNode(other) {
      need(arguments, 1, 'Node', 'isEqualNode');
      if (other === null || other === undefined) return false;
      needNodeOrAttr(other, 'isEqualNode');
      return sameNode(this, other);
    });
    method(NPx, 'isSameNode', function isSameNode(other) {
      need(arguments, 1, 'Node', 'isSameNode');
      return this === other;
    });

    // "Locate a namespace" / "locate a namespace prefix" (DOM §4.4).
    function elementOf(n) {
      if (!n) return null;
      switch (n.nodeType) {
        case 1: return n;
        case 9: return n.documentElement || null;
        case 10: case 11: return null;
        case 2: return n.ownerElement || null;
        default: { var p = n.parentNode; return p && p.nodeType === 1 ? p : null; }
      }
    }
    function locateNamespace(n, prefix) {
      if (n && n.nodeType !== 1) { var e0 = elementOf(n); return e0 ? locateNamespace(e0, prefix) : null; }
      for (var el = n, guard = 0; el && guard < 100000; guard++) {
        if (prefix === 'xml') return XML_NS;
        if (prefix === 'xmlns') return XMLNS_NS;
        var ns = el.namespaceURI === undefined ? null : el.namespaceURI;
        if (ns !== null && (el.prefix === undefined ? null : el.prefix) === prefix) return ns;
        var attr = prefix === null ? 'xmlns' : 'xmlns:' + prefix;
        if (el.hasAttribute && el.hasAttribute(attr)) { var v = el.getAttribute(attr); return v === '' ? null : v; }
        var p = el.parentNode;
        el = p && p.nodeType === 1 ? p : null;
      }
      return null;
    }
    function locatePrefix(el, ns) {
      for (var guard = 0; el && guard < 100000; guard++) {
        if (el.namespaceURI === ns && el.prefix !== null && el.prefix !== undefined) return el.prefix;
        var names = el.getAttributeNames ? el.getAttributeNames() : [];
        for (var i = 0; i < names.length; i++) {
          if (names[i].indexOf('xmlns:') === 0 && el.getAttribute(names[i]) === ns) return names[i].slice(6);
        }
        var p = el.parentNode;
        el = p && p.nodeType === 1 ? p : null;
      }
      return null;
    }
    method(NPx, 'lookupNamespaceURI', function lookupNamespaceURI(prefix) {
      prefix = prefix === null || prefix === undefined || prefix === '' ? null : String(prefix);
      return locateNamespace(this, prefix);
    });
    method(NPx, 'lookupPrefix', function lookupPrefix(namespace) {
      namespace = namespace === null || namespace === undefined || namespace === '' ? null : String(namespace);
      if (namespace === null) return null;
      return locatePrefix(elementOf(this), namespace);
    });
    method(NPx, 'isDefaultNamespace', function isDefaultNamespace(namespace) {
      namespace = namespace === null || namespace === undefined || namespace === '' ? null : String(namespace);
      return locateNamespace(this, null) === namespace;
    });
  }

  // ---- ProcessingInstruction and CDATASection (DOM §4.13, §4.11) --------------------------
  // XML's Name production, as browsers check it for processing instruction targets.
  var nameStart = 'A-Za-z_:\\u00C0-\\u00D6\\u00D8-\\u00F6\\u00F8-\\u02FF\\u0370-\\u037D\\u037F-\\u1FFF\\u200C-\\u200D\\u2070-\\u218F\\u2C00-\\u2FEF\\u3001-\\uD7FF\\uF900-\\uFDCF\\uFDF0-\\uFFFD';
  var nameRe = new RegExp('^[' + nameStart + '][' + nameStart + '\\-.0-9\\u00B7\\u0300-\\u036F\\u203F-\\u2040]*$');
  if (g.CharacterData && g.Text && typeof g.__nirvanaCreatePI === 'function') {
    var ProcessingInstruction = function ProcessingInstruction() { throw new TypeError('Illegal constructor'); };
    ProcessingInstruction.prototype = Object.create(g.CharacterData.prototype, { constructor: { value: ProcessingInstruction, writable: true, configurable: true } });
    Object.setPrototypeOf(ProcessingInstruction, g.CharacterData);
    accessor(ProcessingInstruction.prototype, 'target', function () { return g.__nirvanaPITarget(this); });
    g.ProcessingInstruction = ProcessingInstruction;
    var CDATASection = function CDATASection() { throw new TypeError('Illegal constructor'); };
    CDATASection.prototype = Object.create(g.Text.prototype, { constructor: { value: CDATASection, writable: true, configurable: true } });
    Object.setPrototypeOf(CDATASection, g.Text);
    g.CDATASection = CDATASection;
    var createPI = function createProcessingInstruction(target, data) {
      need(arguments, 2, 'Document', 'createProcessingInstruction');
      target = String(target); data = String(data);
      if (!nameRe.test(target)) throw DOMEx('The target provided (\'' + target + '\') is not a valid name.', 'InvalidCharacterError');
      if (data.indexOf('?>') >= 0) throw DOMEx('The data provided (\'' + data + '\') contains \'?>\'.', 'InvalidCharacterError');
      return g.__nirvanaCreatePI(target, data);
    };
    Object.defineProperty(g, '__nirvanaCreateCDataChecked', {
      value: function (data) {
        data = String(data);
        if (data.indexOf(']]>') >= 0) throw DOMEx('String cannot contain \']]>\' since that is the end delimiter of a CData section.', 'InvalidCharacterError');
        return g.__nirvanaCreateCData(data);
      }
    });
    if (g.Document) {
      method(g.Document.prototype, 'createProcessingInstruction', createPI);
      method(g.Document.prototype, 'createCDATASection', function createCDATASection(data) {
        need(arguments, 1, 'Document', 'createCDATASection');
        if (this === g.document || (this && this.contentType === 'text/html')) throw DOMEx('This operation is not supported for HTML documents.', 'NotSupportedError');
        return g.__nirvanaCreateCDataChecked(data);
      });
    }
    if (doc && !Object.prototype.hasOwnProperty.call(doc, 'createProcessingInstruction')) {
      method(doc, 'createProcessingInstruction', createPI);
    }
  }

  // ---- Selection (Selection API §4) ------------------------------------------------------
  function Selection() { throw new TypeError('Illegal constructor'); }
  var SP = Selection.prototype;
  g.Selection = Selection;
  function makeSelection() {
    var s = Object.create(SP);
    Object.defineProperty(s, '__state', { value: { range: null, dir: 'none' } });
    return s;
  }
  var selection = makeSelection();
  var changeQueued = false;
  function changed() {
    if (changeQueued || !doc) return;
    changeQueued = true;
    setTimeout(function () {
      changeQueued = false;
      try { doc.dispatchEvent(new g.Event('selectionchange')); } catch (e) {}
    }, 0);
  }
  function st(s) {
    if (!s || !s.__state) throw new TypeError('Illegal invocation');
    return s.__state;
  }
  var setSelectionNative = typeof g.__nirvanaSetSelection === 'function' ? g.__nirvanaSetSelection : function () {};
  function setRange(s, r, dir) {
    var state = st(s);
    state.range = r; state.dir = r ? dir : 'none';
    setSelectionNative(r ? r.__rid : null);
    changed();
  }
  function anchorFocus(s) {
    var state = st(s);
    if (!state.range) return null;
    var p = pts(state.range);
    return state.dir === 'backward' ? [p[2], p[3], p[0], p[1]] : [p[0], p[1], p[2], p[3]];
  }
  accessor(SP, 'anchorNode', function () { var a = anchorFocus(this); return a ? a[0] : null; });
  accessor(SP, 'anchorOffset', function () { var a = anchorFocus(this); return a ? a[1] : 0; });
  accessor(SP, 'focusNode', function () { var a = anchorFocus(this); return a ? a[2] : null; });
  accessor(SP, 'focusOffset', function () { var a = anchorFocus(this); return a ? a[3] : 0; });
  accessor(SP, 'isCollapsed', function () { var r = st(this).range; return !r || r.collapsed; });
  accessor(SP, 'rangeCount', function () { return st(this).range ? 1 : 0; });
  accessor(SP, 'type', function () { var r = st(this).range; return !r ? 'None' : r.collapsed ? 'Caret' : 'Range'; });
  accessor(SP, 'direction', function () {
    var state = st(this);
    if (!state.range || state.range.collapsed) return 'none';
    return state.dir === 'backward' ? 'backward' : state.dir === 'forward' ? 'forward' : 'none';
  });
  method(SP, 'getRangeAt', function getRangeAt(index) {
    need(arguments, 1, 'Selection', 'getRangeAt');
    var r = st(this).range;
    if (!r || u32(index) !== 0) throw DOMEx('The index provided (' + u32(index) + ') is greater than or equal to the maximum bound (' + (r ? 1 : 0) + ').', 'IndexSizeError');
    return r;
  });
  method(SP, 'addRange', function addRange(range) {
    need(arguments, 1, 'Selection', 'addRange');
    if (!range || range.__rid === undefined) throw new TypeError("Failed to execute 'addRange' on 'Selection': parameter 1 is not of type 'Range'.");
    if (rangeRoot(range) !== doc || st(this).range) return;
    setRange(this, range, 'forward');
  });
  method(SP, 'removeRange', function removeRange(range) {
    need(arguments, 1, 'Selection', 'removeRange');
    if (!range || range.__rid === undefined) throw new TypeError("Failed to execute 'removeRange' on 'Selection': parameter 1 is not of type 'Range'.");
    if (st(this).range !== range) throw DOMEx('The given range isn\'t in document.', 'NotFoundError');
    setRange(this, null);
  });
  method(SP, 'removeAllRanges', function removeAllRanges() { if (st(this).range) setRange(this, null); });
  method(SP, 'empty', function empty() { if (st(this).range) setRange(this, null); });
  function collapseTo(s, node, offset) {
    if (node === null) { if (st(s).range) setRange(s, null); return; }
    checkPoint(node, offset);
    if (rootOf(node) !== doc) return;
    var r = new Range();
    setPts(r, node, offset, node, offset);
    setRange(s, r, 'none');
  }
  method(SP, 'collapse', function collapse(node, offset) {
    need(arguments, 1, 'Selection', 'collapse');
    if (node !== null) needNode(node, 'Selection', 'collapse', 1);
    collapseTo(this, node, u32(offset));
  });
  method(SP, 'setPosition', function setPosition(node, offset) {
    need(arguments, 1, 'Selection', 'setPosition');
    if (node !== null) needNode(node, 'Selection', 'setPosition', 1);
    collapseTo(this, node, u32(offset));
  });
  method(SP, 'collapseToStart', function collapseToStart() {
    var r = st(this).range;
    if (!r) throw DOMEx('there is no selection.', 'InvalidStateError');
    var p = pts(r), n = new Range();
    setPts(n, p[0], p[1], p[0], p[1]);
    setRange(this, n, 'none');
  });
  method(SP, 'collapseToEnd', function collapseToEnd() {
    var r = st(this).range;
    if (!r) throw DOMEx('there is no selection.', 'InvalidStateError');
    var p = pts(r), n = new Range();
    setPts(n, p[2], p[3], p[2], p[3]);
    setRange(this, n, 'none');
  });
  method(SP, 'extend', function extend(node, offset) {
    need(arguments, 1, 'Selection', 'extend'); needNode(node, 'Selection', 'extend', 1);
    offset = u32(offset);
    if (rootOf(node) !== doc) return;
    var state = st(this);
    if (!state.range) throw DOMEx('This Selection object doesn\'t have any Ranges.', 'InvalidStateError');
    checkPoint(node, offset);
    var a = anchorFocus(this), r = new Range();
    if (rangeRoot(state.range) !== rootOf(node)) {
      setPts(r, node, offset, node, offset);
      setRange(this, r, 'forward');
    } else if (cmp(a[0], a[1], node, offset) <= 0) {
      setPts(r, a[0], a[1], node, offset);
      setRange(this, r, 'forward');
    } else {
      setPts(r, node, offset, a[0], a[1]);
      setRange(this, r, 'backward');
    }
  });
  method(SP, 'setBaseAndExtent', function setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset) {
    need(arguments, 4, 'Selection', 'setBaseAndExtent');
    needNode(anchorNode, 'Selection', 'setBaseAndExtent', 1); needNode(focusNode, 'Selection', 'setBaseAndExtent', 3);
    anchorOffset = u32(anchorOffset); focusOffset = u32(focusOffset);
    checkPoint(anchorNode, anchorOffset); checkPoint(focusNode, focusOffset);
    if (rootOf(anchorNode) !== doc || rootOf(focusNode) !== doc) return;
    var r = new Range();
    if (cmp(anchorNode, anchorOffset, focusNode, focusOffset) <= 0) {
      setPts(r, anchorNode, anchorOffset, focusNode, focusOffset);
      setRange(this, r, 'forward');
    } else {
      setPts(r, focusNode, focusOffset, anchorNode, anchorOffset);
      setRange(this, r, 'backward');
    }
  });
  method(SP, 'selectAllChildren', function selectAllChildren(node) {
    need(arguments, 1, 'Selection', 'selectAllChildren'); needNode(node, 'Selection', 'selectAllChildren', 1);
    if (isDoctype(node)) throw DOMEx('The node provided is of type \'DocumentType\'.', 'InvalidNodeTypeError');
    if (rootOf(node) !== doc) return;
    var r = new Range();
    selectContents(r, node);
    setRange(this, r, 'forward');
  });
  method(SP, 'deleteFromDocument', function deleteFromDocument() {
    var r = st(this).range;
    if (r) r.deleteContents();
  });
  method(SP, 'containsNode', function containsNode(node, allowPartial) {
    need(arguments, 1, 'Selection', 'containsNode'); needNode(node, 'Selection', 'containsNode', 1);
    var r = st(this).range;
    if (!r || rootOf(node) !== doc) return false;
    var p = pts(r), len = lengthOf(node);
    if (allowPartial) return cmp(p[0], p[1], node, len) <= 0 && cmp(p[2], p[3], node, 0) >= 0;
    return cmp(p[0], p[1], node, 0) <= 0 && cmp(p[2], p[3], node, len) >= 0;
  });
  // Selection.modify(alter, direction, granularity) (Selection API, non-standard but in
  // every engine): moves or extends the focus by a character, word, sentence, line or
  // paragraph, or to a line, paragraph or document boundary. It works on the text of the
  // editing host around the focus (else the body), with block elements as paragraphs
  // and the laid-out lines for line granularities.
  var BLOCK_TAGS = /^(P|DIV|LI|UL|OL|H[1-6]|BLOCKQUOTE|PRE|TABLE|TR|TD|TH|SECTION|ARTICLE|HEADER|FOOTER|NAV|ASIDE|MAIN|FIGURE|FIGCAPTION|DL|DT|DD|FORM|FIELDSET|ADDRESS|HR|BR|DETAILS|SUMMARY)$/;
  var SKIP_TAGS = /^(SCRIPT|STYLE|TEMPLATE|NOSCRIPT|HEAD|TITLE)$/;
  function scopeOf(node) {
    for (var n = node; n; n = n.parentNode) {
      if (n.nodeType === 1 && n.getAttribute) {
        var ce = n.getAttribute('contenteditable');
        if (ce !== null && ce.toLowerCase() !== 'false') {
          var top = n;
          for (var p = n.parentNode; p && p.nodeType === 1; p = p.parentNode) {
            var c = p.getAttribute('contenteditable');
            if (c !== null && c.toLowerCase() !== 'false') top = p;
          }
          return top;
        }
      }
    }
    return doc.body || doc.documentElement;
  }
  // The scope's text, flattened: segments map runs of it back to text nodes; block
  // boundaries add a '\n' that belongs to no node.
  function flatten(root) {
    var text = '', segs = [];
    function walk(n) {
      if (isText(n)) {
        segs.push({ node: n, at: text.length, len: n.data.length });
        text += n.data;
        return;
      }
      if (n.nodeType !== 1 && n.nodeType !== 11) return;
      if (SKIP_TAGS.test(n.nodeName)) return;
      var block = n !== root && BLOCK_TAGS.test(n.nodeName);
      if (block && text && text.charAt(text.length - 1) !== '\n') text += '\n';
      for (var c = n.firstChild; c; c = c.nextSibling) walk(c);
      if (block && text && text.charAt(text.length - 1) !== '\n') text += '\n';
    }
    walk(root);
    return { text: text, segs: segs };
  }
  function toFlat(f, node, offset) {
    for (var i = 0; i < f.segs.length; i++) if (f.segs[i].node === node) return f.segs[i].at + Math.min(offset, f.segs[i].len);
    // An element boundary: the first text at or after it.
    for (var j = 0; j < f.segs.length; j++) if (cmp(f.segs[j].node, 0, node, offset) >= 0) return f.segs[j].at;
    return f.text.length;
  }
  function fromFlat(f, idx, forward) {
    var best = null;
    for (var i = 0; i < f.segs.length; i++) {
      var sg = f.segs[i];
      if (idx >= sg.at && idx <= sg.at + sg.len) {
        // On a node boundary, moving forward lands at the start of the next node.
        if (idx === sg.at + sg.len && forward && f.segs[i + 1] && f.segs[i + 1].at === idx) continue;
        return [sg.node, idx - sg.at];
      }
      if (sg.at > idx) return best && !forward ? best : [sg.node, 0];
      best = [sg.node, sg.len];
    }
    return best;
  }
  // Letters (cased scripts, Indic, CJK, Hangul, with their marks), digits and '_'.
  function isWordChar(ch) {
    if (/[0-9_]/.test(ch) || ch.toLowerCase() !== ch.toUpperCase()) return true;
    var c = ch.charCodeAt(0);
    return (c >= 0x0900 && c <= 0x0DFF) || (c >= 0x3040 && c <= 0x9FFF) || (c >= 0xAC00 && c <= 0xD7AF) || (c >= 0x00C0 && c <= 0x024F);
  }
  function charStep(t, i, fwd) {
    if (fwd) {
      if (i >= t.length) return i;
      var c = t.charCodeAt(i);
      return i + (c >= 0xd800 && c < 0xdc00 && i + 1 < t.length ? 2 : 1);
    }
    if (i <= 0) return 0;
    var d = t.charCodeAt(i - 1);
    return i - (d >= 0xdc00 && d < 0xe000 && i >= 2 ? 2 : 1);
  }
  function wordStep(t, i, fwd) {
    if (fwd) {
      while (i < t.length && !isWordChar(t.charAt(i))) i++;
      while (i < t.length && isWordChar(t.charAt(i))) i++;
      return i;
    }
    while (i > 0 && !isWordChar(t.charAt(i - 1))) i--;
    while (i > 0 && isWordChar(t.charAt(i - 1))) i--;
    return i;
  }
  function sentenceStep(t, i, fwd) {
    if (fwd) {
      var m = /[.!?\n]+[\s]*/g; m.lastIndex = i;
      var r = m.exec(t);
      return r ? r.index + r[0].length : t.length;
    }
    var j = i;
    while (j > 0 && /\s/.test(t.charAt(j - 1))) j--;
    if (j > 0 && /[.!?\n]/.test(t.charAt(j - 1))) j--;
    while (j > 0 && !/[.!?\n]/.test(t.charAt(j - 1))) j--;
    while (j < i && /\s/.test(t.charAt(j))) j++;
    return j;
  }
  function paragraphStep(t, i, fwd, boundary) {
    if (fwd) {
      var e = t.indexOf('\n', i);
      if (e < 0) return t.length;
      if (boundary) return e;
      return e + 1;
    }
    var b = t.lastIndexOf('\n', i - 1);
    if (!boundary && b === i - 1) b = t.lastIndexOf('\n', i - 2);
    return b < 0 ? 0 : b + 1;
  }
  // The laid-out line of the character at `i`, as its top edge (null without layout).
  function lineTop(f, i) {
    if (typeof g.__nirvanaTextRects !== 'function' || i >= f.text.length) return null;
    var p = fromFlat(f, i, true);
    if (!p || !isText(p[0]) || p[1] >= p[0].data.length) return null;
    var r = g.__nirvanaTextRects(p[0], p[1], p[1] + 1);
    return r && r.length >= 4 ? Math.round(r[1]) : null;
  }
  function lineBoundaryStep(f, i, fwd) {
    var t = f.text, top = lineTop(f, fwd ? i : Math.max(0, i - 1));
    if (top === null) return paragraphStep(t, i, fwd, true);
    var j = i;
    if (fwd) {
      while (j < t.length && t.charAt(j) !== '\n') {
        var tp = lineTop(f, j);
        if (tp !== null && tp !== top) break;
        j++;
      }
      // Stop before the space that wraps the line.
      while (j > i && /\s/.test(t.charAt(j - 1)) && j < t.length && t.charAt(j) !== '\n') j--;
      return j;
    }
    while (j > 0 && t.charAt(j - 1) !== '\n') {
      var tq = lineTop(f, j - 1);
      if (tq !== null && tq !== top) break;
      j--;
    }
    return j;
  }
  function lineStep(f, i, fwd) {
    var t = f.text;
    var edge = lineBoundaryStep(f, i, fwd);
    if (fwd) {
      var next = edge;
      while (next < t.length && /\s/.test(t.charAt(next))) next++;
      if (next >= t.length) return t.length;
      // Keep the column on the next line where it is shorter.
      var col = i - lineBoundaryStep(f, i, false);
      var end = lineBoundaryStep(f, next, true);
      return Math.min(next + col, end);
    }
    var start = edge;
    if (start <= 0) return 0;
    var prevEnd = start - 1;
    while (prevEnd > 0 && /\s/.test(t.charAt(prevEnd - 1)) && t.charAt(prevEnd - 1) !== '\n') prevEnd--;
    var prevStart = lineBoundaryStep(f, prevEnd, false);
    return Math.min(prevStart + (i - start), prevEnd);
  }
  method(SP, 'modify', function modify(alter, direction, granularity) {
    alter = String(alter).toLowerCase(); direction = String(direction).toLowerCase();
    granularity = String(granularity).toLowerCase();
    if (alter !== 'move' && alter !== 'extend') return;
    var fwd = direction === 'forward' || direction === 'right';
    if (!fwd && direction !== 'backward' && direction !== 'left') return;
    var a = anchorFocus(this);
    if (!a) return;
    var f = flatten(scopeOf(a[2]));
    if (!f.segs.length) return;
    var i = toFlat(f, a[2], a[3]), t = f.text, j;
    // Moving a non-empty selection by a character collapses it to the side moved towards.
    if (alter === 'move' && granularity === 'character' && !this.isCollapsed) {
      var r = st(this).range, p = pts(r);
      if (fwd) this.collapse(p[2], p[3]); else this.collapse(p[0], p[1]);
      return;
    }
    switch (granularity) {
      case 'character': j = charStep(t, i, fwd); break;
      case 'word': j = wordStep(t, i, fwd); break;
      case 'sentence': j = sentenceStep(t, i, fwd); break;
      case 'sentenceboundary': j = fwd ? sentenceStep(t, i, true) : sentenceStep(t, i, false); break;
      case 'line': j = lineStep(f, i, fwd); break;
      case 'lineboundary': j = lineBoundaryStep(f, i, fwd); break;
      case 'paragraph': j = paragraphStep(t, i, fwd, false); break;
      case 'paragraphboundary': j = paragraphStep(t, i, fwd, true); break;
      case 'documentboundary': j = fwd ? t.length : 0; break;
      default: return;
    }
    var to = fromFlat(f, j, fwd);
    if (!to) return;
    if (alter === 'move') this.collapse(to[0], to[1]); else this.extend(to[0], to[1]);
  });
  method(SP, 'getComposedRanges', function getComposedRanges() {
    var r = st(this).range;
    if (!r) return [];
    var p = pts(r);
    return [new StaticRange({ startContainer: p[0], startOffset: p[1], endContainer: p[2], endOffset: p[3] })];
  });
  method(SP, 'toString', function toString() { var r = st(this).range; return r ? r.toString() : ''; });

  // The user's own selection (a long press on text, the selection handles, Select all)
  // is made through this same Selection, so the page sees selectionchange and
  // getSelection() as in other browsers.
  g.__nirvanaUserSelect = function (a, b) {
    var o = g.__nirvanaSelOffsets || [0, 0];
    try { selection.setBaseAndExtent(a, o[0], b, o[1]); } catch (e) { return false; }
    return true;
  };
  g.__nirvanaUserSelectAll = function () {
    var body = doc && (doc.body || doc.documentElement);
    if (body) selection.selectAllChildren(body);
  };
  g.__nirvanaUserClearSelection = function () { selection.removeAllRanges(); };
  Object.defineProperty(g, 'getSelection', { value: function getSelection() { return selection; }, writable: true, configurable: true });
  if (doc) method(doc, 'getSelection', function getSelection() { return selection; });
})();
