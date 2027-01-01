// DOM APIs built in JS on top of the native element bindings.
//
// Every node wrapper's prototype is one of the constructor prototypes set up here
// (HTMLElement.prototype -> Element.prototype -> Node.prototype -> EventTarget.prototype),
// so `el instanceof HTMLElement` works and polyfills added by pages reach every node.
// Natives used: __nirvanaTakeListeners(target, type, capture), __nirvanaAttrNames(el).
(function () {
  var g = globalThis;
  var doc = g.document;
  var takeListeners = g.__nirvanaTakeListeners;
  var attrNames = g.__nirvanaAttrNames;

  function def(proto, name, value) {
    if (Object.prototype.hasOwnProperty.call(proto, name)) return;
    Object.defineProperty(proto, name, { value: value, writable: true, configurable: true, enumerable: false });
  }
  function getter(proto, name, get, set) {
    if (Object.prototype.hasOwnProperty.call(proto, name)) return;
    // Read-only properties still get a quiet setter so strict-mode code that assigns them
    // (as some libraries do defensively) doesn't throw where Chrome would accept it.
    Object.defineProperty(proto, name, { get: get, set: set || function () {}, configurable: true, enumerable: true });
  }
  function ctor(name, parent) {
    var existing = g[name];
    var F = typeof existing === 'function' ? existing : function () {};
    try { Object.defineProperty(F, 'name', { value: name }); } catch (e) {}
    if (parent) {
      F.prototype = Object.create(parent.prototype, { constructor: { value: F, writable: true, configurable: true } });
      try { Object.setPrototypeOf(F, parent); } catch (e) {}
    } else if (!F.prototype) {
      F.prototype = {};
    }
    g[name] = F;
    return F;
  }

  // ---- Events -------------------------------------------------------------------------
  class Event {
    constructor(type, init) {
      init = init || {};
      this.type = String(type);
      this.bubbles = !!init.bubbles;
      this.cancelable = !!init.cancelable;
      this.composed = !!init.composed;
      this.defaultPrevented = false;
      this.isTrusted = false;
      this.eventPhase = 0;
      this.target = null;
      this.currentTarget = null;
      this.timeStamp = (g.performance && performance.now) ? performance.now() : Date.now();
      this._stop = false;
      this._stopNow = false;
    }
    preventDefault() { if (this.cancelable) this.defaultPrevented = true; }
    stopPropagation() { this._stop = true; }
    stopImmediatePropagation() { this._stop = true; this._stopNow = true; }
    composedPath() { return this._path ? this._path.slice() : []; }
    initEvent(type, bubbles, cancelable) { this.type = String(type); this.bubbles = !!bubbles; this.cancelable = !!cancelable; }
    get returnValue() { return !this.defaultPrevented; }
    get srcElement() { return this.target; }
    get cancelBubble() { return this._stop; }
    set cancelBubble(v) { if (v) this._stop = true; }
  }
  Event.NONE = 0; Event.CAPTURING_PHASE = 1; Event.AT_TARGET = 2; Event.BUBBLING_PHASE = 3;
  g.Event = Event;
  function ev(name, parent, fields) {
    var C = class extends parent {
      constructor(type, init) {
        super(type, init);
        init = init || {};
        for (var k in fields) this[k] = init[k] !== undefined ? init[k] : fields[k];
        // Legacy `which` (UI Events §B): the key or character code when not given.
        if ('which' in fields && 'keyCode' in fields && init.which === undefined) this.which = this.keyCode || this.charCode || 0;
      }
    };
    Object.defineProperty(C, 'name', { value: name });
    g[name] = C;
    return C;
  }
  var UIEvent = ev('UIEvent', Event, { detail: 0, view: null });
  ev('CustomEvent', Event, { detail: null });
  g.CustomEvent.prototype.initCustomEvent = function (t, b, c, d) { this.initEvent(t, b, c); this.detail = d; };
  var MouseEvent = ev('MouseEvent', UIEvent, { button: 0, buttons: 0, clientX: 0, clientY: 0, pageX: 0, pageY: 0, screenX: 0, screenY: 0, offsetX: 0, offsetY: 0, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false, relatedTarget: null });
  ev('PointerEvent', MouseEvent, { pointerId: 1, pointerType: 'touch', isPrimary: true, width: 1, height: 1, pressure: 0 });
  ev('WheelEvent', MouseEvent, { deltaX: 0, deltaY: 0, deltaZ: 0, deltaMode: 0 });
  ev('KeyboardEvent', UIEvent, { key: '', code: '', keyCode: 0, charCode: 0, which: 0, location: 0, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false, repeat: false, isComposing: false });
  ev('FocusEvent', UIEvent, { relatedTarget: null });
  ev('InputEvent', UIEvent, { data: null, inputType: '', isComposing: false });
  ev('CompositionEvent', UIEvent, { data: '', locale: '' });
  ev('TouchEvent', UIEvent, { touches: [], targetTouches: [], changedTouches: [] });
  ev('ErrorEvent', Event, { message: '', filename: '', lineno: 0, colno: 0, error: null });
  ev('PopStateEvent', Event, { state: null });
  ev('HashChangeEvent', Event, { oldURL: '', newURL: '' });
  ev('MessageEvent', Event, { data: null, origin: '', lastEventId: '', source: null, ports: [] });
  ev('ProgressEvent', Event, { lengthComputable: false, loaded: 0, total: 0 });
  ev('AnimationEvent', Event, { animationName: '', elapsedTime: 0, pseudoElement: '' });
  ev('TransitionEvent', Event, { propertyName: '', elapsedTime: 0, pseudoElement: '' });
  ev('StorageEvent', Event, { key: null, oldValue: null, newValue: null, url: '', storageArea: null });
  ev('SubmitEvent', Event, { submitter: null });
  ev('PageTransitionEvent', Event, { persisted: false });
  // Legacy `which` on mouse events is the button plus one (UI Events §B.2).
  Object.defineProperty(MouseEvent.prototype, 'which', { get: function () { return (this.button | 0) + 1; }, configurable: true });
  function getModifierState(key) {
    switch (String(key)) {
      case 'Alt': return !!this.altKey;
      case 'Control': return !!this.ctrlKey;
      case 'Meta': return !!this.metaKey;
      case 'Shift': return !!this.shiftKey;
      default: return false;
    }
  }
  MouseEvent.prototype.getModifierState = getModifierState;
  g.KeyboardEvent.prototype.getModifierState = getModifierState;
  // Events the engine itself delivers (taps, keys, focus) are built natively as plain
  // objects; this gives each the interface its type has, so `e instanceof MouseEvent`,
  // `e.composedPath()` and the prototype's getters work as in browsers (Turbo, GitHub's
  // link handling, ignores clicks that are not a MouseEvent).
  function nativeEventClass(type) {
    if (type.lastIndexOf('pointer', 0) === 0 || type === 'gotpointercapture' || type === 'lostpointercapture') return g.PointerEvent;
    if (type === 'click' || type === 'dblclick' || type === 'auxclick' || type === 'contextmenu' || type.lastIndexOf('mouse', 0) === 0) return g.PointerEvent && (type === 'click' || type === 'auxclick' || type === 'contextmenu') ? g.PointerEvent : MouseEvent;
    if (type === 'wheel') return g.WheelEvent;
    if (type.lastIndexOf('touch', 0) === 0) return g.TouchEvent;
    if (type.lastIndexOf('key', 0) === 0) return g.KeyboardEvent;
    if (type === 'focus' || type === 'blur' || type === 'focusin' || type === 'focusout') return g.FocusEvent;
    if (type === 'input' || type === 'beforeinput') return g.InputEvent;
    if (type.lastIndexOf('composition', 0) === 0) return g.CompositionEvent;
    if (type === 'submit') return g.SubmitEvent;
    if (type.lastIndexOf('transition', 0) === 0) return g.TransitionEvent;
    if (type.lastIndexOf('animation', 0) === 0) return g.AnimationEvent;
    return Event;
  }
  g.__nirvanaAdoptEvent = function (e, type) {
    var C = nativeEventClass(String(type)) || Event;
    try { Object.setPrototypeOf(e, C.prototype); } catch (_) {}
    if (C !== Event && C.prototype instanceof UIEvent) {
      if (!('view' in e)) e.view = g;
      if (!('detail' in e)) e.detail = 0;
    }
    if (!('_stop' in e)) { e._stop = false; e._stopNow = false; }
    var t = e.target, path = [];
    while (t) {
      path.push(t);
      if (t === doc || t.nodeType === 9) { path.push(g); break; }
      var p = t.parentNode;
      if (!p && t.nodeType === 11 && t.host) p = t.host;
      t = p;
    }
    if (path.length) e._path = path;
  };

  function callListener(cb, target, event) {
    try {
      if (typeof cb === 'function') cb.call(target, event);
      else if (cb && typeof cb.handleEvent === 'function') cb.handleEvent(event);
    } catch (e) {
      if (g.console) console.error(e && e.stack ? e.stack : String(e));
    }
  }
  // A shadow root is not a node of the native tree, so it keeps its listeners here: the
  // same capture / at-target / bubble split and `once` rule as the native lists.
  function shadowListeners(sr, type, capture) {
    var all = sr.__srl && sr.__srl[type];
    if (!all || !all.length) return [];
    var out = [];
    for (var i = 0; i < all.length; i++) {
      var l = all[i];
      if (capture === true && !l.capture) continue;
      if (capture === false && l.capture) continue;
      out.push(l.fn);
      if (l.once) { all.splice(i, 1); i--; }
    }
    return out;
  }
  function fire(target, event, phase, capture, retarget) {
    if (event._stopNow) return;
    if (retarget !== undefined) { try { event.target = retarget; } catch (e) {} }
    event.currentTarget = target;
    event.eventPhase = phase;
    var list = (target && target.__srl !== undefined ? shadowListeners(target, event.type, capture) : takeListeners(target, event.type, capture)) || [];
    for (var i = 0; i < list.length; i++) {
      callListener(list[i], target, event);
      if (event._stopNow) break;
    }
    if (capture !== true && !event._stopNow) {
      var h = target['on' + event.type];
      if (typeof h === 'function') {
        try {
          var r = h.call(target, event);
          if (r === false) event.preventDefault();
        } catch (e) { if (g.console) console.error(String(e)); }
      }
    }
  }
  // Outside a dispatch `window.event` reads as undefined (it exists, as in browsers).
  if (!('event' in g)) g.event = undefined;
  function dispatch(target, event) {
    if (!event || typeof event.type !== 'string') throw new TypeError('dispatchEvent: parameter 1 is not of type Event');
    if (!('_stop' in event)) { event._stop = false; event._stopNow = false; }
    try { event.target = target; } catch (e) {}
    var path = [], shadow = false;
    if (target === g) path = [g];
    else if (target === doc) path = [doc, g];
    else {
      // The event path (DOM §4.9 "get the parent"): a node assigned to a slot goes on to
      // its slot, a shadow root to its host, and a non-composed event that started in a
      // shadow tree stops at that tree's root.
      var n = target, rootOfTarget = null;
      while (n) {
        if (n === doc || n.nodeType === 9) { path.push(doc); break; }
        path.push(n);
        if (n.nodeType === 11 && n.host && n.__srl !== undefined) {
          shadow = true;
          if (!event.composed) {
            if (rootOfTarget === null) rootOfTarget = rootOf(target);
            if (rootOfTarget === n) break;
          }
          n = n.host;
          continue;
        }
        var p = n.parentNode;
        if (p && p.__shadowRootObj && n.__inShadow !== p.__shadowRootObj) {
          var slot = slotFor(n, p.__shadowRootObj);
          if (slot) { shadow = true; p = slot; }
        }
        n = p;
      }
      if (path[path.length - 1] === doc) path.push(g);
    }
    event._path = path;
    // Inside a shadow tree each listener sees the target retargeted to the node in its own
    // tree (DOM §4.9 "retarget"): a listener on the host sees the host.
    var targets = null;
    if (shadow) {
      targets = new Array(path.length);
      for (var t = 0; t < path.length; t++) targets[t] = retargetFor(target, path[t]);
    }
    // `window.event` is the event being dispatched, and what it was before afterwards.
    var prevWindowEvent = g.event;
    g.event = event;
    try {
      for (var i = path.length - 1; i > 0 && !event._stop; i--) fire(path[i], event, targets && targets[i] === path[i] ? 2 : 1, true, targets ? targets[i] : undefined);
      if (!event._stop) fire(path[0], event, 2, undefined, targets ? targets[0] : undefined);
      if (event.bubbles) {
        for (var j = 1; j < path.length && !event._stop; j++) {
          // A shadow host is where the event is "at target" for its own listeners.
          var atHost = targets && targets[j] === path[j];
          fire(path[j], event, atHost ? 2 : 3, false, targets ? targets[j] : undefined);
        }
      } else if (targets) {
        // A non-bubbling event still reaches the hosts it was retargeted to (DOM §2.9).
        for (var k = 1; k < path.length && !event._stop; k++) if (targets[k] === path[k]) fire(path[k], event, 2, false, targets[k]);
      }
    } finally {
      g.event = prevWindowEvent;
    }
    // A target inside a shadow tree is not handed out after the dispatch.
    if (shadow && targets[targets.length - 1] !== target) { try { event.target = targets[targets.length - 1]; } catch (e) {} }
    event.eventPhase = 0;
    event.currentTarget = null;
    return !event.defaultPrevented;
  }
  function rootOf(n) { while (n.parentNode) n = n.parentNode; return n; }
  // Whether `a` is a shadow-including inclusive ancestor of `b`.
  function shadowIncludingContains(a, b) {
    while (b) {
      if (b === a) return true;
      var p = b.parentNode;
      if (!p && b.nodeType === 11 && b.host) p = b.host;
      b = p;
    }
    return false;
  }
  function retargetFor(a, b) {
    if (b === g) b = doc;
    for (;;) {
      var r = rootOf(a);
      if (!(r.nodeType === 11 && r.host) || shadowIncludingContains(r, b)) return a;
      a = r.host;
    }
  }
  function findSlot(node, name) {
    if (!node || node.nodeType !== 1) return null;
    if (node.tagName === 'SLOT' && (node.getAttribute('name') || '') === name) return node;
    var kids = node.childNodes || [];
    for (var i = 0; i < kids.length; i++) { var hit = findSlot(kids[i], name); if (hit) return hit; }
    return null;
  }
  // The slot a light child of a shadow host is assigned to, in either shadow-root mode.
  function slotFor(n, sr) {
    var name = n.nodeType === 1 ? (n.getAttribute('slot') || '') : (n.nodeType === 3 ? '' : null);
    if (name === null) return null;
    var top = sr.childNodes || [];
    for (var i = 0; i < top.length; i++) { var hit = findSlot(top[i], name); if (hit) return hit; }
    return null;
  }
  g.__nirvanaDispatchPath = dispatch;

  // ---- Constructor hierarchy ------------------------------------------------------------
  var EventTarget = ctor('EventTarget');
  var Node = ctor('Node', EventTarget);
  var CharacterData = ctor('CharacterData', Node);
  var Text = (function () {
    function Text(data) {
      if (doc) return doc.createTextNode(data === undefined ? '' : String(data));
    }
    Text.prototype = Object.create(CharacterData.prototype, { constructor: { value: Text, writable: true, configurable: true } });
    try { Object.setPrototypeOf(Text, CharacterData); } catch (e) {}
    g.Text = Text;
    return Text;
  })();
  ctor('CDATASection', Text);
  var Comment = (function () {
    function Comment(data) {
      if (doc) return doc.createComment(data === undefined ? '' : String(data));
    }
    Comment.prototype = Object.create(CharacterData.prototype, { constructor: { value: Comment, writable: true, configurable: true } });
    try { Object.setPrototypeOf(Comment, CharacterData); } catch (e) {}
    g.Comment = Comment;
    return Comment;
  })();
  ctor('ProcessingInstruction', CharacterData);
  var DocumentType = ctor('DocumentType', Node);
  DocumentType.prototype.nodeType = 10;
  getter(DocumentType.prototype, 'nodeName', function () { return this.name || ''; });
  getter(DocumentType.prototype, 'name', function () { return this._name || ''; });
  getter(DocumentType.prototype, 'publicId', function () { return this._publicId || ''; });
  getter(DocumentType.prototype, 'systemId', function () { return this._systemId || ''; });
  def(DocumentType.prototype, 'remove', function () { if (this.parentNode && this.parentNode.removeChild) this.parentNode.removeChild(this); });
  function makeDocType(name, publicId, systemId) {
    var dt = Object.create(DocumentType.prototype);
    dt._name = String(name || '');
    dt._publicId = String(publicId || '');
    dt._systemId = String(systemId || '');
    dt.ownerDocument = doc || null;
    dt.nodeValue = null;
    dt.textContent = null;
    return dt;
  }
  var Document = ctor('Document', Node);
  ctor('HTMLDocument', Document);
  ctor('XMLDocument', Document);
  var DocumentFragment = (function () {
    function DocumentFragment() {
      if (doc) return doc.createDocumentFragment();
    }
    DocumentFragment.prototype = Object.create(Node.prototype, { constructor: { value: DocumentFragment, writable: true, configurable: true } });
    try { Object.setPrototypeOf(DocumentFragment, Node); } catch (e) {}
    g.DocumentFragment = DocumentFragment;
    return DocumentFragment;
  })();
  ctor('ShadowRoot', DocumentFragment);
  var Element = ctor('Element', Node);
  var HTMLElement = (function () {
    function HTMLElement() {
      if (g.__nirvanaUpgradingEl) {
        var el = g.__nirvanaUpgradingEl;
        g.__nirvanaUpgradingEl = null;
        if (new.target && new.target.prototype) {
          try { Object.setPrototypeOf(el, new.target.prototype); } catch (_) {}
        }
        return el;
      }
      if (new.target && new.target !== HTMLElement) {
        var tag = new.target.__ceTag || 'div';
        var fallback;
        if (doc) {
          g.__nirvanaSkipUpgrade = true;
          try { fallback = doc.createElement(tag); } finally { g.__nirvanaSkipUpgrade = false; }
        } else {
          fallback = {};
        }
        try { Object.setPrototypeOf(fallback, new.target.prototype); } catch (_) {}
        return fallback;
      }
      return this;
    }
    HTMLElement.prototype = Object.create(Element.prototype, { constructor: { value: HTMLElement, writable: true, configurable: true } });
    try { Object.setPrototypeOf(HTMLElement, Element); } catch (_) {}
    g.HTMLElement = HTMLElement;
    return HTMLElement;
  })();
  ctor('SVGElement', Element);
  ctor('SVGGraphicsElement', g.SVGElement);
  ctor('SVGSVGElement', g.SVGGraphicsElement);
  ctor('MathMLElement', Element);
  var NODE_CONSTS = { ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4, PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9, DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11, DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2, DOCUMENT_POSITION_FOLLOWING: 4, DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16, DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC: 32, ENTITY_REFERENCE_NODE: 5, ENTITY_NODE: 6, NOTATION_NODE: 12 };
  Object.keys(NODE_CONSTS).forEach(function (k) { Node[k] = NODE_CONSTS[k]; Node.prototype[k] = NODE_CONSTS[k]; });

  var TAGS = {
    a: 'Anchor', area: 'Area', audio: 'Audio', base: 'Base', body: 'Body', br: 'BR', button: 'Button',
    canvas: 'Canvas', data: 'Data', datalist: 'DataList', del: 'Mod', details: 'Details', dialog: 'Dialog', div: 'Div',
    dl: 'DList', embed: 'Embed', fieldset: 'FieldSet', form: 'Form', h1: 'Heading', h2: 'Heading',
    h3: 'Heading', h4: 'Heading', h5: 'Heading', h6: 'Heading', head: 'Head', hr: 'HR', html: 'Html',
    iframe: 'IFrame', img: 'Image', input: 'Input', ins: 'Mod', label: 'Label', legend: 'Legend', li: 'LI',
    link: 'Link', map: 'Map', menu: 'Menu', meta: 'Meta', meter: 'Meter', object: 'Object', ol: 'OList',
    optgroup: 'OptGroup', option: 'Option', output: 'Output', p: 'Paragraph', param: 'Param', picture: 'Picture',
    pre: 'Pre', progress: 'Progress', blockquote: 'Quote', q: 'Quote', script: 'Script', select: 'Select',
    slot: 'Slot', source: 'Source', span: 'Span', style: 'Style', table: 'Table', tbody: 'TableSection',
    thead: 'TableSection', tfoot: 'TableSection', td: 'TableCell', th: 'TableCell', tr: 'TableRow',
    template: 'Template', textarea: 'TextArea', time: 'Time', title: 'Title', track: 'Track', ul: 'UList',
    video: 'Video', caption: 'TableCaption', col: 'TableCol', colgroup: 'TableCol'
  };
  var HTMLMediaElement = ctor('HTMLMediaElement', HTMLElement);
  var tagProtos = Object.create(null);
  Object.keys(TAGS).forEach(function (tag) {
    var name = 'HTML' + TAGS[tag] + 'Element';
    var parent = (tag === 'audio' || tag === 'video') ? HTMLMediaElement : HTMLElement;
    var C = (g[name] && g[name].prototype && Object.getPrototypeOf(g[name].prototype) === parent.prototype) ? g[name] : ctor(name, parent);
    tagProtos[tag] = C.prototype;
  });
  ctor('HTMLUnknownElement', HTMLElement);
  var svgTags = ['svg', 'path', 'g', 'circle', 'rect', 'line', 'polyline', 'polygon', 'ellipse', 'use', 'defs', 'symbol', 'text', 'tspan', 'clippath', 'mask', 'lineargradient', 'radialgradient', 'stop', 'image', 'foreignobject', 'title', 'desc', 'filter', 'pattern', 'marker'];
  // The SVG element interfaces (SVG 2), so `el instanceof SVGPathElement` holds and the SVG
  // prelude can put geometry methods (getBBox, getTotalLength) where they belong.
  var SVGGeometryElement = ctor('SVGGeometryElement', g.SVGGraphicsElement);
  var SVGTextContentElement = ctor('SVGTextContentElement', g.SVGGraphicsElement);
  var SVGTextPositioningElement = ctor('SVGTextPositioningElement', SVGTextContentElement);
  var SVGGradientElement = ctor('SVGGradientElement', g.SVGElement);
  var svgProtos = Object.create(null);
  [['path', 'SVGPathElement', SVGGeometryElement], ['rect', 'SVGRectElement', SVGGeometryElement],
   ['circle', 'SVGCircleElement', SVGGeometryElement], ['ellipse', 'SVGEllipseElement', SVGGeometryElement],
   ['line', 'SVGLineElement', SVGGeometryElement], ['polyline', 'SVGPolylineElement', SVGGeometryElement],
   ['polygon', 'SVGPolygonElement', SVGGeometryElement], ['g', 'SVGGElement', g.SVGGraphicsElement],
   ['use', 'SVGUseElement', g.SVGGraphicsElement], ['defs', 'SVGDefsElement', g.SVGGraphicsElement],
   ['symbol', 'SVGSymbolElement', g.SVGElement], ['text', 'SVGTextElement', SVGTextPositioningElement],
   ['tspan', 'SVGTSpanElement', SVGTextPositioningElement], ['clippath', 'SVGClipPathElement', g.SVGElement],
   ['mask', 'SVGMaskElement', g.SVGElement], ['lineargradient', 'SVGLinearGradientElement', SVGGradientElement],
   ['radialgradient', 'SVGRadialGradientElement', SVGGradientElement], ['stop', 'SVGStopElement', g.SVGElement],
   ['foreignobject', 'SVGForeignObjectElement', g.SVGGraphicsElement], ['desc', 'SVGDescElement', g.SVGElement],
   ['filter', 'SVGFilterElement', g.SVGElement], ['pattern', 'SVGPatternElement', g.SVGElement],
   ['marker', 'SVGMarkerElement', g.SVGElement]].forEach(function (d) { svgProtos[d[0]] = ctor(d[1], d[2]).prototype; });
  // The prototype for each (node type, tag) pair, filled in by the bindings' first call to
  // __NirvanaProtoFor for the pair (tagProtos is fixed once the prelude has run), so a new
  // wrapper costs one property read instead of a call. It also keeps those prototypes
  // reachable for the bindings.
  Object.defineProperty(g, '__NirvanaProtoCache', { value: Object.create(null), enumerable: false });
  Object.defineProperty(g, '__NirvanaProtoFor', {
    value: function (nodeType, tag) {
      if (nodeType === 3) return Text.prototype;
      if (nodeType === 8) return Comment.prototype;
      if (nodeType === 4 && g.CDATASection) return g.CDATASection.prototype;
      if (nodeType === 7 && g.ProcessingInstruction) return g.ProcessingInstruction.prototype;
      if (nodeType === 9) return Document.prototype;
      if (nodeType === 10) return DocumentType.prototype;
      if (tag === '__fragment__' || tag === '#document-fragment') return DocumentFragment.prototype;
      var t = String(tag || '').toLowerCase();
      if (t === 'svg') return g.SVGSVGElement.prototype;
      if (svgTags.indexOf(t) >= 0 && t !== 'title' && t !== 'image') return svgProtos[t] || g.SVGGraphicsElement.prototype;
      return tagProtos[t] || HTMLElement.prototype;
    },
    enumerable: false
  });

  // ---- Native DOM methods live on the prototypes ------------------------------------------
  // Called once per realm by the Rust bindings with the shared native functions. As in
  // browsers they go on Node.prototype (and CharacterData.prototype for `data`), not on
  // every wrapper, so pages can patch or polyfill `Element.prototype.closest` and friends.
  // A same-named JS fallback lower in the chain is removed so the native one still wins.
  function liveList(compute, proto) {
    var target = Object.create(proto || (g.NodeList && g.NodeList.prototype) || Object.prototype);
    var isHC = proto && g.HTMLCollection && proto === g.HTMLCollection.prototype;
    var cachedVer = -1, cached = [];
    function snap() {
      var v = typeof g.__nirvanaDomVer === 'function' ? g.__nirvanaDomVer() : -2;
      if (v !== cachedVer || v < 0) {
        cachedVer = v;
        cached = compute() || [];
      }
      return cached;
    }
    function asIdx(p) {
      if (typeof p !== 'string' || p === '') return -1;
      var n = Number(p);
      return (n >= 0 && n < 4294967295 && (n >>> 0) === n && String(n) === p) ? n : -1;
    }
    return new Proxy(target, {
      get: function (t, p, r) {
        if (p === 'length') return snap().length;
        var i = asIdx(p);
        if (i >= 0) { var s = snap(); return i < s.length ? s[i] : undefined; }
        if (typeof Symbol !== 'undefined' && p === Symbol.iterator) {
          return function () {
            var s = snap(), k = 0;
            return { next: function () { return k < s.length ? { value: s[k++], done: false } : { done: true }; } };
          };
        }
        var v = Reflect.get(t, p, r);
        if (v !== undefined || typeof p !== 'string' || !isHC || (p in t)) return v;
        return t.namedItem.call(r, p) || undefined;
      },
      has: function (t, p) {
        if (p === 'length') return true;
        var i = asIdx(p);
        if (i >= 0) return i < snap().length;
        return Reflect.has(t, p);
      },
      ownKeys: function () {
        var s = snap(), out = [];
        for (var i = 0; i < s.length; i++) out.push(String(i));
        out.push('length');
        return out;
      },
      getOwnPropertyDescriptor: function (t, p) {
        if (p === 'length') return { value: snap().length, writable: false, enumerable: false, configurable: true };
        var i = asIdx(p);
        if (i >= 0) {
          var s = snap();
          if (i < s.length) return { value: s[i], writable: false, enumerable: true, configurable: true };
          return undefined;
        }
        return Reflect.getOwnPropertyDescriptor(t, p);
      }
    });
  }
  var __nlCache = new WeakMap();
  var __hcCache = new WeakMap();

  Object.defineProperty(g, '__nirvanaAdoptNatives', {
    value: function (methods, accessors, charData, nullValue) {
      var NP0 = Node.prototype;
      // Only prototypes that native node wrappers use. `document` has its own natives on
      // Document.prototype, and DocumentType, Attr and similar nodes are plain JS objects:
      // their own methods and accessors must stay.
      var bases = [Element.prototype, CharacterData.prototype, DocumentFragment.prototype];
      function wrapperProto(p) {
        for (var b = 0; b < bases.length; b++) {
          if (p === bases[b] || bases[b].isPrototypeOf(p)) return true;
        }
        return false;
      }
      var protos = [];
      var names = Object.getOwnPropertyNames(g);
      for (var i = 0; i < names.length; i++) {
        var d = Object.getOwnPropertyDescriptor(g, names[i]);
        var F = d && d.value;
        if (typeof F !== 'function' || !F.prototype || typeof F.prototype !== 'object') continue;
        if (wrapperProto(F.prototype) && protos.indexOf(F.prototype) < 0) protos.push(F.prototype);
      }
      // The wrapper prototypes' own copies of the native names give way to the natives on
      // Node.prototype: one pass over each prototype's own keys (a test of every name on
      // every prototype was about a quarter of a page's script set-up).
      var nativeNames = Object.create(null);
      for (var m = 0; m < methods.length; m++) nativeNames[methods[m][0]] = true;
      for (var n = 0; n < accessors.length; n++) nativeNames[accessors[n][0]] = true;
      nativeNames.nodeValue = true;
      for (var j = 0; j < protos.length; j++) {
        var own = Object.getOwnPropertyNames(protos[j]);
        for (var o = 0; o < own.length; o++) {
          if (nativeNames[own[o]] !== true) continue;
          // A deliberate subclass override (e.g. HTMLMediaElement's `src`, which attaches a
          // MediaSource, or SVG shapes' getBoundingClientRect) marks its getter or method
          // and stays.
          var od = Object.getOwnPropertyDescriptor(protos[j], own[o]);
          var kept = od && (od.get || od.value);
          if (kept && kept.__nirvanaKeep) continue;
          try { delete protos[j][own[o]]; } catch (e) {}
        }
      }
      for (var k = 0; k < methods.length; k++) {
        Object.defineProperty(NP0, methods[k][0], { value: methods[k][1], writable: true, configurable: true, enumerable: false });
      }
      for (var a = 0; a < accessors.length; a++) {
        var accName = accessors[a][0];
        if (accName === 'childNodes' || accName === 'children') {
          (function (prop, rawGet) {
            var cache = prop === 'childNodes' ? __nlCache : __hcCache;
            var proto = prop === 'childNodes' ? g.NodeList.prototype : g.HTMLCollection.prototype;
            Object.defineProperty(NP0, prop, {
              get: function () {
                var self = this;
                var cached = cache.get(self);
                if (!cached) {
                  cached = liveList(function () { return rawGet.call(self); }, proto);
                  cache.set(self, cached);
                }
                return cached;
              },
              configurable: true, enumerable: true
            });
          })(accName, accessors[a][1]);
        } else {
          Object.defineProperty(NP0, accName, { get: accessors[a][1] || undefined, set: accessors[a][2] || undefined, configurable: true, enumerable: true });
        }
      }
      // `data` only on CharacterData: elements such as <object> keep their own `data`.
      Object.defineProperty(NP0, 'nodeValue', { get: nullValue[0], set: nullValue[1], configurable: true, enumerable: true });
      var CD = CharacterData.prototype;
      Object.defineProperty(CD, 'nodeValue', { get: charData[0], set: charData[1], configurable: true, enumerable: true });
      Object.defineProperty(CD, 'data', { get: charData[0], set: charData[1], configurable: true, enumerable: true });
      return true;
    },
    configurable: true, writable: true, enumerable: false
  });

  // ---- Node & CharacterData -------------------------------------------------------------
  var NP = Node.prototype;
  var CDP = CharacterData.prototype;
  var EP = Element.prototype;
  var HP = HTMLElement.prototype;
  getter(CDP, 'length', function () { return String(this.data || '').length; });
  def(CDP, 'substringData', function (o, c) { return String(this.data || '').substr(o >>> 0, c >>> 0); });
  def(CDP, 'appendData', function (s) { this.data = String(this.data || '') + String(s); });
  def(CDP, 'insertData', function (o, s) { var d = String(this.data || ''); o = o >>> 0; this.data = d.slice(0, o) + String(s) + d.slice(o); });
  def(CDP, 'deleteData', function (o, c) { var d = String(this.data || ''); o = o >>> 0; c = c >>> 0; this.data = d.slice(0, o) + d.slice(o + c); });
  def(CDP, 'replaceData', function (o, c, s) { var d = String(this.data || ''); o = o >>> 0; c = c >>> 0; this.data = d.slice(0, o) + String(s) + d.slice(o + c); });
  // DOM nodes, window and document carry native listener lists; plain objects that extend
  // EventTarget (event buses, AbortSignal-likes) keep theirs in JS.
  function isNative(t) { return t === g || t === doc || (t && t.__nodeId !== undefined); }
  function jsListeners(t) {
    if (!Object.prototype.hasOwnProperty.call(t, '__nl')) Object.defineProperty(t, '__nl', { value: {}, enumerable: false });
    return t.__nl;
  }
  def(EventTarget.prototype, 'addEventListener', function (type, fn, opts) {
    if (!fn) return;
    var m = jsListeners(this), l = m[type] = m[type] || [];
    for (var i = 0; i < l.length; i++) if (l[i].fn === fn) return;
    l.push({ fn: fn, once: !!(opts && typeof opts === 'object' && opts.once) });
    if (opts && opts.signal && typeof opts.signal.addEventListener === 'function') {
      var self = this;
      opts.signal.addEventListener('abort', function () { self.removeEventListener(type, fn); });
    }
  });
  def(EventTarget.prototype, 'removeEventListener', function (type, fn) {
    var l = jsListeners(this)[type]; if (!l) return;
    for (var i = 0; i < l.length; i++) if (l[i].fn === fn) { l.splice(i, 1); return; }
  });
  def(EventTarget.prototype, 'dispatchEvent', function (event) {
    if (isNative(this)) return dispatch(this, event);
    if (!('_stop' in event)) { event._stop = false; event._stopNow = false; }
    try { event.target = this; event.currentTarget = this; event.eventPhase = 2; } catch (e) {}
    var l = (jsListeners(this)[event.type] || []).slice();
    for (var i = 0; i < l.length; i++) {
      if (l[i].once) this.removeEventListener(event.type, l[i].fn);
      callListener(l[i].fn, this, event);
      if (event._stopNow) break;
    }
    var h = this['on' + event.type];
    if (typeof h === 'function') { try { h.call(this, event); } catch (e) { if (g.console) console.error(String(e)); } }
    return !event.defaultPrevented;
  });

  function isEl(n) { return n && n.nodeType === 1; }
  function toNode(x) { return (x && typeof x === 'object' && 'nodeType' in x) ? x : doc.createTextNode(String(x)); }
  function fragmentOf(nodes) {
    if (nodes.length === 1) return toNode(nodes[0]);
    var f = doc.createDocumentFragment();
    for (var i = 0; i < nodes.length; i++) f.appendChild(toNode(nodes[i]));
    return f;
  }
  // Connected means the *shadow-including* root is the document: a node inside a shadow
  // root continues through the shadow root's host.
  getter(NP, 'isConnected', function () {
    var n = this;
    while (n) {
      if (n === doc || n.nodeType === 9) return true;
      var p = n.parentNode;
      if (!p && n.nodeType === 11 && n.host) p = n.host;
      n = p;
    }
    return false;
  });
  getter(NP, 'baseURI', function () { return String(g.location && g.location.href || ''); });
  def(NP, 'hasChildNodes', function () { return !!this.firstChild; });
  def(NP, 'getRootNode', function (opts) {
    var composed = !!(opts && opts.composed), n = this;
    for (;;) {
      while (n.parentNode) n = n.parentNode;
      if (composed && n.nodeType === 11 && n.host) { n = n.host; continue; }
      return n;
    }
  });
  def(NP, 'isSameNode', function (o) { return this === o; });
  def(NP, 'isEqualNode', function (o) {
    if (!o || o.nodeType !== this.nodeType) return false;
    if (this.nodeType === 1) return this.outerHTML === o.outerHTML;
    return this.textContent === o.textContent;
  });
  def(NP, 'normalize', function () {});
  def(NP, 'lookupNamespaceURI', function () { return null; });
  def(NP, 'compareDocumentPosition', function (other) {
    if (other === this) return 0;
    if (this.contains && this.contains(other)) return 20;
    if (other.contains && other.contains(this)) return 10;
    if (this.getRootNode() !== other.getRootNode()) return 1 | 32;
    var all = doc.getElementsByTagName('*');
    var list = Array.prototype.slice.call(all);
    var a = list.indexOf(isEl(this) ? this : this.parentNode), b = list.indexOf(isEl(other) ? other : other.parentNode);
    return a < b ? 4 : 2;
  });

  // ChildNode / ParentNode mixins.
  getter(NP, 'firstElementChild', function () { var c = this.firstChild; while (c && c.nodeType !== 1) c = c.nextSibling; return c || null; });
  getter(NP, 'lastElementChild', function () { var c = this.lastChild; while (c && c.nodeType !== 1) c = c.previousSibling; return c || null; });
  getter(NP, 'nextElementSibling', function () { var c = this.nextSibling; while (c && c.nodeType !== 1) c = c.nextSibling; return c || null; });
  getter(NP, 'previousElementSibling', function () { var c = this.previousSibling; while (c && c.nodeType !== 1) c = c.previousSibling; return c || null; });
  getter(NP, 'childElementCount', function () { var n = 0, c = this.firstChild; while (c) { if (c.nodeType === 1) n++; c = c.nextSibling; } return n; });
  def(NP, 'append', function () { this.appendChild(fragmentOf(arguments)); });
  def(NP, 'prepend', function () { var f = fragmentOf(arguments); var first = this.firstChild; if (first) this.insertBefore(f, first); else this.appendChild(f); });
  def(NP, 'replaceChildren', function () { while (this.firstChild) this.removeChild(this.firstChild); if (arguments.length) this.appendChild(fragmentOf(arguments)); });
  def(NP, 'before', function () { var p = this.parentNode; if (p) p.insertBefore(fragmentOf(arguments), this); });
  def(NP, 'after', function () {
    var p = this.parentNode; if (!p) return;
    var next = this.nextSibling; var f = fragmentOf(arguments);
    if (next) p.insertBefore(f, next); else p.appendChild(f);
  });
  def(NP, 'replaceWith', function () { var p = this.parentNode; if (!p) return; p.insertBefore(fragmentOf(arguments), this); p.removeChild(this); });
  def(NP, 'getElementsByTagName', function (t) {
    var self = this, sel = t === '*' ? '*' : String(t);
    return liveList(function () { return self.querySelectorAll(sel); }, g.HTMLCollection && g.HTMLCollection.prototype);
  });
  def(NP, 'getElementsByClassName', function (c) {
    var self = this;
    var sel = String(c).trim().split(/\s+/).filter(Boolean).map(function (x) { return '.' + (g.CSS && CSS.escape ? CSS.escape(x) : x); }).join('');
    return liveList(function () { return sel ? self.querySelectorAll(sel) : []; }, g.HTMLCollection && g.HTMLCollection.prototype);
  });
  if (doc && typeof doc.getElementsByTagName === 'function') {
    var _rawDocByTag = doc.getElementsByTagName;
    doc.getElementsByTagName = function (t) {
      var self = this, arg = t;
      return liveList(function () { return _rawDocByTag.call(self, arg); }, g.HTMLCollection && g.HTMLCollection.prototype);
    };
  }
  if (doc && typeof doc.getElementsByClassName === 'function') {
    var _rawDocByCls = doc.getElementsByClassName;
    doc.getElementsByClassName = function (c) {
      var self = this, arg = c;
      return liveList(function () { return _rawDocByCls.call(self, arg); }, g.HTMLCollection && g.HTMLCollection.prototype);
    };
  }

  // ---- Element --------------------------------------------------------------------------
  // Namespace, prefix and local name come from the tree (createElementNS keeps them).
  function elName(el) { return typeof g.__nirvanaElementName === 'function' ? g.__nirvanaElementName(el) : null; }
  getter(EP, 'localName', function () { var n = elName(this); return n ? n[2] : String(this.tagName || '').toLowerCase(); });
  getter(EP, 'namespaceURI', function () { var n = elName(this); return n ? n[0] : 'http://www.w3.org/1999/xhtml'; });
  getter(EP, 'prefix', function () { var n = elName(this); return n ? n[1] : null; });
  def(EP, 'getAttributeNames', function () { return attrNames(this) || []; });
  def(EP, 'hasAttributes', function () { return (attrNames(this) || []).length > 0; });
  // Attr (DOM §4.9): one object per element attribute, kept so the same attribute always
  // answers with the same object. A detached Attr (createAttribute) holds its own value.
  var Attr = (function () {
    function Attr() { throw new TypeError('Illegal constructor'); }
    Attr.prototype = Object.create(Node.prototype, { constructor: { value: Attr, writable: true, configurable: true } });
    try { Object.setPrototypeOf(Attr, Node); } catch (e) {}
    try { Object.defineProperty(Attr, 'name', { value: 'Attr' }); } catch (e) {}
    return Attr;
  })();
  g.Attr = Attr;
  var AP = Attr.prototype;
  var attrCache = typeof WeakMap === 'function' ? new WeakMap() : null;
  function makeAttr(el, name) {
    var map = attrCache && el ? attrCache.get(el) : null;
    if (attrCache && el && !map) { map = Object.create(null); attrCache.set(el, map); }
    if (map && map[name]) return map[name];
    var a = Object.create(AP);
    Object.defineProperty(a, '__attr', { value: { el: el || null, name: String(name), value: '' }, configurable: true });
    if (map) map[name] = a;
    return a;
  }
  function attrState(a) { return a && a.__attr; }
  getter(AP, 'nodeType', function () { return 2; });
  getter(AP, 'name', function () { return attrState(this).name; });
  getter(AP, 'localName', function () { var n = attrState(this).name, i = n.indexOf(':'); return i >= 0 && !/^xmlns:/.test(n) ? n.slice(i + 1) : n; });
  getter(AP, 'nodeName', function () { return attrState(this).name; });
  getter(AP, 'namespaceURI', function () { var n = attrState(this).name; return n === 'xmlns' || /^xmlns:/.test(n) ? 'http://www.w3.org/2000/xmlns/' : null; });
  getter(AP, 'prefix', function () { var n = attrState(this).name; return /^xmlns:/.test(n) ? 'xmlns' : null; });
  getter(AP, 'ownerElement', function () {
    var st = attrState(this);
    return st.el && st.el.hasAttribute(st.name) ? st.el : null;
  });
  getter(AP, 'ownerDocument', function () { return doc || null; });
  getter(AP, 'specified', function () { return true; });
  getter(AP, 'parentNode', function () { return null; });
  getter(AP, 'childNodes', function () { var l = []; l.item = function () { return null; }; return l; });
  getter(AP, 'firstChild', function () { return null; });
  getter(AP, 'lastChild', function () { return null; });
  getter(AP, 'previousSibling', function () { return null; });
  getter(AP, 'nextSibling', function () { return null; });
  function attrValue(a) { var st = attrState(a), el = a.ownerElement; return el ? el.getAttribute(st.name) : st.value; }
  function setAttrValue(a, v) { var st = attrState(a), el = a.ownerElement; v = String(v); if (el) el.setAttribute(st.name, v); else st.value = v; }
  ['value', 'nodeValue', 'textContent'].forEach(function (k) {
    Object.defineProperty(AP, k, { get: function () { return attrValue(this); }, set: function (v) { setAttrValue(this, v === null ? '' : v); }, configurable: true, enumerable: true });
  });
  def(AP, 'hasChildNodes', function () { return false; });
  g.__nirvanaMakeAttr = makeAttr;

  getter(EP, 'attributes', function () {
    var el = this;
    var list = (attrNames(el) || []).map(function (n) { return makeAttr(el, n); });
    list.item = function (i) { return list[i] || null; };
    list.getNamedItem = function (n) { n = String(n).toLowerCase(); for (var i = 0; i < list.length; i++) if (list[i].name === n) return list[i]; return null; };
    list.getNamedItemNS = function (_ns, n) { return list.getNamedItem(n); };
    return list;
  });
  def(EP, 'toggleAttribute', function (name, force) {
    name = String(name);
    if (!/^[^\t\n\f\r \u0000\/=>]+$/.test(name)) throw new g.DOMException("'" + name + "' is not a valid attribute name.", 'InvalidCharacterError');
    var has = this.hasAttribute(name);
    if (force === undefined) force = !has;
    if (force && !has) this.setAttribute(name, '');
    if (!force && has) this.removeAttribute(name);
    return !!force;
  });
  def(EP, 'getAttributeNS', function (_ns, n) { return this.getAttribute(n); });
  def(EP, 'setAttributeNS', function (_ns, n, v) { var i = String(n).indexOf(':'); this.setAttribute(i >= 0 && !/^xmlns/.test(n) && !/^xlink/.test(n) ? n.slice(i + 1) : n, v); });
  def(EP, 'removeAttributeNS', function (_ns, n) { this.removeAttribute(n); });
  def(EP, 'hasAttributeNS', function (_ns, n) { return this.hasAttribute(n); });
  def(EP, 'getAttributeNode', function (n) { n = String(n).toLowerCase(); return this.hasAttribute(n) ? makeAttr(this, n) : null; });
  def(EP, 'getAttributeNodeNS', function (_ns, n) { return this.getAttributeNode(n); });
  def(EP, 'setAttributeNode', function (a) {
    var st = attrState(a);
    if (!st) throw new TypeError("Failed to execute 'setAttributeNode' on 'Element': parameter 1 is not of type 'Attr'.");
    var owner = a.ownerElement;
    if (owner && owner !== this) throw new g.DOMException('The attribute is in use by another element.', 'InUseAttributeError');
    var old = this.hasAttribute(st.name) ? makeAttr(this, st.name) : null;
    if (old === a) return a;
    var value = attrValue(a);
    if (old) { attrState(old).value = attrValue(old); attrState(old).el = null; }
    st.el = this;
    var map = attrCache ? attrCache.get(this) : null;
    if (!map && attrCache) { map = Object.create(null); attrCache.set(this, map); }
    if (map) map[st.name] = a;
    this.setAttribute(st.name, value);
    return old;
  });
  def(EP, 'setAttributeNodeNS', function (a) { return this.setAttributeNode(a); });
  def(EP, 'removeAttributeNode', function (a) {
    var st = attrState(a);
    if (!st || a.ownerElement !== this) throw new g.DOMException('The attribute is not owned by this element.', 'NotFoundError');
    st.value = this.getAttribute(st.name);
    this.removeAttribute(st.name);
    st.el = null;
    var map = attrCache ? attrCache.get(this) : null;
    if (map && map[st.name] === a) delete map[st.name];
    return a;
  });
  // Scripts from `innerHTML` never run. `document.write` and `createContextualFragment`
  // scripts do: swap each for a fresh element that runs when it is inserted.
  function runnableScripts(root) {
    var list = root.querySelectorAll ? root.querySelectorAll('script') : [];
    for (var i = 0; i < list.length; i++) {
      var old = list[i];
      var s = doc.createElement('script');
      var attrs = old.attributes || [];
      for (var j = 0; j < attrs.length; j++) s.setAttribute(attrs[j].name, attrs[j].value);
      s.textContent = old.textContent;
      old.parentNode.replaceChild(s, old);
    }
  }
  g.__nirvanaRunnableScripts = runnableScripts;
  def(EP, 'insertAdjacentHTML', function (pos, html) {
    var tpl = doc.createElement(this.parentNode && /^(beforebegin|afterend)$/i.test(pos) && this.parentNode.tagName ? this.parentNode.tagName : (this.tagName || 'div'));
    tpl.innerHTML = String(html);
    var f = doc.createDocumentFragment();
    while (tpl.firstChild) f.appendChild(tpl.firstChild);
    insertAdjacent(this, pos, f);
  });
  function insertAdjacent(el, pos, node) {
    switch (String(pos).toLowerCase()) {
      case 'beforebegin': if (!el.parentNode) return null; el.parentNode.insertBefore(node, el); break;
      case 'afterbegin': if (el.firstChild) el.insertBefore(node, el.firstChild); else el.appendChild(node); break;
      case 'beforeend': el.appendChild(node); break;
      case 'afterend':
        if (!el.parentNode) return null;
        if (el.nextSibling) el.parentNode.insertBefore(node, el.nextSibling); else el.parentNode.appendChild(node);
        break;
      default: throw new SyntaxError("insertAdjacent: '" + pos + "' is not a valid position");
    }
    return node;
  }
  def(EP, 'insertAdjacentElement', function (pos, el) { return insertAdjacent(this, pos, el); });
  def(EP, 'insertAdjacentText', function (pos, text) { insertAdjacent(this, pos, doc.createTextNode(String(text))); });
  def(EP, 'getClientRects', function () { var r = this.getBoundingClientRect(); var list = r && (r.width || r.height) ? [r] : []; return g.__nirvanaGeometry ? g.__nirvanaGeometry.rectList(list) : list; });
  // Element scrolling. `<html>` scrolls the page; other elements scroll when they are
  // scroll containers (`overflow: auto | scroll | hidden`) with overflowing content.
  function scrollArgs(a, b, base) {
    var x = NaN, y = NaN;
    if (a !== null && typeof a === 'object') {
      if (a.left !== undefined) x = +a.left;
      if (a.top !== undefined) y = +a.top;
    } else {
      if (a !== undefined) x = +a;
      if (b !== undefined) y = +b;
    }
    if (base) { x = isNaN(x) ? NaN : base[0] + x; y = isNaN(y) ? NaN : base[1] + y; }
    return [x, y];
  }
  function elScrollInfo(el) {
    try { return typeof __nirvanaElScroll === 'function' ? __nirvanaElScroll(el) : null; } catch (e) { return null; }
  }
  function isPageScroller(el) { return el === doc.documentElement || el === doc.scrollingElement; }
  function scrollElementTo(el, x, y) {
    if (isPageScroller(el)) {
      g.scrollTo(isNaN(x) ? g.scrollX : x, isNaN(y) ? g.scrollY : y);
      return;
    }
    try { if (typeof __nirvanaSetElScroll === 'function') __nirvanaSetElScroll(el, x, y); } catch (e) {}
  }
  def(EP, 'scrollTo', function (a, b) { var p = scrollArgs(a, b); scrollElementTo(this, p[0], p[1]); });
  def(EP, 'scroll', function (a, b) { var p = scrollArgs(a, b); scrollElementTo(this, p[0], p[1]); });
  def(EP, 'scrollBy', function (a, b) {
    var i = isPageScroller(this) ? [g.scrollX, g.scrollY] : (elScrollInfo(this) || [0, 0]);
    var p = scrollArgs(a, b, [i[0], i[1]]);
    scrollElementTo(this, p[0], p[1]);
  });
  function pointerCapture(el, id, op) {
    if (typeof g.__nirvanaPointerCapture !== 'function') return op === 2 ? false : 0;
    var r = g.__nirvanaPointerCapture(el, Number(id), op);
    if (r === 1) throw new g.DOMException('No active pointer with the given id is found.', 'NotFoundError');
    if (r === 2 && op !== 2) throw new g.DOMException('The element is not in a document.', 'InvalidStateError');
    return r;
  }
  def(EP, 'setPointerCapture', function (id) { pointerCapture(this, id, 0); });
  def(EP, 'releasePointerCapture', function (id) { pointerCapture(this, id, 1); });
  def(EP, 'hasPointerCapture', function (id) { return pointerCapture(this, id, 2) === true; });
  // Fullscreen API: the element goes into the top layer filling the screen (UA
  // `:fullscreen` rules, black backdrop), the app hides its bars, and `fullscreenchange`
  // fires on the element and bubbles to the document. Needs a recent tap.
  // `fullscreenchange` fires, then the promise resolves (Fullscreen API §4).
  function fireFullscreenChange(el) {
    return new Promise(function (resolve) {
      setTimeout(function () {
        var target = el && el.isConnected ? el : g.document;
        ['fullscreenchange', 'webkitfullscreenchange'].forEach(function (t) {
          target.dispatchEvent(new g.Event(t, { bubbles: true, composed: true }));
        });
        resolve();
      }, 0);
    });
  }
  function requestFullscreen() {
    var el = this;
    if (typeof g.__nirvanaFullscreenEnter !== 'function') return Promise.reject(new TypeError('Fullscreen is not supported.'));
    var r = g.__nirvanaFullscreenEnter(el);
    if (r !== 0) {
      setTimeout(function () {
        ['fullscreenerror', 'webkitfullscreenerror'].forEach(function (t) { el.dispatchEvent(new g.Event(t, { bubbles: true, composed: true })); });
      }, 0);
      return Promise.reject(new TypeError(r === 1 ? "Failed to execute 'requestFullscreen' on 'Element': API can only be initiated by a user gesture." : "Failed to execute 'requestFullscreen' on 'Element': The element is not connected."));
    }
    return fireFullscreenChange(el);
  }
  def(EP, 'requestFullscreen', requestFullscreen);
  def(EP, 'webkitRequestFullscreen', requestFullscreen);
  def(EP, 'webkitRequestFullScreen', requestFullscreen);
  if (g.HTMLVideoElement) def(g.HTMLVideoElement.prototype, 'webkitEnterFullscreen', requestFullscreen);
  if (g.screen && g.screen.orientation) {
    var so = g.screen.orientation;
    if (typeof so.lock !== 'function') {
      so.lock = function (type) {
        var t = String(type);
        if (!/^(any|natural|landscape|portrait|portrait-primary|portrait-secondary|landscape-primary|landscape-secondary)$/.test(t)) return Promise.reject(new TypeError("Failed to execute 'lock' on 'ScreenOrientation': The provided value '" + t + "' is not a valid enum value of type OrientationLockType."));
        if (typeof g.__nirvanaOrientationLock !== 'function' || !g.__nirvanaOrientationLock(t)) return Promise.reject(new g.DOMException('The page needs to be fullscreen in order to call lockOrientation().', 'SecurityError'));
        return Promise.resolve();
      };
      so.unlock = function () { if (typeof g.__nirvanaOrientationLock === 'function') g.__nirvanaOrientationLock(''); };
    }
  }
  def(EP, 'checkVisibility', function () { var r = this.getBoundingClientRect(); return !!(r && (r.width || r.height)); });
  // Web Animations: the engine does not interpolate frames, so an animation jumps to its
  // end. It still behaves like a real one for the page: it finishes after its duration
  // (capped, so reveal-on-load content is not held back), fires `onfinish` / 'finish',
  // resolves `finished`, and keeps the final keyframe only with `fill: forwards|both`,
  // the way browsers do. Libraries such as Framer Motion commit their final styles from
  // the finish callback, which is what makes their opacity:0 -> 1 reveals appear.
  var ANIM_MAX_MS = 200;
  function finalKeyframe(keyframes) {
    var finals = {};
    var skip = { offset: 1, easing: 1, composite: 1 };
    if (Array.isArray(keyframes)) {
      for (var i = 0; i < keyframes.length; i++) {
        var kf = keyframes[i];
        if (!kf || typeof kf !== 'object') continue;
        for (var k in kf) if (!skip[k]) finals[k] = kf[k];
      }
    } else if (keyframes && typeof keyframes === 'object') {
      for (var k2 in keyframes) {
        if (skip[k2]) continue;
        var v = keyframes[k2];
        finals[k2] = Array.isArray(v) ? v[v.length - 1] : v;
      }
    }
    return finals;
  }
  function applyFinals(el, finals) {
    if (!el || !el.style) return;
    for (var k in finals) {
      if (finals[k] === undefined || finals[k] === null) continue;
      try { el.style[k === 'float' ? 'cssFloat' : k] = String(finals[k]); } catch (_) {}
    }
  }
  def(EP, 'animate', function (keyframes, options) {
    var el = this;
    var opts = typeof options === 'number' ? { duration: options } : (options && typeof options === 'object' ? options : {});
    var duration = typeof opts.duration === 'number' && opts.duration > 0 ? opts.duration : 0;
    var delay = typeof opts.delay === 'number' && opts.delay > 0 ? opts.delay : 0;
    var iterations = opts.iterations === undefined ? 1 : Number(opts.iterations);
    var fill = opts.fill || 'auto';
    var finals = finalKeyframe(keyframes);
    var total = delay + duration * (isFinite(iterations) ? Math.max(0, iterations) : 0);
    var listeners = { finish: [], cancel: [], remove: [] };
    var resolveFinished, rejectFinished;
    var anim = {
      id: opts.id || '', playState: 'running', pending: false, replaceState: 'active',
      startTime: (g.performance && performance.now) ? performance.now() : 0, currentTime: 0, playbackRate: 1,
      timeline: (g.document && g.document.timeline) || null,
      onfinish: null, oncancel: null, onremove: null,
      effect: {
        target: el,
        getKeyframes: function () { return Array.isArray(keyframes) ? keyframes.slice() : [finals]; },
        getTiming: function () { return { duration: duration, delay: delay, iterations: iterations, fill: fill, easing: opts.easing || 'linear', direction: opts.direction || 'normal' }; },
        getComputedTiming: function () { return { duration: duration, delay: delay, iterations: iterations, fill: fill, endTime: total, activeDuration: total - delay, localTime: anim.currentTime, progress: anim.playState === 'finished' ? 1 : 0, currentIteration: 0 }; },
        updateTiming: function () {}
      },
      play: function () {}, pause: function () { if (anim.playState === 'running') anim.playState = 'paused'; },
      reverse: function () {}, updatePlaybackRate: function (r) { anim.playbackRate = r; }, persist: function () { anim.replaceState = 'persisted'; },
      commitStyles: function () { applyFinals(el, finals); },
      finish: function () { done(); },
      cancel: function () {
        if (anim.playState === 'idle') return;
        anim.playState = 'idle';
        anim.currentTime = null;
        var ev = { type: 'cancel', target: anim, currentTime: null, timelineTime: null };
        if (rejectFinished) {
          var err = g.DOMException ? new g.DOMException('The user aborted a request.', 'AbortError') : new Error('AbortError');
          var r = rejectFinished; rejectFinished = null; resolveFinished = null;
          anim.finished.catch(function () {});
          r(err);
        }
        if (typeof anim.oncancel === 'function') { try { anim.oncancel.call(anim, ev); } catch (e) { console.error(e); } }
        listeners.cancel.slice().forEach(function (fn) { try { fn.call(anim, ev); } catch (e) { console.error(e); } });
      },
      addEventListener: function (t, fn) { if (listeners[t] && typeof fn === 'function') listeners[t].push(fn); },
      removeEventListener: function (t, fn) { if (listeners[t]) listeners[t] = listeners[t].filter(function (f) { return f !== fn; }); },
      dispatchEvent: function () { return true; }
    };
    anim.finished = new Promise(function (res, rej) { resolveFinished = res; rejectFinished = rej; });
    anim.ready = Promise.resolve(anim);
    function done() {
      if (anim.playState === 'finished' || anim.playState === 'idle') return;
      anim.playState = 'finished';
      anim.currentTime = total;
      if (fill === 'forwards' || fill === 'both') applyFinals(el, finals);
      var ev = { type: 'finish', target: anim, currentTime: total, timelineTime: anim.startTime + total };
      if (resolveFinished) { var r = resolveFinished; resolveFinished = null; rejectFinished = null; r(anim); }
      if (typeof anim.onfinish === 'function') { try { anim.onfinish.call(anim, ev); } catch (e) { console.error(e); } }
      listeners.finish.slice().forEach(function (fn) { try { fn.call(anim, ev); } catch (e) { console.error(e); } });
    }
    // An infinitely repeating animation never finishes, as in browsers.
    if (isFinite(iterations)) setTimeout(done, Math.min(total, ANIM_MAX_MS));
    return anim;
  });
  def(EP, 'getAnimations', function () { return []; });
  function findAccessor(o, key) {
    while (o) {
      var d = Object.getOwnPropertyDescriptor(o, key);
      if (d) return d;
      o = Object.getPrototypeOf(o);
    }
    return null;
  }
  function installShadowRoot(host, mode, init, preExisting) {
    var sr = Object.create(g.ShadowRoot.prototype);
    sr.__declarative = !!preExisting;
    Object.defineProperty(sr, 'host', { value: host, enumerable: true, configurable: true });
    function srMethod(name, fn) {
      Object.defineProperty(sr, name, { value: fn, writable: true, configurable: true, enumerable: false });
    }
    Object.defineProperty(sr, 'mode', { value: mode, enumerable: true, configurable: true });
    Object.defineProperty(sr, 'delegatesFocus', { value: !!(init && init.delegatesFocus), enumerable: true, configurable: true });
    Object.defineProperty(sr, 'slotAssignment', { value: (init && init.slotAssignment) || 'named', enumerable: true, configurable: true });
    Object.defineProperty(sr, 'nodeType', { value: 11, configurable: true });
    Object.defineProperty(sr, 'nodeName', { value: '#document-fragment', configurable: true });
    Object.defineProperty(sr, 'ownerDocument', { value: doc, configurable: true });
    Object.defineProperty(sr, 'isConnected', { get: function () { return host.isConnected; }, configurable: true });
    Object.defineProperty(sr, 'adoptedStyleSheets', {
      get: function () { return sr.__adopted || []; },
      set: function (sheets) {
        if (typeof g.__nirvanaCheckAdopted === 'function') sheets = g.__nirvanaCheckAdopted(sheets);
        sr.__adopted = Array.isArray(sheets) ? sheets : [];
        if (typeof g.__nirvanaSyncAdopted === 'function') g.__nirvanaSyncAdopted(sr.__adopted, sr, host);
      },
      configurable: true
    });
    function markShadow(n) {
      if (!n || typeof n !== 'object' || n.__inShadow === sr) return;
      var pd = findAccessor(n, 'parentNode');
      var nativeParent = pd && pd.get;
      try {
        Object.defineProperty(n, '__inShadow', { value: sr, writable: true, configurable: true, enumerable: false });
        var own = Object.getOwnPropertyDescriptor(n, 'parentNode');
        if (own && !n.__ownParentDesc) Object.defineProperty(n, '__ownParentDesc', { value: own, writable: true, configurable: true, enumerable: false });
        if (nativeParent) {
          Object.defineProperty(n, 'parentNode', {
            get: function () { var p = nativeParent.call(this); return p === host && this.__inShadow === sr ? sr : p; },
            configurable: true, enumerable: true
          });
          // A shadow root's child has no parent element: its parent is the root (DOM §4.4).
          var pe = findAccessor(n, 'parentElement');
          if (pe && pe.get) {
            var nativePE = pe.get;
            Object.defineProperty(n, 'parentElement', {
              get: function () { var p = nativePE.call(this); return p === host && this.__inShadow === sr ? null : p; },
              configurable: true, enumerable: true
            });
          }
        }
      } catch (e) {}
      if (typeof g.__nirvanaMarkShadowNode === 'function') g.__nirvanaMarkShadowNode(n);
    }
    function unmarkShadow(n) {
      if (!n || n.__inShadow !== sr) return;
      try {
        n.__inShadow = null;
        if (n.__ownParentDesc) { Object.defineProperty(n, 'parentNode', n.__ownParentDesc); n.__ownParentDesc = null; }
        else delete n.parentNode;
        delete n.parentElement;
      } catch (e) {}
      if (typeof g.__nirvanaMarkShadowNode === 'function') g.__nirvanaMarkShadowNode(n, false);
    }
    // Use the internal raw child getter so native Node.prototype child lists on `host`
    // can safely hide shadow nodes without blinding ShadowRoot itself.
    var nativeChildNodes = findAccessor(host, 'childNodes');
    function allKids() {
      if (typeof g.__nirvanaAllChildren === 'function') return g.__nirvanaAllChildren(host);
      return nativeChildNodes && nativeChildNodes.get ? nativeChildNodes.get.call(host) : [];
    }
    function lightKids() {
      var all = allKids(), out = [];
      for (var i = 0; i < all.length; i++) {
        var c = all[i];
        if (!c.__inShadow && !(typeof g.__nirvanaIsShadowNode === 'function' && g.__nirvanaIsShadowNode(c))) out.push(c);
      }
      return out;
    }
    function lightElems() { return lightKids().filter(function (c) { return c.nodeType === 1; }); }
    var liveHostCN = liveList(lightKids, g.NodeList && g.NodeList.prototype);
    var liveHostCh = liveList(lightElems, g.HTMLCollection && g.HTMLCollection.prototype);
    var hostGetters = {
      childNodes: function () { return liveHostCN; },
      children: function () { return liveHostCh; },
      firstChild: function () { return lightKids()[0] || null; },
      lastChild: function () { var k = lightKids(); return k[k.length - 1] || null; },
      firstElementChild: function () { return lightElems()[0] || null; },
      lastElementChild: function () { var k = lightElems(); return k[k.length - 1] || null; },
      childElementCount: function () { return lightElems().length; }
    };
    Object.keys(hostGetters).forEach(function (prop) {
      try { Object.defineProperty(host, prop, { get: hostGetters[prop], configurable: true }); } catch (e) {}
    });
    var slotChangeQueued = false;
    function collectSlots(node, out) {
      if (!node || node.nodeType !== 1) return;
      if (node.tagName === 'SLOT') out.push(node);
      var kids = node.__inShadow ? node.childNodes : (node.nodeType === 11 ? shadowKids() : node.childNodes);
      for (var i = 0; i < kids.length; i++) collectSlots(kids[i], out);
    }
    function queueSlotChange() {
      if (slotChangeQueued) return;
      slotChangeQueued = true;
      Promise.resolve().then(function () {
        slotChangeQueued = false;
        var slots = [];
        var top = shadowKids();
        for (var i = 0; i < top.length; i++) collectSlots(top[i], slots);
        for (var j = 0; j < slots.length; j++) {
          try { slots[j].dispatchEvent(new g.Event('slotchange', { bubbles: false })); } catch (e) {}
        }
      });
    }
    sr.__queueSlotChange = queueSlotChange;
    var baseAppend = host.appendChild, baseInsert = host.insertBefore, baseRemove = host.removeChild, baseReplace = host.replaceChild;
    var ihDesc = findAccessor(host, 'innerHTML');
    try {
      ['appendChild', 'insertBefore', 'removeChild', 'replaceChild'].forEach(function (m) {
        var orig = host[m];
        if (typeof orig === 'function') {
          Object.defineProperty(host, m, {
            value: function () { var r = orig.apply(this, arguments); queueSlotChange(); return r; },
            writable: true, configurable: true, enumerable: false
          });
        }
      });
      if (ihDesc && ihDesc.set) {
        Object.defineProperty(host, 'innerHTML', {
          get: ihDesc.get,
          set: function (v) { ihDesc.set.call(this, v); queueSlotChange(); },
          configurable: true
        });
      }
    } catch (e) {}
    function shadowKids() {
      var all = allKids(), out = [];
      for (var i = 0; i < all.length; i++) if (all[i].__inShadow === sr) out.push(all[i]);
      return out;
    }
    function shadowElems() { return shadowKids().filter(function (c) { return c.nodeType === 1; }); }
    function toNodes(args) {
      var out = [];
      for (var i = 0; i < args.length; i++) {
        var a = args[i];
        out.push(a && typeof a === 'object' ? a : doc.createTextNode(String(a)));
      }
      return out;
    }
    // Nodes an insertion adds: a fragment contributes its children.
    function inserted(n) { return n && n.nodeType === 11 ? Array.prototype.slice.call(n.childNodes) : [n]; }
    function clearShadow() { shadowKids().forEach(function (c) { (baseRemove || host.removeChild).call(host, c); unmarkShadow(c); }); }
    var liveShadowCN = liveList(shadowKids, g.NodeList && g.NodeList.prototype);
    var liveShadowCh = liveList(shadowElems, g.HTMLCollection && g.HTMLCollection.prototype);
    var kidGetters = {
      childNodes: function () { return liveShadowCN; },
      children: function () { return liveShadowCh; },
      firstChild: function () { return shadowKids()[0] || null; },
      lastChild: function () { var k = shadowKids(); return k[k.length - 1] || null; },
      firstElementChild: function () { return shadowElems()[0] || null; },
      lastElementChild: function () { var k = shadowElems(); return k[k.length - 1] || null; },
      childElementCount: function () { return shadowElems().length; }
    };
    Object.keys(kidGetters).forEach(function (prop) {
      Object.defineProperty(sr, prop, { get: kidGetters[prop], configurable: true });
    });
    Object.defineProperty(sr, 'innerHTML', {
      get: function () {
        return shadowKids().map(function (c) {
          return c.nodeType === 1 ? c.outerHTML : c.nodeType === 3 ? String(c.data).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;') : '';
        }).join('');
      },
      set: function (v) {
        clearShadow();
        var tmp = doc.createElement('div');
        tmp.innerHTML = v == null ? '' : String(v);
        while (tmp.firstChild) { var c = tmp.firstChild; (baseAppend || host.appendChild).call(host, c); markShadow(c); }
        queueSlotChange();
      },
      configurable: true
    });
    Object.defineProperty(sr, 'textContent', {
      get: function () { return shadowKids().map(function (c) { return c.textContent || ''; }).join(''); },
      set: function (v) {
        clearShadow();
        if (v != null && String(v) !== '') { var t = doc.createTextNode(String(v)); (baseAppend || host.appendChild).call(host, t); markShadow(t); }
        queueSlotChange();
      },
      configurable: true
    });
    Object.defineProperty(sr, 'activeElement', { get: function () { return host.activeElement; }, configurable: true });
    srMethod('appendChild', function (n) { var ns = inserted(n); var r = (baseAppend || host.appendChild).call(host, n); ns.forEach(markShadow); queueSlotChange(); return r; });
    srMethod('insertBefore', function (n, ref) {
      var ns = inserted(n);
      var r = ref ? (baseInsert || host.insertBefore).call(host, n, ref) : (baseAppend || host.appendChild).call(host, n);
      ns.forEach(markShadow);
      queueSlotChange();
      return r;
    });
    srMethod('replaceChild', function (n, old) { var ns = inserted(n); var r = (baseReplace || host.replaceChild).call(host, n, old); unmarkShadow(old); ns.forEach(markShadow); queueSlotChange(); return r; });
    srMethod('removeChild', function (n) { var r = (baseRemove || host.removeChild).call(host, n); unmarkShadow(n); queueSlotChange(); return r; });
    srMethod('append', function () {
      var nodes = toNodes(arguments);
      nodes.forEach(function (n) { var ns = inserted(n); (baseAppend || host.appendChild).call(host, n); ns.forEach(markShadow); });
      queueSlotChange();
    });
    srMethod('prepend', function () {
      var nodes = toNodes(arguments), first = shadowKids()[0] || null;
      nodes.forEach(function (n) { var ns = inserted(n); if (first) (baseInsert || host.insertBefore).call(host, n, first); else (baseAppend || host.appendChild).call(host, n); ns.forEach(markShadow); });
      queueSlotChange();
    });
    srMethod('replaceChildren', function () {
      var nodes = toNodes(arguments);
      clearShadow();
      nodes.forEach(function (n) { var ns = inserted(n); (baseAppend || host.appendChild).call(host, n); ns.forEach(markShadow); });
      queueSlotChange();
    });
    srMethod('hasChildNodes', function () { return shadowKids().length > 0; });
    // Listeners on the shadow root are its own: they run when an event passes through the
    // root, with the target already retargeted for that tree.
    Object.defineProperty(sr, '__srl', { value: {}, configurable: true });
    srMethod('addEventListener', function (type, fn, opts) {
      if (!fn) return;
      var capture = opts === true || !!(opts && typeof opts === 'object' && opts.capture);
      var l = sr.__srl[type] = sr.__srl[type] || [];
      for (var i = 0; i < l.length; i++) if (l[i].fn === fn && l[i].capture === capture) return;
      l.push({ fn: fn, capture: capture, once: !!(opts && typeof opts === 'object' && opts.once) });
      if (opts && typeof opts === 'object' && opts.signal && typeof opts.signal.addEventListener === 'function') {
        if (opts.signal.aborted) { l.pop(); return; }
        opts.signal.addEventListener('abort', function () { sr.removeEventListener(type, fn, capture); });
      }
    });
    srMethod('removeEventListener', function (type, fn, opts) {
      var capture = opts === true || !!(opts && typeof opts === 'object' && opts.capture);
      var l = sr.__srl[type]; if (!l) return;
      for (var i = 0; i < l.length; i++) if (l[i].fn === fn && l[i].capture === capture) { l.splice(i, 1); return; }
    });
    srMethod('dispatchEvent', function (event) { return dispatch(sr, event); });
    ['querySelector', 'querySelectorAll', 'getElementsByTagName', 'getElementsByClassName', 'contains'].forEach(function (m) {
      // defineProperty, not assignment: a page polyfill may have made the inherited
      // DocumentFragment.prototype method non-writable, which would silently drop `sr[m] = f`.
      srMethod(m, function () { return host[m].apply(host, arguments); });
    });
    srMethod('getElementById', function (id) { return host.querySelector('#' + (g.CSS && CSS.escape ? CSS.escape(id) : id)); });
    srMethod('getRootNode', function (opts) { return (opts && opts.composed) ? host.getRootNode(opts) : sr; });
    srMethod('cloneNode', function () { throw new g.DOMException('ShadowRoot nodes are not clonable.', 'NotSupportedError'); });
    sr.__clearShadow = clearShadow;
    Object.defineProperty(host, '__shadowRootObj', { value: sr, configurable: true });
    Object.defineProperty(host, 'shadowRoot', { value: mode === 'open' ? sr : null, configurable: true });
    if (preExisting && preExisting.length) {
      for (var k = 0; k < preExisting.length; k++) markShadow(preExisting[k]);
    }
    if (typeof g.__nirvanaMarkShadowHost === 'function') g.__nirvanaMarkShadowHost(host);
    return sr;
  }
  function ensureDeclarativeShadowRoot(host) {
    if (!host || host.nodeType !== 1 || host.__shadowRootObj) return;
    if (typeof g.__nirvanaDeclarativeShadowMode !== 'function') return;
    var mode = g.__nirvanaDeclarativeShadowMode(host);
    if (mode !== 'open' && mode !== 'closed') return;
    var all = typeof g.__nirvanaAllChildren === 'function' ? g.__nirvanaAllChildren(host) : [];
    var shadow = [];
    for (var i = 0; i < all.length; i++) {
      if (typeof g.__nirvanaIsShadowNode === 'function' && g.__nirvanaIsShadowNode(all[i])) shadow.push(all[i]);
    }
    installShadowRoot(host, mode, null, shadow);
  }
  def(EP, 'attachShadow', function (init) {
    var host = this;
    ensureDeclarativeShadowRoot(host);
    var mode = (init && init.mode === 'closed') ? 'closed' : 'open';
    if (host.__shadowRootObj) {
      if (host.__shadowRootObj.__declarative && host.__shadowRootObj.mode === mode) {
        if (host.__shadowRootObj.__clearShadow) host.__shadowRootObj.__clearShadow();
        host.__shadowRootObj.__declarative = false;
        return host.__shadowRootObj;
      }
      throw new g.DOMException('Shadow root cannot be created on a host which already hosts a shadow tree.', 'NotSupportedError');
    }
    return installShadowRoot(host, mode, init, null);
  });
  // ---- ElementInternals (HTML §4.13.7.2): form-associated custom elements take part in
  // form submission (setFormValue) and constraint validation (setValidity).
  var internalsOf = typeof WeakMap === 'function' ? new WeakMap() : null;
  var VALIDITY_FLAGS = ['valueMissing', 'typeMismatch', 'patternMismatch', 'tooLong', 'tooShort',
    'rangeUnderflow', 'rangeOverflow', 'stepMismatch', 'badInput', 'customError'];
  function isFormAssociated(el) {
    var reg = g.customElements, C = reg && typeof reg.get === 'function' ? reg.get(el.localName || el.tagName.toLowerCase()) : null;
    return !!(C && C.formAssociated);
  }
  function ElementInternals() { throw new TypeError('Illegal constructor'); }
  g.ElementInternals = ElementInternals;
  function needFA(st, what) {
    if (!isFormAssociated(st.host)) throw new g.DOMException("Failed to execute '" + what + "' on 'ElementInternals': The target element is not a form-associated custom element.", 'NotSupportedError');
  }
  function faceWillValidate(host) {
    return !host.hasAttribute('disabled') && !host.hasAttribute('readonly') &&
      !(host.closest && (host.closest('datalist') || host.closest('fieldset[disabled]')));
  }
  function faceValid(st) {
    if (!faceWillValidate(st.host)) return true;
    return !VALIDITY_FLAGS.some(function (k) { return st.flags[k]; });
  }
  function faceCheck(st) {
    if (faceValid(st)) return true;
    st.host.dispatchEvent(new g.Event('invalid', { cancelable: true }));
    return false;
  }
  var EIP = ElementInternals.prototype;
  function ist(self) { var st = internalsOf && internalsOf.get(self); if (!st) throw new TypeError('Illegal invocation'); return st; }
  Object.defineProperty(EIP, 'shadowRoot', { get: function () { var h = ist(this).host; return h.shadowRoot || null; }, configurable: true });
  Object.defineProperty(EIP, 'form', { get: function () { var st = ist(this); needFA(st, 'form'); return st.host.closest ? st.host.closest('form') : null; }, configurable: true });
  Object.defineProperty(EIP, 'states', { get: function () { return ist(this).states; }, configurable: true });
  Object.defineProperty(EIP, 'willValidate', { get: function () { var st = ist(this); needFA(st, 'willValidate'); return faceWillValidate(st.host); }, configurable: true });
  Object.defineProperty(EIP, 'validity', { get: function () {
    var st = ist(this); needFA(st, 'validity');
    var o = Object.create(g.ValidityState ? g.ValidityState.prototype : Object.prototype);
    VALIDITY_FLAGS.forEach(function (k) { Object.defineProperty(o, k, { value: !!st.flags[k], enumerable: true }); });
    Object.defineProperty(o, 'valid', { value: faceValid(st), enumerable: true });
    return o;
  }, configurable: true });
  Object.defineProperty(EIP, 'validationMessage', { get: function () { var st = ist(this); needFA(st, 'validationMessage'); return faceValid(st) ? '' : st.message; }, configurable: true });
  Object.defineProperty(EIP, 'labels', { get: function () { var h = ist(this).host; return h.id ? doc.querySelectorAll('label[for="' + h.id + '"]') : []; }, configurable: true });
  EIP.setFormValue = function (value, state) {
    var st = ist(this); needFA(st, 'setFormValue');
    st.value = value; st.state = arguments.length > 1 ? state : value;
  };
  EIP.setValidity = function (flags, message, anchor) {
    var st = ist(this); needFA(st, 'setValidity');
    var f = {}, any = false;
    VALIDITY_FLAGS.forEach(function (k) { f[k] = !!(flags && flags[k]); if (f[k]) any = true; });
    if (any && (message === undefined || String(message) === '')) {
      throw new TypeError("Failed to execute 'setValidity' on 'ElementInternals': The second argument should not be empty if one or more flags in the first argument are true.");
    }
    st.flags = f; st.message = any ? String(message) : ''; st.anchor = anchor || null;
  };
  EIP.checkValidity = function () { var st = ist(this); needFA(st, 'checkValidity'); return faceCheck(st); };
  EIP.reportValidity = function () {
    var st = ist(this); needFA(st, 'reportValidity');
    var ok = faceCheck(st);
    if (!ok) { var t = st.anchor || st.host; if (typeof t.focus === 'function') t.focus(); }
    return ok;
  };
  g.__nirvanaFaceState = function (el) { return internalsOf ? internalsOf.get(el && el.__nirvanaInternals) : null; };
  def(HP, 'attachInternals', function () {
    var host = this;
    if (host.__nirvanaInternals) throw new g.DOMException("Failed to execute 'attachInternals' on 'HTMLElement': ElementInternals for the specified element was already attached.", 'NotSupportedError');
    ensureDeclarativeShadowRoot(host);
    var obj = Object.create(EIP);
    if (internalsOf) internalsOf.set(obj, { host: host, flags: {}, message: '', anchor: null, value: null, state: null, states: new Set() });
    Object.defineProperty(host, '__nirvanaInternals', { value: obj, configurable: true });
    return obj;
  });
  getter(EP, 'shadowRoot', function () {
    ensureDeclarativeShadowRoot(this);
    if (this.hasOwnProperty('shadowRoot')) return this.shadowRoot;
    return null;
  });
  function slotOwnerHost(slot) {
    var p = slot.parentNode;
    while (p) {
      if (p.nodeType === 11 && p.host) return p.host;
      p = p.parentNode;
    }
    return null;
  }
  function slotAssignedNodes(slot, flatten, seen) {
    seen = seen || [];
    if (seen.indexOf(slot) >= 0) return [];
    seen.push(slot);
    var host = slotOwnerHost(slot);
    if (!host) return [];
    ensureDeclarativeShadowRoot(host);
    var name = slot.getAttribute('name') || '';
    var kids = host.childNodes || [];
    var out = [];
    for (var i = 0; i < kids.length; i++) {
      var c = kids[i];
      if (c === slot) continue;
      var matched = c.nodeType === 1 ? ((c.getAttribute('slot') || '') === name) : (c.nodeType === 3 && name === '');
      if (matched) {
        if (flatten && c.tagName === 'SLOT' && typeof c.assignedNodes === 'function') {
          var sub = slotAssignedNodes(c, true, seen);
          for (var j = 0; j < sub.length; j++) out.push(sub[j]);
        } else {
          out.push(c);
        }
      }
    }
    if (out.length === 0 && flatten) {
      var fb = slot.childNodes || [];
      for (var k = 0; k < fb.length; k++) {
        var f = fb[k];
        if (f === slot) continue;
        if (f.tagName === 'SLOT' && typeof f.assignedNodes === 'function') {
          var fsub = slotAssignedNodes(f, true, seen);
          for (var m = 0; m < fsub.length; m++) out.push(fsub[m]);
        } else {
          out.push(f);
        }
      }
    }
    return out;
  }
  if (tagProtos.slot) {
    var SlotP = tagProtos.slot;
    getter(SlotP, 'name', function () { return this.getAttribute('name') || ''; }, function (v) { this.setAttribute('name', v); });
    def(SlotP, 'assignedNodes', function (opts) { return slotAssignedNodes(this, !!(opts && opts.flatten)); });
    def(SlotP, 'assignedElements', function (opts) { return slotAssignedNodes(this, !!(opts && opts.flatten)).filter(function (n) { return n.nodeType === 1; }); });
  }
  function findMatchingSlotIn(node, wantName) {
    if (!node || node.nodeType !== 1) return null;
    if (node.tagName === 'SLOT' && (node.getAttribute('name') || '') === wantName) return node;
    var kids = node.childNodes || [];
    for (var i = 0; i < kids.length; i++) {
      var hit = findMatchingSlotIn(kids[i], wantName);
      if (hit) return hit;
    }
    return null;
  }
  getter(EP, 'assignedSlot', function () {
    var p = this.parentNode;
    if (!p || p.nodeType !== 1) return null;
    ensureDeclarativeShadowRoot(p);
    var sr = p.__shadowRootObj;
    if (!sr || sr.mode !== 'open') return null;
    var want = this.getAttribute('slot') || '';
    var top = sr.childNodes || [];
    for (var i = 0; i < top.length; i++) {
      var hit = findMatchingSlotIn(top[i], want);
      if (hit) return hit;
    }
    return null;
  });
  getter(EP, 'slot', function () { return this.getAttribute('slot') || ''; }, function (v) { this.setAttribute('slot', v); });
  def(EP, 'webkitMatchesSelector', function (s) { return this.matches(s); });
  def(EP, 'msMatchesSelector', function (s) { return this.matches(s); });

  function num(v, d) { var n = parseFloat(v); return isNaN(n) ? d : n; }
  function rect(el) { try { return el.getBoundingClientRect() || {}; } catch (e) { return {}; } }
  // [scrollLeft, scrollTop, clientWidth, clientHeight, scrollWidth, scrollHeight] from
  // layout; the border box when the element has no box metrics yet.
  function metric(el, i) {
    var m = elScrollInfo(el);
    if (m && (m[2] || m[3] || m[4] || m[5])) return m[i];
    var r = rect(el);
    return i === 2 || i === 4 ? num(r.width, 0) : i === 3 || i === 5 ? num(r.height, 0) : 0;
  }
  getter(EP, 'clientWidth', function () { return Math.round(metric(this, 2)); });
  getter(EP, 'clientHeight', function () { return Math.round(metric(this, 3)); });
  // Border widths of a box; inline boxes and boxes without layout report 0 (CSSOM View).
  function borderEdge(el, side) {
    var cs; try { cs = g.getComputedStyle ? g.getComputedStyle(el) : null; } catch (e) { cs = null; }
    if (!cs || cs.display === 'inline' || cs.display === 'none') return 0;
    return num(cs['border' + side + 'Width'], 0);
  }
  getter(EP, 'clientTop', function () { return Math.round(borderEdge(this, 'Top')); });
  getter(EP, 'clientLeft', function () { return Math.round(borderEdge(this, 'Left')); });
  getter(EP, 'scrollWidth', function () { return Math.round(metric(this, 4)); });
  getter(EP, 'scrollHeight', function () { return Math.round(metric(this, 5)); });
  getter(EP, 'scrollTop', function () { return isPageScroller(this) ? g.scrollY : metric(this, 1); },
    function (v) { scrollElementTo(this, NaN, +v || 0); });
  getter(EP, 'scrollLeft', function () { return isPageScroller(this) ? g.scrollX : metric(this, 0); },
    function (v) { scrollElementTo(this, +v || 0, NaN); });
  getter(HP, 'offsetWidth', function () { return Math.round(num(rect(this).width, 0)); });
  getter(HP, 'offsetHeight', function () { return Math.round(num(rect(this).height, 0)); });
  // CSSOM View: the border edge relative to the offsetParent's padding edge; relative to
  // the page when the offsetParent is <body> or none (a fixed box stays viewport-relative).
  function offsetXY(el) {
    var r = rect(el), x = num(r.left, 0), y = num(r.top, 0);
    var p = el.offsetParent;
    if (p && p !== doc.body) {
      // The offsetParent's own scroll does not move its content's offsets.
      var pr = rect(p), ps = elScrollInfo(p) || [0, 0];
      return [x - num(pr.left, 0) - borderEdge(p, 'Left') + num(ps[0], 0),
              y - num(pr.top, 0) - borderEdge(p, 'Top') + num(ps[1], 0)];
    }
    if (!p) {
      var cs; try { cs = g.getComputedStyle ? g.getComputedStyle(el) : null; } catch (e) { cs = null; }
      if (cs && cs.position === 'fixed') return [x, y];
    }
    return [x + (g.scrollX || 0), y + (g.scrollY || 0)];
  }
  getter(HP, 'offsetTop', function () { return Math.round(offsetXY(this)[1]); });
  getter(HP, 'offsetLeft', function () { return Math.round(offsetXY(this)[0]); });
  // Nearest positioned ancestor, a table cell/table, or <body>; null for <body>, <html>,
  // fixed elements and detached nodes, so `while (el = el.offsetParent)` loops end.
  getter(HP, 'offsetParent', function () {
    if (this === doc.body || this === doc.documentElement) return null;
    var cs = function (el) { try { return g.getComputedStyle ? g.getComputedStyle(el) : null; } catch (e) { return null; } };
    var own = cs(this);
    if (own && own.position === 'fixed') return null;
    for (var p = this.parentNode; p; p = p.parentNode) {
      if (p.nodeType !== 1) return p.nodeType === 9 ? (doc.body || null) : null;
      if (p === doc.body) return p;
      var st = cs(p);
      if (st && st.position && st.position !== 'static') return p;
      // A table cell or table is the offsetParent only of statically positioned boxes.
      if ((!own || own.position === 'static') && /^(TD|TH|TABLE)$/.test(p.tagName)) return p;
    }
    return null;
  });

  // Reflected string attributes.
  ['title', 'lang', 'dir', 'alt', 'rel', 'target', 'placeholder', 'accessKey', 'autocomplete', 'enctype',
   'action', 'method', 'download', 'hreflang', 'media', 'sizes', 'srcset', 'poster', 'role', 'crossOrigin',
   'referrerPolicy', 'loading', 'decoding', 'inputMode', 'enterKeyHint', 'pattern', 'min', 'max', 'step',
   'accept', 'label', 'integrity', 'charset', 'content', 'httpEquiv', 'wrap', 'scope', 'headers', 'abbr',
   'kind', 'srclang', 'preload', 'formAction', 'formMethod', 'nonce'].forEach(function (prop) {
    var attr = { accessKey: 'accesskey', crossOrigin: 'crossorigin', referrerPolicy: 'referrerpolicy', inputMode: 'inputmode', enterKeyHint: 'enterkeyhint', httpEquiv: 'http-equiv', formAction: 'formaction', formMethod: 'formmethod' }[prop] || prop.toLowerCase();
    getter(HP, prop, function () { var v = this.getAttribute(attr); return v === null ? '' : v; },
      function (v) { this.setAttribute(attr, String(v)); });
  });
  getter(HP, 'htmlFor', function () { return this.getAttribute('for') || ''; }, function (v) { this.setAttribute('for', v); });
  // Reflected boolean attributes.
  // `hidden` (HTML §6.1): "until-found", or whether the element is hidden.
  getter(HP, 'hidden', function () {
    var v = this.getAttribute('hidden');
    if (v === null) return false;
    return v.toLowerCase() === 'until-found' ? 'until-found' : true;
  }, function (v) {
    if (typeof v === 'string' && v.toLowerCase() === 'until-found') this.setAttribute('hidden', 'until-found');
    else if (v) this.setAttribute('hidden', '');
    else this.removeAttribute('hidden');
  });
  ['disabled', 'selected', 'required', 'readOnly', 'multiple', 'autofocus', 'autoplay', 'controls',
   'loop', 'muted', 'defaultMuted', 'playsInline', 'open', 'async', 'defer', 'noValidate', 'reversed', 'inert',
   'formNoValidate', 'isMap', 'noModule', 'allowFullscreen', 'default', 'indeterminate'].forEach(function (prop) {
    var attr = { readOnly: 'readonly', defaultMuted: 'muted', playsInline: 'playsinline', noValidate: 'novalidate', formNoValidate: 'formnovalidate', isMap: 'ismap', noModule: 'nomodule', allowFullscreen: 'allowfullscreen' }[prop] || prop;
    getter(HP, prop, function () { return this.hasAttribute(attr); },
      function (v) { if (v) this.setAttribute(attr, ''); else this.removeAttribute(attr); });
  });
  // Reflected numeric attributes.
  function protosOf(tags) { return tags.map(function (t) { return tagProtos[t]; }).filter(Boolean); }
  [['tabIndex', 'tabindex', -1, null], ['width', 'width', 0, ['img', 'canvas', 'video', 'iframe', 'embed', 'object', 'input']],
   ['height', 'height', 0, ['img', 'canvas', 'video', 'iframe', 'embed', 'object', 'input']],
   ['maxLength', 'maxlength', -1, ['input', 'textarea']], ['minLength', 'minlength', -1, ['input', 'textarea']],
   ['size', 'size', 20, ['input', 'select']], ['rows', 'rows', 2, ['textarea']], ['cols', 'cols', 20, ['textarea']],
   ['colSpan', 'colspan', 1, ['td', 'th']], ['rowSpan', 'rowspan', 1, ['td', 'th']], ['start', 'start', 1, ['ol']],
   ['span', 'span', 1, ['col', 'colgroup']]].forEach(function (p) {
    (p[3] ? protosOf(p[3]) : [HP]).forEach(function (proto) { getter(proto, p[0], function () {
      var v = parseInt(this.getAttribute(p[1]), 10);
      if (isNaN(v) && (p[0] === 'width' || p[0] === 'height')) {
        var r = rect(this); return Math.round(num(p[0] === 'width' ? r.width : r.height, 0));
      }
      return isNaN(v) ? p[2] : v;
    }, function (v) { this.setAttribute(p[1], String(v)); }); });
  });

  // Event handler attributes (HTML §8.1.8.1): `onclick="..."` is also `el.onclick`, and
  // any dispatch (a tap, `el.click()`, `dispatchEvent`) runs it. Setting the property
  // replaces it; setting the attribute again brings the attribute's code back.
  (function () {
    var NAMES = ['abort', 'auxclick', 'beforeinput', 'beforetoggle', 'blur', 'cancel', 'canplay', 'canplaythrough',
      'change', 'click', 'close', 'contextmenu', 'copy', 'cut', 'dblclick', 'drag', 'dragend', 'dragenter',
      'dragleave', 'dragover', 'dragstart', 'drop', 'durationchange', 'ended', 'error', 'focus', 'focusin',
      'focusout', 'formdata', 'input', 'invalid', 'keydown', 'keypress', 'keyup', 'load', 'loadeddata',
      'loadedmetadata', 'loadstart', 'mousedown', 'mouseenter', 'mouseleave', 'mousemove', 'mouseout',
      'mouseover', 'mouseup', 'paste', 'pause', 'play', 'playing', 'pointercancel', 'pointerdown',
      'pointerenter', 'pointerleave', 'pointermove', 'pointerout', 'pointerover', 'pointerup', 'progress',
      'ratechange', 'reset', 'resize', 'scroll', 'scrollend', 'seeked', 'seeking', 'select', 'selectionchange',
      'slotchange', 'stalled', 'submit', 'suspend', 'timeupdate', 'toggle', 'touchcancel', 'touchend',
      'touchmove', 'touchstart', 'transitionend', 'transitionstart', 'animationstart', 'animationend',
      'animationiteration', 'volumechange', 'waiting', 'wheel'];
    function slot(el) {
      if (!Object.prototype.hasOwnProperty.call(el, '__nirvanaHandlers')) {
        Object.defineProperty(el, '__nirvanaHandlers', { value: Object.create(null), configurable: true });
      }
      return el.__nirvanaHandlers;
    }
    function compile(el, name, code) {
      try { return new Function('event', code); } catch (e) {
        if (g.console) console.error('Bad ' + name + ' attribute: ' + (e && e.message));
        return null;
      }
    }
    var HANDLER_PROTOS = [HP, g.SVGElement && g.SVGElement.prototype, Document.prototype].filter(Boolean);
    NAMES.forEach(function (ev) {
      var name = 'on' + ev;
      // One getter and setter per handler, shared by the three prototypes (made once per
      // page for about 90 handlers, so building them three times showed in page set-up).
      var get = function () {
        // Document has the handlers (GlobalEventHandlers) but no content attributes.
        var code = typeof this.getAttribute === 'function' ? this.getAttribute(name) : null, h = slot(this)[name];
        // A property set after the attribute wins until the attribute changes.
        if (h && h.attr === code) return h.fn;
        if (code == null) return h ? h.fn : null;
        var fn = h && h.compiledFrom === code ? h.fn : compile(this, name, code);
        slot(this)[name] = { fn: fn, attr: code, compiledFrom: code };
        return fn;
      };
      var set = function (fn) {
        slot(this)[name] = { fn: typeof fn === 'function' ? fn : null, attr: typeof this.getAttribute === 'function' ? this.getAttribute(name) : null };
      };
      for (var i = 0; i < HANDLER_PROTOS.length; i++) getter(HANDLER_PROTOS[i], name, get, set);
    });
  })();
  // label.control (HTML §4.10.4): the element named by `for`, or else the first labelable
  // descendant; only labelable elements count.
  (function () {
    var LP = tagProtos.label;
    if (!LP) return;
    function labelable(el) {
      if (!el || el.nodeType !== 1) return false;
      var t = el.localName;
      if (t === 'input') return String(el.type).toLowerCase() !== 'hidden';
      return t === 'button' || t === 'meter' || t === 'output' || t === 'progress' || t === 'select' || t === 'textarea';
    }
    getter(LP, 'control', function () {
      if (this.hasAttribute('for')) {
        var root = this.getRootNode ? this.getRootNode() : g.document;
        var byId = root && typeof root.getElementById === 'function' ? root.getElementById(this.getAttribute('for'))
          : (root && root.querySelector ? root.querySelector('#' + (g.CSS && CSS.escape ? CSS.escape(this.getAttribute('for')) : this.getAttribute('for'))) : null);
        return labelable(byId) ? byId : null;
      }
      var all = this.querySelectorAll('*');
      for (var i = 0; i < all.length; i++) if (labelable(all[i])) return all[i];
      return null;
    });
  })();
  // ---- Tables (HTML §4.9): rows, cells, sections and their insert/delete methods. ----
  (function () {
    var TP = tagProtos.table, SP = tagProtos.tbody, RP = tagProtos.tr, CP = tagProtos.td;
    if (!TP || !SP || !RP || !CP) return;
    var HC = g.HTMLCollection && g.HTMLCollection.prototype;
    function kids(el, names) {
      var out = [];
      for (var c = el.firstElementChild; c; c = c.nextElementSibling) {
        if (names.indexOf(String(c.localName || c.tagName).toLowerCase()) >= 0) out.push(c);
      }
      return out;
    }
    function first(el, name) { return kids(el, [name])[0] || null; }
    function tableRows(t) {
      var out = [];
      kids(t, ['thead']).forEach(function (s) { out.push.apply(out, kids(s, ['tr'])); });
      for (var c = t.firstElementChild; c; c = c.nextElementSibling) {
        var n = String(c.localName).toLowerCase();
        if (n === 'tr') out.push(c);
        else if (n === 'tbody') out.push.apply(out, kids(c, ['tr']));
      }
      kids(t, ['tfoot']).forEach(function (s) { out.push.apply(out, kids(s, ['tr'])); });
      return out;
    }
    function indexError(i) { return new DOMException('Index ' + i + ' is out of range', 'IndexSizeError'); }
    function mk(el, tag) { return (el.ownerDocument || g.document).createElement(tag); }
    function idx(v, dflt) { var n = v === undefined ? dflt : Number(v); n = Math.trunc(n); return isFinite(n) ? n : 0; }

    getter(TP, 'rows', function () { var t = this; return liveList(function () { return tableRows(t); }, HC); });
    getter(TP, 'tBodies', function () { var t = this; return liveList(function () { return kids(t, ['tbody']); }, HC); });
    getter(TP, 'caption', function () { return first(this, 'caption'); }, function (v) {
      var old = first(this, 'caption'); if (old) this.removeChild(old);
      if (v) this.insertBefore(v, this.firstChild);
    });
    getter(TP, 'tHead', function () { return first(this, 'thead'); }, function (v) {
      var old = first(this, 'thead'); if (old) this.removeChild(old);
      if (v) { var before = null; for (var c = this.firstElementChild; c; c = c.nextElementSibling) { var n = c.localName; if (n !== 'caption' && n !== 'colgroup') { before = c; break; } } this.insertBefore(v, before); }
    });
    getter(TP, 'tFoot', function () { return first(this, 'tfoot'); }, function (v) {
      var old = first(this, 'tfoot'); if (old) this.removeChild(old);
      if (v) this.appendChild(v);
    });
    def(TP, 'createCaption', function () { var c = first(this, 'caption'); if (!c) { c = mk(this, 'caption'); this.insertBefore(c, this.firstChild); } return c; });
    def(TP, 'deleteCaption', function () { var c = first(this, 'caption'); if (c) this.removeChild(c); });
    def(TP, 'createTHead', function () { var h = first(this, 'thead'); if (!h) { h = mk(this, 'thead'); this.tHead = h; } return h; });
    def(TP, 'deleteTHead', function () { var h = first(this, 'thead'); if (h) this.removeChild(h); });
    def(TP, 'createTFoot', function () { var f = first(this, 'tfoot'); if (!f) { f = mk(this, 'tfoot'); this.appendChild(f); } return f; });
    def(TP, 'deleteTFoot', function () { var f = first(this, 'tfoot'); if (f) this.removeChild(f); });
    def(TP, 'createTBody', function () {
      var b = mk(this, 'tbody'), bodies = kids(this, ['tbody']), last = bodies[bodies.length - 1];
      this.insertBefore(b, last ? last.nextSibling : null);
      return b;
    });
    def(TP, 'insertRow', function (index) {
      var i = idx(index, -1), rows = tableRows(this), tr = mk(this, 'tr');
      if (i < -1 || i > rows.length) throw indexError(i);
      if (!rows.length) {
        var bodies = kids(this, ['tbody']), body = bodies[bodies.length - 1];
        if (!body) { body = mk(this, 'tbody'); this.appendChild(body); }
        body.appendChild(tr);
      } else if (i === -1 || i === rows.length) {
        rows[rows.length - 1].parentNode.appendChild(tr);
      } else {
        rows[i].parentNode.insertBefore(tr, rows[i]);
      }
      return tr;
    });
    def(TP, 'deleteRow', function (index) {
      var i = idx(index, 0), rows = tableRows(this);
      if (i === -1) { if (rows.length) rows[rows.length - 1].remove(); return; }
      if (i < 0 || i >= rows.length) throw indexError(i);
      rows[i].remove();
    });

    getter(SP, 'rows', function () { var s = this; return liveList(function () { return kids(s, ['tr']); }, HC); });
    def(SP, 'insertRow', function (index) {
      var i = idx(index, -1), rows = kids(this, ['tr']), tr = mk(this, 'tr');
      if (i < -1 || i > rows.length) throw indexError(i);
      this.insertBefore(tr, i === -1 || i === rows.length ? null : rows[i]);
      return tr;
    });
    def(SP, 'deleteRow', function (index) {
      var i = idx(index, 0), rows = kids(this, ['tr']);
      if (i === -1) { if (rows.length) rows[rows.length - 1].remove(); return; }
      if (i < 0 || i >= rows.length) throw indexError(i);
      rows[i].remove();
    });

    getter(RP, 'cells', function () { var r = this; return liveList(function () { return kids(r, ['td', 'th']); }, HC); });
    getter(RP, 'rowIndex', function () {
      var p = this.parentElement, t = p && (p.localName === 'table' ? p : p.parentElement);
      if (!t || t.localName !== 'table' || (p !== t && !/^(thead|tbody|tfoot)$/.test(p.localName))) return -1;
      return tableRows(t).indexOf(this);
    });
    getter(RP, 'sectionRowIndex', function () {
      var p = this.parentElement;
      if (!p) return -1;
      return kids(p, ['tr']).indexOf(this);
    });
    def(RP, 'insertCell', function (index) {
      var i = idx(index, -1), cells = kids(this, ['td', 'th']), td = mk(this, 'td');
      if (i < -1 || i > cells.length) throw indexError(i);
      this.insertBefore(td, i === -1 || i === cells.length ? null : cells[i]);
      return td;
    });
    def(RP, 'deleteCell', function (index) {
      var i = idx(index, 0), cells = kids(this, ['td', 'th']);
      if (i === -1) { if (cells.length) cells[cells.length - 1].remove(); return; }
      if (i < 0 || i >= cells.length) throw indexError(i);
      cells[i].remove();
    });
    getter(CP, 'cellIndex', function () {
      var p = this.parentElement;
      if (!p || p.localName !== 'tr') return -1;
      return kids(p, ['td', 'th']).indexOf(this);
    });
  })();
  // innerText (HTML §3.2.7, "rendered text collection steps"): the text as laid out.
  // Hidden boxes drop out, white space collapses as the box's `white-space` says,
  // `text-transform` applies, `<br>` is a line break, blocks start and end lines, `<p>`
  // leaves a blank line, table cells are tab-separated and rows end lines.
  var BLOCKISH = /^(block|flow-root|flex|grid|list-item|table|table-caption|table-row-group|table-header-group|table-footer-group|-webkit-box)$/;
  function cssOf(el, p) {
    var f = g.__nirvanaComputedStyleProp;
    if (typeof f !== 'function') return '';
    try { var v = f(el, p); return v == null ? '' : String(v); } catch (e) { return ''; }
  }
  function transformText(t, tt) {
    if (tt === 'uppercase') return t.toUpperCase();
    if (tt === 'lowercase') return t.toLowerCase();
    if (tt === 'capitalize') return t.replace(/(^|[^\w'’])(\w)/g, function (m, a, b) { return a + b.toUpperCase(); });
    return t;
  }
  function collectRenderedText(root) {
    if (!root) return '';
    if (root.nodeType === 3) return root.data || '';
    if (root.nodeType !== 1 && root.nodeType !== 11) return '';
    if (typeof g.__nirvanaComputedStyleProp !== 'function' || !root.isConnected || cssOf(root, 'display') === 'none') {
      return root.textContent || '';
    }
    // Items: { s: text, c: collapsible } or { n: required line breaks }.
    var items = [];
    function walk(n, ws, tt, visible) {
      if (n.nodeType === 3) {
        if (!visible) return;
        var t = n.data || '';
        var collapse = !/^(pre|pre-wrap|break-spaces)$/.test(ws);
        if (ws === 'pre-line') t = t.replace(/[ \t]*\n[ \t]*/g, '\n').replace(/[ \t]+/g, ' ');
        else if (collapse) t = t.replace(/[ \t\n\r\f]+/g, ' ');
        if (t) items.push({ s: transformText(t, tt), c: collapse && ws !== 'pre-line' });
        return;
      }
      if (n.nodeType !== 1) return;
      var d = cssOf(n, 'display');
      if (d === 'none') return;
      var vis = cssOf(n, 'visibility');
      var v = vis ? vis === 'visible' : visible;
      var nws = cssOf(n, 'white-space') || ws, ntt = cssOf(n, 'text-transform') || tt;
      var tag = String(n.tagName).toUpperCase();
      if (tag === 'BR') { if (v) items.push({ s: '\n', br: true }); return; }
      var isP = tag === 'P', block = BLOCKISH.test(d);
      if (v) { if (isP) items.push({ n: 2 }); else if (block) items.push({ n: 1 }); }
      var kids = n.childNodes || [];
      for (var i = 0; i < kids.length; i++) walk(kids[i], nws, ntt, v);
      // A hidden box gives only its children's text: no breaks or tabs of its own.
      if (!v) return;
      if (d === 'table-cell') {
        var next = n.nextElementSibling;
        while (next && cssOf(next, 'display') !== 'table-cell') next = next.nextElementSibling;
        if (next) items.push({ s: '\t', c: false });
      } else if (d === 'table-row') {
        items.push({ n: 1 });
      }
      if (isP) items.push({ n: 2 }); else if (block) items.push({ n: 1 });
    }
    var rootWs = cssOf(root, 'white-space') || 'normal', rootTt = cssOf(root, 'text-transform') || 'none';
    var rootVis = cssOf(root, 'visibility');
    var kids = root.childNodes || [];
    for (var k = 0; k < kids.length; k++) walk(kids[k], rootWs, rootTt, rootVis ? rootVis === 'visible' : true);
    // Join: line-break requirements merge to the largest, and are dropped at the ends;
    // collapsible spaces at a line's start or end, or after another space, drop out.
    var out = '', pending = 0, lastCollapsible = false, atLineStart = true;
    function trimEnd() { if (lastCollapsible) out = out.replace(/ +$/, ''); }
    for (var j = 0; j < items.length; j++) {
      var it = items[j];
      if (it.n) { pending = Math.max(pending, it.n); continue; }
      if (it.br) {
        if (pending && out) { trimEnd(); out += '\n'.repeat(pending); }
        pending = 0;
        trimEnd();
        out += '\n'; lastCollapsible = false; atLineStart = true;
        continue;
      }
      var t = it.s;
      if (pending) {
        if (out) { trimEnd(); out += '\n'.repeat(pending); }
        pending = 0; atLineStart = true;
      }
      if (it.c) {
        if (atLineStart || (lastCollapsible && / $/.test(out))) t = t.replace(/^ +/, '');
        if (!t) continue;
      }
      out += t; lastCollapsible = it.c; atLineStart = false;
    }
    trimEnd();
    return out;
  }
  function setRenderedText(el, v) {
    var text = v == null ? '' : String(v);
    while (el.firstChild) el.removeChild(el.firstChild);
    var lines = text.split(/\r\n|\r|\n/);
    var doc = el.ownerDocument || g.document;
    for (var i = 0; i < lines.length; i++) {
      if (i > 0) el.appendChild(doc.createElement('br'));
      if (lines[i]) el.appendChild(doc.createTextNode(lines[i]));
    }
  }
  getter(HP, 'innerText', function () { return collectRenderedText(this); }, function (v) { setRenderedText(this, v); });
  getter(HP, 'outerText', function () { return collectRenderedText(this); }, function (v) {
    var parent = this.parentNode;
    if (!parent) throw new DOMException('outerText needs a parent', 'NoModificationAllowedError');
    var tmp = (this.ownerDocument || g.document).createDocumentFragment();
    var holder = (this.ownerDocument || g.document).createElement('span');
    setRenderedText(holder, v);
    while (holder.firstChild) tmp.appendChild(holder.firstChild);
    parent.replaceChild(tmp, this);
  });
  getter(HP, 'contentEditable', function () { return this.getAttribute('contenteditable') || 'inherit'; }, function (v) { this.setAttribute('contenteditable', v); });
  getter(HP, 'isContentEditable', function () { var v = this.getAttribute('contenteditable'); return v === '' || v === 'true'; });
  getter(HP, 'draggable', function () { return this.getAttribute('draggable') === 'true'; }, function (v) { this.setAttribute('draggable', v ? 'true' : 'false'); });
  getter(HP, 'spellcheck', function () { return this.getAttribute('spellcheck') !== 'false'; }, function (v) { this.setAttribute('spellcheck', v ? 'true' : 'false'); });
  getter(HP, 'translate', function () { return this.getAttribute('translate') !== 'no'; }, function (v) { this.setAttribute('translate', v ? 'yes' : 'no'); });
  getter(HP, 'dataset', function () {
    var el = this;
    function toAttr(prop) { return 'data-' + String(prop).replace(/[A-Z]/g, function (m) { return '-' + m.toLowerCase(); }); }
    function toProp(attr) { return attr.slice(5).replace(/-([a-z])/g, function (_, c) { return c.toUpperCase(); }); }
    return new Proxy({}, {
      get: function (_t, prop) {
        if (typeof prop === 'symbol') return undefined;
        var v = el.getAttribute(toAttr(prop));
        return v === null ? undefined : v;
      },
      set: function (_t, prop, val) {
        if (typeof prop === 'symbol') return true;
        el.setAttribute(toAttr(prop), String(val));
        return true;
      },
      deleteProperty: function (_t, prop) {
        if (typeof prop === 'symbol') return true;
        el.removeAttribute(toAttr(prop));
        return true;
      },
      has: function (_t, prop) {
        return typeof prop === 'string' && el.hasAttribute(toAttr(prop));
      },
      ownKeys: function () {
        var names = (typeof attrNames === 'function' ? attrNames(el) : []) || [];
        var out = [];
        for (var i = 0; i < names.length; i++) if (names[i].indexOf('data-') === 0) out.push(toProp(names[i]));
        return out;
      },
      getOwnPropertyDescriptor: function (_t, prop) {
        if (typeof prop !== 'string' || !el.hasAttribute(toAttr(prop))) return undefined;
        return { configurable: true, enumerable: true, writable: true, value: el.getAttribute(toAttr(prop)) };
      }
    });
  });
  // ---- Focus (HTML §6.6): focus()/blur() move the DOM focus and fire blur/focusout on the
  // old element, then focus/focusin on the new one. Only focusable areas take focus.
  function isFocusable(el) {
    if (!el || el.nodeType !== 1 || !el.isConnected) return false;
    if (el.hasAttribute('disabled') && /^(input|select|textarea|button|fieldset|optgroup|option)$/i.test(el.tagName)) return false;
    if (el.closest && el.closest('[inert]')) return false;
    var t = el.tagName.toLowerCase();
    if (t === 'input') return String(el.getAttribute('type') || '').toLowerCase() !== 'hidden';
    if (/^(select|textarea|button|iframe|summary)$/.test(t)) return true;
    if ((t === 'a' || t === 'area') && el.hasAttribute('href')) return true;
    if (el.hasAttribute('tabindex') && !isNaN(parseInt(el.getAttribute('tabindex'), 10))) return true;
    var ce = el.getAttribute('contenteditable');
    if (ce !== null && String(ce).toLowerCase() !== 'false') return true;
    if (t === 'dialog' || (t === 'video' || t === 'audio') && el.hasAttribute('controls')) return true;
    return false;
  }
  // Events the browser fires itself (focus changes, a form's submit, a checkbox's
  // input/change) are trusted, even when a script call started them.
  function trusted(e) {
    e.isTrusted = true;
    return e;
  }
  function focusEvent(type, bubbles, related) {
    var E = g.FocusEvent || g.Event;
    return trusted(new E(type, { bubbles: bubbles, composed: true, relatedTarget: related || null }));
  }
  function moveFocus(to) {
    var from = typeof g.__nirvanaFocused === 'function' ? g.__nirvanaFocused() : null;
    if (from === to) return;
    if (typeof g.__nirvanaSetFocused === 'function') g.__nirvanaSetFocused(to);
    if (from && from.isConnected !== false) {
      from.dispatchEvent(focusEvent('blur', false, to));
      from.dispatchEvent(focusEvent('focusout', true, to));
    }
    if (to) {
      to.dispatchEvent(focusEvent('focus', false, from));
      to.dispatchEvent(focusEvent('focusin', true, from));
    }
  }
  g.__nirvanaMoveFocus = moveFocus;
  EP.focus = function () {
    var target = this;
    // A focusable descendant of a non-focusable `delegatesFocus` host is not modelled;
    // a non-focusable element simply does not take focus.
    if (!isFocusable(target)) return;
    moveFocus(target);
  };
  EP.blur = function () {
    var cur = typeof g.__nirvanaFocused === 'function' ? g.__nirvanaFocused() : null;
    if (cur === this) moveFocus(null);
  };
  // `el.click()` (HTML §6.4.3): a synthetic click, then the activation behaviour of the
  // nearest element on the path that has one (a checkbox toggles, a label clicks its
  // control, a summary toggles its details, a link navigates, a submit button submits).
  // Taps run the same behaviour in the engine, so this covers script-made clicks only.
  var CLICK_DISABLED = /^(button|input|select|textarea)$/;
  function activationTarget(el) {
    for (var n = el; n && n.nodeType === 1; n = n.parentElement) {
      var t = n.localName;
      if ((t === 'a' || t === 'area') && n.hasAttribute('href')) return n;
      if (t === 'input' || t === 'button' || t === 'label' || t === 'summary') return n;
    }
    return null;
  }
  function checkable(el) {
    if (!el || el.localName !== 'input' || el.disabled) return null;
    var t = String(el.type).toLowerCase();
    return t === 'checkbox' || t === 'radio' ? t : null;
  }
  // Legacy-pre-activation: a checkbox or radio changes before the event, so handlers see
  // the new state; a cancelled click puts it back.
  function preActivate(el) {
    var kind = checkable(el);
    if (!kind) return null;
    if (kind === 'checkbox') {
      var was = el.checked, wasMixed = el.indeterminate;
      el.indeterminate = false;
      el.checked = !was;
      return { changed: true, restore: function () { el.checked = was; el.indeterminate = wasMixed; } };
    }
    if (el.checked) return { changed: false, restore: function () {} };
    var prev = null;
    var name = el.name, root = el.form || el.getRootNode();
    if (name && root && root.querySelectorAll) {
      var group = root.querySelectorAll('input[type=radio]');
      for (var i = 0; i < group.length; i++) if (group[i] !== el && group[i].name === name && group[i].checked && group[i].form === el.form) prev = group[i];
    }
    el.checked = true;
    return { changed: true, restore: function () { if (prev) prev.checked = true; else el.checked = false; } };
  }
  function downloadable(href) {
    var h = String(href);
    if (/^(blob|data):/i.test(h)) return true;
    try { return new URL(h).origin === g.location.origin; } catch (e) { return false; }
  }
  function navigateTo(link) {
    var href = link.href;
    if (!href) return;
    // A `download` link saves the file (same-origin, blob: and data: addresses; a link to
    // another site's file is followed, as in browsers).
    if (link.hasAttribute('download') && typeof g.__nirvanaDownload === 'function' && downloadable(href)) {
      g.__nirvanaDownload(href, link.getAttribute('download') || '');
      return;
    }
    var target = String(link.target || '').toLowerCase();
    if (target === '_blank' && typeof g.open === 'function') { g.open(href, '_blank'); return; }
    var here = String(g.location.href).split('#')[0], hash = href.indexOf('#');
    if (hash >= 0 && href.slice(0, hash) === here) { g.location.hash = href.slice(hash); return; }
    g.location.assign(href);
  }
  function activate(el, origin, pre) {
    var t = el.localName;
    if (t === 'input' || t === 'button') {
      if (el.disabled) return;
      var type = String(el.type).toLowerCase();
      if (checkable(el)) {
        if (pre && pre.changed) {
          el.dispatchEvent(trusted(new g.Event('input', { bubbles: true, composed: true })));
          el.dispatchEvent(trusted(new g.Event('change', { bubbles: true })));
        }
      } else if (type === 'file') {
        requestFileChooser(el);
      } else if ((type === 'submit' || type === 'image') && el.form) {
        el.form.requestSubmit(el);
      } else if (type === 'reset' && el.form) {
        el.form.reset();
      }
      return;
    }
    if (t === 'label') {
      var control = el.control;
      if (control && control !== origin && !(control.contains && control.contains(origin))) control.click();
      return;
    }
    if (t === 'summary') {
      var details = el.parentElement;
      if (details && details.localName === 'details') {
        var firstSummary = null;
        for (var c = details.firstElementChild; c; c = c.nextElementSibling) if (c.localName === 'summary') { firstSummary = c; break; }
        if (firstSummary === el) details.open = !details.open;
      }
      return;
    }
    if (t === 'a' || t === 'area') navigateTo(el);
  }
  def(HP, 'click', function () {
    if (CLICK_DISABLED.test(this.localName) && this.disabled) return;
    if (this.__nirvanaClickInProgress) return;
    Object.defineProperty(this, '__nirvanaClickInProgress', { value: true, configurable: true });
    try {
      var act = activationTarget(this);
      var pre = act ? preActivate(act) : null;
      var e = new g.MouseEvent('click', { bubbles: true, cancelable: true, composed: true, button: 0 });
      if (this.dispatchEvent(e)) { if (act) activate(act, this, pre); }
      else if (pre) pre.restore();
    } finally {
      delete this.__nirvanaClickInProgress;
    }
  });
  function requestFileChooser(el) {
    var active = false;
    try { active = typeof __nirvanaUserActivation === 'function' && !!__nirvanaUserActivation()[0]; } catch (e) {}
    if (active && typeof g.__nirvanaRequestFileChooser === 'function') g.__nirvanaRequestFileChooser(el);
  }
  // FileList (File API §5.2) for `input.files`, cached per chosen set.
  function FileList() { throw new TypeError('Illegal constructor'); }
  FileList.prototype.item = function (i) { return this[i >>> 0] || null; };
  if (typeof Symbol !== 'undefined' && Symbol.iterator) {
    FileList.prototype[Symbol.iterator] = function () { return Array.prototype.slice.call(this)[Symbol.iterator](); };
  }
  g.FileList = FileList;
  function fileListOf(el) {
    var rows = typeof g.__nirvanaInputFiles === 'function' ? g.__nirvanaInputFiles(el) : [];
    var key = rows.map(function (r) { return r[0] + '|' + r[2] + '|' + r[3].byteLength; }).join('/');
    if (el.__fileList && el.__fileListKey === key) return el.__fileList;
    var list = Object.create(FileList.prototype);
    rows.forEach(function (r, i) {
      Object.defineProperty(list, i, { value: new g.File([r[3]], r[0], { type: r[1], lastModified: r[2] }), enumerable: true });
    });
    Object.defineProperty(list, 'length', { value: rows.length });
    Object.defineProperty(el, '__fileList', { value: list, writable: true, configurable: true });
    Object.defineProperty(el, '__fileListKey', { value: key, writable: true, configurable: true });
    return list;
  }
  // Forms and inputs.
  protosOf(['input', 'select', 'textarea', 'button', 'fieldset', 'output', 'label', 'object', 'option', 'legend']).forEach(function (P) {
    getter(P, 'form', function () { return this.closest ? this.closest('form') : null; });
  });
  getter(HP, 'defaultValue', function () { return this.getAttribute('value') || ''; }, function (v) { this.setAttribute('value', v); });
  getter(HP, 'defaultChecked', function () { return this.hasAttribute('checked'); });
  getter(HP, 'labels', function () { return this.id ? doc.querySelectorAll('label[for="' + this.id + '"]') : []; });
  // A textarea's default value is its text content (the native `value` accessor falls back to it).
  protosOf(['textarea']).forEach(function (P) {
    getter(P, 'defaultValue', function () { return this.textContent; }, function (v) { this.textContent = v; });
  });
  // ---- Constraint validation (HTML §4.10.20) ----
  // The validity itself comes from the engine (nirvana_html's constraint validation, which
  // the style engine also uses for :valid and :invalid), so script and CSS agree.
  function ctlTag(el) { return el && el.tagName ? el.tagName.toLowerCase() : ''; }
  function ctlType(el) { return String(el.getAttribute('type') || 'text').toLowerCase(); }
  function ctlValue(el) {
    var v = el.value;
    return v == null ? '' : String(v);
  }
  var FLAGS = ['valueMissing', 'typeMismatch', 'patternMismatch', 'tooLong', 'tooShort',
    'rangeUnderflow', 'rangeOverflow', 'stepMismatch', 'badInput', 'customError'];
  function nativeValidity(el) {
    return typeof g.__nirvanaValidity === 'function' ? g.__nirvanaValidity(el) : null;
  }
  // "Barred from constraint validation" (not a submittable control, disabled, readonly,
  // hidden/reset/button inputs, inside a <datalist>): willValidate is false.
  function willValidate(el) { var r = nativeValidity(el); return !!(r && r[0]); }
  function computeValidity(el) {
    var r = nativeValidity(el), s = {}, any = false;
    for (var i = 0; i < FLAGS.length; i++) { s[FLAGS[i]] = !!(r && r[i + 1]); any = any || s[FLAGS[i]]; }
    s.valid = !any;
    s.message = r ? r[11] : '';
    return s;
  }
  function ValidityState() { throw new TypeError('Illegal constructor'); }
  g.ValidityState = ValidityState;
  function validityObject(el) {
    var s = computeValidity(el), o = Object.create(ValidityState.prototype);
    for (var i = 0; i < FLAGS.length; i++) Object.defineProperty(o, FLAGS[i], { value: s[FLAGS[i]], enumerable: true });
    Object.defineProperty(o, 'valid', { value: s.valid, enumerable: true });
    return o;
  }
  function validationMessage(el) {
    if (!willValidate(el)) return '';
    var s = computeValidity(el);
    if (s.valid) return '';
    if (s.customError) return s.message;
    if (s.valueMissing) {
      var t = ctlTag(el) === 'input' ? ctlType(el) : ctlTag(el);
      if (t === 'checkbox') return 'Please check this box if you want to proceed.';
      if (t === 'radio') return 'Please select one of these options.';
      if (t === 'select') return 'Please select an item in the list.';
      if (t === 'file') return 'Please select a file.';
      return 'Please fill out this field.';
    }
    if (s.typeMismatch) return ctlType(el) === 'email' ? 'Please enter an email address.' : 'Please enter a URL.';
    if (s.patternMismatch) return el.getAttribute('title') ? 'Please match the requested format: ' + el.getAttribute('title') : 'Please match the requested format.';
    if (s.tooLong) return 'Please shorten this text to ' + el.getAttribute('maxlength') + ' characters or less.';
    if (s.tooShort) return 'Please lengthen this text to ' + el.getAttribute('minlength') + ' characters or more.';
    if (s.rangeUnderflow) return 'Value must be greater than or equal to ' + el.getAttribute('min') + '.';
    if (s.rangeOverflow) return 'Value must be less than or equal to ' + el.getAttribute('max') + '.';
    if (s.stepMismatch) return 'Please enter a valid value.';
    return 'Please enter a number.';
  }
  function checkOne(el) {
    if (!willValidate(el) || computeValidity(el).valid) return true;
    el.dispatchEvent(new g.Event('invalid', { cancelable: true }));
    return false;
  }
  function formControls(form) {
    var out = [], els = formEls(form);
    for (var i = 0; i < els.length; i++) out.push(els[i]);
    return out;
  }
  function checkForm(form, report) {
    var ok = true, first = null;
    // A submission attempt (reportValidity, requestSubmit, a submit button) shows every
    // control's validity: :user-invalid applies from then on (HTML §4.10.18.4).
    if (report && typeof g.__nirvanaSetUserValidity === 'function') {
      formControls(form).forEach(function (el) { g.__nirvanaSetUserValidity(el, true); });
    }
    formControls(form).forEach(function (el) {
      if (!checkOne(el)) { ok = false; if (!first) first = el; }
    });
    var all = form.querySelectorAll('*');
    for (var i = 0; i < all.length; i++) {
      var st = all[i].__nirvanaInternals && g.__nirvanaFaceState(all[i]);
      if (st && isFormAssociated(all[i]) && !faceCheck(st)) { ok = false; if (!first) first = st.anchor || all[i]; }
    }
    if (report && first && typeof first.focus === 'function') first.focus();
    return ok;
  }
  getter(HP, 'validity', function () { return validityObject(this); });
  getter(HP, 'validationMessage', function () { return validationMessage(this); });
  getter(HP, 'willValidate', function () { return willValidate(this); });
  def(HP, 'checkValidity', function () { return ctlTag(this) === 'form' ? checkForm(this, false) : checkOne(this); });
  def(HP, 'reportValidity', function () {
    if (ctlTag(this) === 'form') return checkForm(this, true);
    var ok = checkOne(this);
    if (!ok && typeof this.focus === 'function') this.focus();
    return ok;
  });
  def(HP, 'setCustomValidity', function (m) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'setCustomValidity': 1 argument required, but only 0 present.");
    if (typeof g.__nirvanaSetCustomValidity === 'function') g.__nirvanaSetCustomValidity(this, String(m));
  });

  // ---- Text selection on <input> / <textarea> (HTML §4.10.5.2.10) ----
  var selState = typeof WeakMap === 'function' ? new WeakMap() : null;
  function selApplies(el) {
    if (ctlTag(el) === 'textarea') return true;
    return /^(text|search|url|tel|password)$/.test(ctlType(el));
  }
  function selOf(el) {
    var v = ctlValue(el), st = selState && selState.get(el);
    // Changing the value by script puts the caret at the end (the selection resets).
    if (!st || st.v !== v) { st = { v: v, s: v.length, e: v.length, d: 'none' }; if (selState) selState.set(el, st); }
    return st;
  }
  function setSel(el, s, e, d) {
    var st = selOf(el), len = st.v.length;
    s = Math.max(0, Math.min(len, s >>> 0)); e = Math.max(0, Math.min(len, e >>> 0));
    if (s > e) s = e;
    st.s = s; st.e = e; st.d = d === 'forward' || d === 'backward' ? d : 'none';
  }
  function needSel(el, what) {
    if (!selApplies(el)) throw new g.DOMException("Failed to execute '" + what + "': The input element's type ('" + ctlType(el) + "') does not support selection.", 'InvalidStateError');
  }
  function fireSelect(el) {
    setTimeout(function () { el.dispatchEvent(new g.Event('select', { bubbles: true })); }, 0);
  }
  protosOf(['input', 'textarea']).forEach(function (P) {
    getter(P, 'selectionStart', function () { return selApplies(this) ? selOf(this).s : null; },
      function (v) { needSel(this, 'selectionStart'); var st = selOf(this); setSel(this, v, Math.max(+v, st.e), st.d); });
    getter(P, 'selectionEnd', function () { return selApplies(this) ? selOf(this).e : null; },
      function (v) { needSel(this, 'selectionEnd'); var st = selOf(this); setSel(this, st.s, v, st.d); });
    getter(P, 'selectionDirection', function () { return selApplies(this) ? selOf(this).d : null; },
      function (v) { needSel(this, 'selectionDirection'); var st = selOf(this); setSel(this, st.s, st.e, v); });
    def(P, 'select', function () {
      if (!selApplies(this)) return;
      setSel(this, 0, selOf(this).v.length, 'none');
      fireSelect(this);
    });
    def(P, 'setSelectionRange', function (s, e, d) {
      needSel(this, 'setSelectionRange');
      setSel(this, +s, e === undefined ? +s : +e, d);
      fireSelect(this);
    });
    def(P, 'setRangeText', function (rep, start, end, mode) {
      needSel(this, 'setRangeText');
      var st = selOf(this), v = st.v;
      rep = String(rep);
      if (arguments.length < 3) { start = st.s; end = st.e; }
      else {
        start = Math.min(start >>> 0, v.length); end = Math.min(end >>> 0, v.length);
        if (start > end) throw new g.DOMException("Failed to execute 'setRangeText': The provided start value (" + start + ') is larger than the provided end value (' + end + ').', 'IndexSizeError');
      }
      var oldS = st.s, oldE = st.e, nv = v.slice(0, start) + rep + v.slice(end);
      this.value = nv;
      var newEnd = start + rep.length, delta = rep.length - (end - start), s, e;
      mode = String(mode || 'preserve');
      if (mode === 'select') { s = start; e = newEnd; }
      else if (mode === 'start') { s = e = start; }
      else if (mode === 'end') { s = e = newEnd; }
      else {
        s = oldS > end ? oldS + delta : (oldS > start ? start : oldS);
        e = oldE > end ? oldE + delta : (oldE > start ? newEnd : oldE);
      }
      var ns = { v: ctlValue(this), s: s, e: e, d: 'none' };
      if (selState) selState.set(this, ns);
      fireSelect(this);
    });
  });
  // showPicker() (HTML §4.10.5.4 / §4.10.7): needs a tap (transient activation) and a
  // mutable control. A <select> opens the app's picker; the input types the app has no
  // picker for (date, colour, file) open nothing, as the standard allows.
  function showPickerChecks(el) {
    if (el.disabled || (el.readOnly && el.localName === 'input')) throw new g.DOMException('The element is not mutable.', 'InvalidStateError');
    var active = false;
    try { active = typeof __nirvanaUserActivation === 'function' && !!__nirvanaUserActivation()[0]; } catch (e) {}
    if (!active) throw new g.DOMException('showPicker() requires a user gesture.', 'NotAllowedError');
  }
  def(tagProtos.input, 'showPicker', function () {
    showPickerChecks(this);
    var t = String(this.type);
    if (t === 'file') requestFileChooser(this);
    else if (/^(date|time|datetime-local|month|week|color)$/.test(t) && typeof g.__nirvanaRequestValuePicker === 'function') g.__nirvanaRequestValuePicker(this);
  });
  getter(tagProtos.input, 'files', function () { return String(this.type) === 'file' ? fileListOf(this) : null; }, function () {});
  // valueAsNumber / valueAsDate / stepUp / stepDown (HTML §4.10.5.4), computed natively.
  if (typeof g.__nirvanaValueAsNumber === 'function') {
    getter(tagProtos.input, 'valueAsNumber', function () { return g.__nirvanaValueAsNumber(this); },
      function (n) { g.__nirvanaSetValueAsNumber(this, Number(n)); });
    var DATE_TYPES = /^(date|month|week|time)$/;
    getter(tagProtos.input, 'valueAsDate', function () {
      var t = String(this.type);
      if (!DATE_TYPES.test(t)) return null;
      var n = g.__nirvanaValueAsNumber(this);
      if (n !== n) return null;
      if (t === 'month') return new Date(Date.UTC(1970 + Math.floor(n / 12), ((n % 12) + 12) % 12, 1));
      return new Date(n);
    }, function (d) {
      var t = String(this.type);
      if (!DATE_TYPES.test(t)) throw new g.DOMException('This input element does not support Date values.', 'InvalidStateError');
      if (d === null) { this.value = ''; return; }
      if (!(d instanceof Date)) throw new TypeError("Failed to set the 'valueAsDate' property on 'HTMLInputElement': The provided value is not a Date.");
      var ms = d.getTime();
      if (ms !== ms) { this.value = ''; return; }
      if (t === 'month') ms = (d.getUTCFullYear() - 1970) * 12 + d.getUTCMonth();
      else if (t === 'time') ms = ((ms % 86400000) + 86400000) % 86400000;
      g.__nirvanaSetValueAsNumber(this, ms);
    });
    def(tagProtos.input, 'stepUp', function (n) { g.__nirvanaStepInput(this, n === undefined ? 1 : Number(n)); });
    def(tagProtos.input, 'stepDown', function (n) { g.__nirvanaStepInput(this, -(n === undefined ? 1 : Number(n))); });
  }
  def(tagProtos.select, 'showPicker', function () {
    showPickerChecks(this);
    if (typeof g.__nirvanaRequestSelectPicker === 'function') g.__nirvanaRequestSelectPicker(this);
  });
  var FormP = tagProtos.form, SelP = tagProtos.select, DlgP = tagProtos.dialog;
  var LISTED = 'input,select,textarea,button,fieldset,output,object';
  getter(FormP, 'elements', function () {
    var list = this.querySelectorAll(LISTED), form = this;
    // Controls outside the form that name it with form="id" belong to it too (tree order);
    // those inside that name another form do not.
    var doc = this.ownerDocument, outside = this.id && doc && doc.querySelectorAll('[form]');
    if ((outside && outside.length) || this.querySelector('[form]')) {
      var all = doc ? doc.querySelectorAll(LISTED) : list, picked = [];
      for (var k = 0; k < all.length; k++) {
        var c = all[k], fa = c.getAttribute('form');
        if (fa !== null ? (form.id !== '' && fa === form.id) : (c.closest && c.closest('form') === form)) picked.push(c);
      }
      list = picked;
    }
    // HTMLFormControlsCollection: `namedItem(name)` and `elements.name` find a control by id or name.
    if (list && typeof list.namedItem !== 'function') {
      Object.defineProperty(list, 'namedItem', { value: function (n) {
        for (var i = 0; i < list.length; i++) if (list[i].id === n || list[i].getAttribute('name') === n) return list[i];
        return null;
      } });
    }
    for (var i = 0; i < list.length; i++) {
      var key = list[i].getAttribute('name') || list[i].id;
      if (key && !(key in list) && !/^\d+$/.test(key)) Object.defineProperty(list, key, { value: list[i] });
    }
    return list;
  });
  var formElementsDesc = Object.getOwnPropertyDescriptor(FormP, 'elements');
  var formElementsGet = formElementsDesc && formElementsDesc.get ? formElementsDesc.get : function () { return this.elements; };
  function formEls(form) { return formElementsGet.call(form); }
  getter(FormP, 'length', function () { return formEls(this).length; });
  // Named properties of a form (HTML §4.10.3): `form.email` is the control with that id or
  // name, a RadioNodeList when several share it. They hide the prototype's members, as in
  // browsers (a field named "submit" hides form.submit). The engine passes each form's
  // names after the tree changes; lookups are live.
  var formNamesOf = typeof WeakMap === 'function' ? new WeakMap() : null;
  function formNamedItem(form, name) {
    var els = formEls(form), hits = [];
    for (var i = 0; i < els.length; i++) {
      var e = els[i];
      if (e.id === name || e.getAttribute('name') === name) {
        if (!(e.tagName === 'INPUT' && String(e.getAttribute('type') || '').toLowerCase() === 'image')) hits.push(e);
      }
    }
    if (hits.length === 0) return undefined;
    if (hits.length === 1) return hits[0];
    var list = hits.slice();
    Object.defineProperty(list, 'item', { value: function (k) { return list[k] || null; } });
    Object.defineProperty(list, 'value', {
      get: function () {
        for (var j = 0; j < list.length; j++) {
          var r = list[j];
          if (r.tagName === 'INPUT' && String(r.type) === 'radio' && r.checked) return r.getAttribute('value') === null ? 'on' : r.value;
        }
        return '';
      },
      set: function (v) {
        for (var j = 0; j < list.length; j++) {
          var r = list[j];
          if (r.tagName === 'INPUT' && String(r.type) === 'radio' && (r.getAttribute('value') === null ? 'on' : r.value) === String(v)) { r.checked = true; return; }
        }
      }
    });
    return list;
  }
  if (formNamesOf) Object.defineProperty(g, '__nirvanaFormNamesApply', {
    value: function (form, names) {
      var old = formNamesOf.get(form) || [];
      for (var i = 0; i < old.length; i++) {
        if (names.indexOf(old[i]) < 0) {
          var d = Object.getOwnPropertyDescriptor(form, old[i]);
          if (d && d.get && d.get.__nirvanaFormNamed) delete form[old[i]];
        }
      }
      var mine = [];
      names.forEach(function (n) {
        var d = Object.getOwnPropertyDescriptor(form, n);
        // An own property the page set (or a native one) wins; a past name of ours is kept.
        if (d && !(d.get && d.get.__nirvanaFormNamed)) return;
        if (/^\d+$/.test(n)) return;
        mine.push(n);
        if (d) return;
        var get = function () { return formNamedItem(this, n); };
        get.__nirvanaFormNamed = true;
        Object.defineProperty(form, n, {
          get: get,
          set: function (v) { Object.defineProperty(this, n, { value: v, writable: true, configurable: true, enumerable: true }); },
          configurable: true, enumerable: false
        });
      });
      formNamesOf.set(form, mine);
    },
    configurable: false, enumerable: false, writable: false
  });
  // The form data set (HTML "constructing the entry list"), as [name, value] pairs.
  function formEntries(form, submitter) {
    var out = [];
    // Form-associated custom elements submit what they gave setFormValue().
    var all = form.querySelectorAll('*');
    for (var fi = 0; fi < all.length; fi++) {
      var fe = all[fi], fst = fe.__nirvanaInternals && g.__nirvanaFaceState(fe);
      if (!fst || !isFormAssociated(fe) || fe.hasAttribute('disabled')) continue;
      var fname = fe.getAttribute('name'), fv = fst.value;
      if (fv === null || fv === undefined) continue;
      if (g.FormData && fv instanceof g.FormData) { fv.forEach(function (v, k) { out.push([k, String(v)]); }); continue; }
      if (fname) out.push([fname, String(fv)]);
    }
    var els = formEls(form);
    for (var i = 0; i < els.length; i++) {
      var el = els[i], tag = el.tagName.toLowerCase();
      var name = el.getAttribute('name');
      if (!name || el.hasAttribute('disabled')) continue;
      if (el.closest && el.closest('fieldset[disabled]')) continue;
      if (tag === 'button' || tag === 'input' && /^(submit|image|button|reset)$/i.test(el.getAttribute('type') || '')) {
        if (el === submitter && !/^(button|reset)$/i.test(el.getAttribute('type') || '')) out.push([name, el.value || '']);
        continue;
      }
      if (tag === 'input') {
        var type = String(el.getAttribute('type') || 'text').toLowerCase();
        if ((type === 'checkbox' || type === 'radio') && !el.checked) continue;
        // Each chosen file, or one empty file when none was chosen.
        if (type === 'file') {
          var files = el.files;
          if (!files || !files.length) out.push([name, new g.File([], '', { type: 'application/octet-stream' })]);
          else for (var fj = 0; fj < files.length; fj++) out.push([name, files[fj]]);
          continue;
        }
        out.push([name, (type === 'checkbox' || type === 'radio') ? (el.getAttribute('value') === null ? 'on' : el.value) : String(el.value == null ? '' : el.value)]);
      } else if (tag === 'select') {
        var chosen = el.selectedOptions;
        for (var j = 0; j < chosen.length; j++) if (!chosen[j].disabled) out.push([name, chosen[j].value]);
      } else if (tag === 'textarea') {
        out.push([name, String(el.value == null ? el.textContent : el.value)]);
      }
    }
    return out;
  }
  g.__nirvanaFormEntries = formEntries;
  // The engine's tap path submits `method=dialog` forms here.
  g.__nirvanaDialogSubmit = function (form, submitter) {
    var dlg = form.closest && form.closest('dialog');
    if (dlg && typeof dlg.close === 'function') dlg.close(submitter && submitter.value !== undefined ? submitter.value : undefined);
  };
  // Submits `form` (HTML "form submission algorithm"): GET forms navigate to the action
  // URL with the entries as its query; `method=dialog` closes the dialog.
  function submitForm(form, submitter) {
    var attr = function (n) { return submitter && submitter.hasAttribute && submitter.hasAttribute('form' + n) ? submitter.getAttribute('form' + n) : form.getAttribute(n); };
    var method = String(attr('method') || 'get').toLowerCase();
    if (method === 'dialog') {
      var dlg = form.closest && form.closest('dialog');
      if (dlg && typeof dlg.close === 'function') dlg.close(submitter && submitter.value !== undefined ? submitter.value : undefined);
      return;
    }
    var action = attr('action');
    var url;
    try { url = new g.URL(action ? action : g.location.href, g.location.href); } catch (e) { return; }
    if (url.protocol === 'javascript:') return;
    if (method === 'post') {
      var enctype = String(attr('enctype') || 'application/x-www-form-urlencoded').toLowerCase();
      if (typeof g.__nirvanaSubmitPost === 'function') g.__nirvanaSubmitPost(url.href, enctype, formEntries(form, submitter));
      return;
    }
    // In a query a file stands for its name.
    url.search = new g.URLSearchParams(formEntries(form, submitter).map(function (e) {
      return [e[0], g.File && e[1] instanceof g.File ? e[1].name : String(e[1])];
    })).toString();
    g.location.assign(url.href);
  }
  // Typing from the on-screen keyboard. The engine calls these around each edit it makes
  // to the focused field: `keydown` (an IME's key, 229 "Unidentified", as Chrome on
  // Android sends), a cancelable `beforeinput`, then after the edit `input` and `keyup`.
  function userKey(type, key, code, keyCode) {
    var e = new g.KeyboardEvent(type, { key: key, code: code, keyCode: keyCode, charCode: type === 'keypress' ? keyCode : 0, bubbles: true, cancelable: true, composed: true });
    e.isTrusted = true;
    return e;
  }
  function userInput(type, inputType, data, composing) {
    var e = new g.InputEvent(type, { inputType: inputType, data: data, isComposing: !!composing, bubbles: true, cancelable: type === 'beforeinput', composed: true });
    e.isTrusted = true;
    return e;
  }
  // A focus change the user made (a tap, the keyboard closing). A text field left with a
  // value other than the one it had when it took focus gets `change` first (HTML
  // §4.10.5.5: the user commits the value when the control loses focus).
  var committed = { el: null, value: null };
  function textControl(el) {
    if (!el) return false;
    if (el.localName === 'textarea') return true;
    return el.localName === 'input' && !/^(checkbox|radio|file|button|submit|reset|image|hidden|range|color)$/.test(String(el.type).toLowerCase());
  }
  function commitValue(el) {
    if (el && el === committed.el && textControl(el) && el.value !== committed.value) {
      committed.value = el.value;
      var e = new g.Event('change', { bubbles: true });
      e.isTrusted = true;
      el.dispatchEvent(e);
    }
  }
  g.__nirvanaUserFocus = function (to) {
    var from = typeof g.__nirvanaFocused === 'function' ? g.__nirvanaFocused() : null;
    if (from === to) return;
    commitValue(from);
    moveFocus(to);
    committed.el = to;
    committed.value = textControl(to) ? to.value : null;
  };
  // `composing` is "1" while the keyboard is still composing the word (the underlined
  // word of a predictive keyboard).
  g.__nirvanaBeforeUserEdit = function (el, inputType, data, composing) {
    el.dispatchEvent(userKey('keydown', 'Unidentified', '', 229));
    return el.dispatchEvent(userInput('beforeinput', inputType, data, composing));
  };
  g.__nirvanaAfterUserEdit = function (el, inputType, data, composing) {
    el.dispatchEvent(userInput('input', inputType, data, composing));
    el.dispatchEvent(userKey('keyup', 'Unidentified', '', 229));
  };
  // compositionstart / compositionupdate / compositionend around a composed word.
  g.__nirvanaUserComposition = function (el, type, data) {
    var e = new g.CompositionEvent(type, { data: data || '', bubbles: true, cancelable: type === 'compositionstart', composed: true });
    e.isTrusted = true;
    el.dispatchEvent(e);
  };
  // The keyboard's Enter / Go / Search key. In a single-line field it submits the form
  // (HTML §4.10.21.2 implicit submission): a click on the form's default button, or,
  // with no submit button, a submission when the field is the form's only one that
  // blocks it. Returns "newline" for a textarea, "submit" when the form was submitted
  // (or its button clicked), otherwise "none".
  var blocksImplicit = /^(text|search|url|tel|email|password|date|month|week|time|datetime-local|number)$/;
  g.__nirvanaUserEnter = function (el) {
    var go = el.dispatchEvent(userKey('keydown', 'Enter', 'Enter', 13));
    if (go) go = el.dispatchEvent(userKey('keypress', 'Enter', 'Enter', 13));
    var result = 'none';
    if (go && el.localName === 'textarea') {
      result = 'newline';
    } else if (go && el.localName === 'input' && el.form) {
      // Enter commits the value, as leaving the field does.
      commitValue(el);
      var form = el.form, list = form.elements, button = null, blocking = 0;
      for (var i = 0; i < list.length; i++) {
        var c = list[i], t = String(c.type || '').toLowerCase();
        if (!button && ((c.localName === 'button' && t === 'submit') || (c.localName === 'input' && (t === 'submit' || t === 'image')))) button = c;
        if (c.localName === 'input' && blocksImplicit.test(t)) blocking++;
      }
      if (button) {
        if (!button.disabled) { button.click(); result = 'submit'; }
      } else if (blocking === 1) {
        form.requestSubmit();
        result = 'submit';
      }
    }
    el.dispatchEvent(userKey('keyup', 'Enter', 'Enter', 13));
    return result;
  };
  def(FormP, 'submit', function () { submitForm(this, null); });
  def(FormP, 'requestSubmit', function (submitter) {
    if (submitter != null && submitter.form !== this && !(submitter.closest && submitter.closest('form') === this)) {
      throw new g.DOMException("Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not owned by this form element.", 'NotFoundError');
    }
    // Interactive validation first, unless the form or the submitter opts out.
    var skip = this.hasAttribute('novalidate') || (submitter && submitter.hasAttribute && submitter.hasAttribute('formnovalidate'));
    if (!skip && !checkForm(this, true)) return;
    var ev = trusted(new g.SubmitEvent('submit', { bubbles: true, cancelable: true, submitter: submitter || null }));
    if (this.dispatchEvent(ev) !== false && !ev.defaultPrevented) submitForm(this, submitter || null);
  });
  // HTML "reset a form": a cancelable `reset` event, then every control goes back to its
  // default value / checkedness and its selection resets.
  def(FormP, 'reset', function () {
    if (!this.dispatchEvent(new g.Event('reset', { bubbles: true, cancelable: true }))) return;
    formControls(this).forEach(function (el) {
      if (typeof el.__nirvanaResetControl === 'function') el.__nirvanaResetControl();
      if (selState) selState['delete'](el);
    });
  });
  // Selectedness lives in the engine (`selected` is only the default, `defaultSelected`).
  var selOpts = g.__nirvanaSelectOptions, selSelected = g.__nirvanaSelectedOptions;
  var optGet = g.__nirvanaOptionSelected, optSet = g.__nirvanaSetOptionSelected;
  function listOf(arr) {
    if (typeof g.__nirvanaStaticList === 'function') return g.__nirvanaStaticList(arr);
    arr.item = function (i) { return this[i] || null; };
    return arr;
  }
  function optionsOf(sel) { return typeof selOpts === 'function' ? selOpts(sel) : Array.prototype.slice.call(sel.querySelectorAll('option')); }
  getter(SelP, 'options', function () {
    var arr = optionsOf(this);
    arr.item = function (i) { return this[i] || null; };
    arr.namedItem = function (n) { for (var i = 0; i < this.length; i++) if (this[i].id === n || this[i].getAttribute('name') === n) return this[i]; return null; };
    var self = this;
    arr.add = function (o, b) { self.add(o, b); };
    arr.remove = function (i) { self.remove(i); };
    Object.defineProperty(arr, 'selectedIndex', { get: function () { return self.selectedIndex; }, set: function (v) { self.selectedIndex = v; } });
    return arr;
  });
  getter(SelP, 'length', function () { return optionsOf(this).length; });
  getter(SelP, 'selectedIndex', function () {
    var o = optionsOf(this), s = typeof selSelected === 'function' ? selSelected(this) : [];
    if (!s.length) return -1;
    return o.indexOf(s[0]);
  }, function (idx) {
    var o = optionsOf(this);
    idx = +idx;
    for (var i = 0; i < o.length; i++) if (typeof optSet === 'function') optSet(o[i], false);
    if (idx >= 0 && idx < o.length && typeof optSet === 'function') optSet(o[idx], true);
  });
  getter(SelP, 'selectedOptions', function () { return listOf(typeof selSelected === 'function' ? selSelected(this) : []); });
  getter(SelP, 'type', function () { return this.hasAttribute('multiple') ? 'select-multiple' : 'select-one'; });
  def(SelP, 'remove', function (i) {
    if (arguments.length === 0) { if (this.parentNode) this.parentNode.removeChild(this); return; }
    var o = optionsOf(this)[i | 0];
    if (o && o.parentNode) o.parentNode.removeChild(o);
  });
  var OptP = tagProtos.option;
  if (OptP) {
    getter(OptP, 'selected', function () { return typeof optGet === 'function' ? optGet(this) : this.hasAttribute('selected'); },
      function (v) { if (typeof optSet === 'function') optSet(this, !!v); });
    getter(OptP, 'defaultSelected', function () { return this.hasAttribute('selected'); },
      function (v) { if (v) this.setAttribute('selected', ''); else this.removeAttribute('selected'); });
    getter(OptP, 'index', function () {
      var p = this.parentNode;
      if (p && p.tagName === 'OPTGROUP') p = p.parentNode;
      if (!p || p.tagName !== 'SELECT') return 0;
      return optionsOf(p).indexOf(this);
    });
    getter(OptP, 'text', function () { return String(this.textContent).replace(/\s+/g, ' ').trim(); },
      function (v) { this.textContent = v; });
    getter(OptP, 'label', function () { var l = this.getAttribute('label'); return l !== null ? l : this.text; },
      function (v) { this.setAttribute('label', v); });
  }
  def(SelP, 'add', function (opt, before) { if (before && before.parentNode === this) this.insertBefore(opt, before); else this.appendChild(opt); });
  def(SelP, 'item', function (i) { return this.options[i] || null; });
  ['a', 'title'].forEach(function (t) {
    getter(tagProtos[t], 'text', function () { return this.textContent; }, function (v) { this.textContent = v; });
  });
  // Dialogs and popovers (HTML §4.11.4, §6.12). The top layer lives in the engine, so
  // `:modal` and `:popover-open` match and the boxes paint above the whole page.
  var tlAdd = g.__nirvanaTopLayerAdd, tlRemove = g.__nirvanaTopLayerRemove;
  var tlState = g.__nirvanaTopLayerState, tlList = g.__nirvanaTopLayerList;
  function stateOf(el) { return typeof tlState === 'function' ? tlState(el) : 0; }
  function invalidState(msg) { return new g.DOMException(msg, 'InvalidStateError'); }
  function later(fn) { if (typeof g.setTimeout === 'function') g.setTimeout(fn, 0); else fn(); }
  function ToggleEvent(type, init) {
    var e = new g.Event(type, init);
    e.oldState = init && init.oldState !== undefined ? String(init.oldState) : '';
    e.newState = init && init.newState !== undefined ? String(init.newState) : '';
    return e;
  }
  if (!g.ToggleEvent) g.ToggleEvent = ToggleEvent;
  var dialogFocusBack = typeof WeakMap === 'function' ? new WeakMap() : null;
  function dialogFocus(dlg) {
    var target = dlg.querySelector('[autofocus]');
    if (!target) {
      var all = dlg.querySelectorAll('button, input, select, textarea, a[href], [tabindex]');
      for (var i = 0; i < all.length; i++) if (!all[i].disabled) { target = all[i]; break; }
    }
    if (target && typeof target.focus === 'function') target.focus();
    else if (document.activeElement && document.activeElement.blur) document.activeElement.blur();
  }
  def(DlgP, 'show', function () {
    if (this.hasAttribute('open')) {
      if (stateOf(this) === 1) throw invalidState('The dialog is already open as a modal dialog.');
      return;
    }
    this.setAttribute('open', '');
    dialogFocus(this);
  });
  def(DlgP, 'showModal', function () {
    if (this.hasAttribute('open')) {
      if (stateOf(this) === 1) return;
      throw invalidState('The dialog is already open as a non-modal dialog.');
    }
    if (!this.isConnected) throw invalidState('The dialog is not in a document.');
    if (stateOf(this) === 2) throw invalidState('The dialog is already open as a popover.');
    if (dialogFocusBack) dialogFocusBack.set(this, document.activeElement);
    this.setAttribute('open', '');
    if (typeof tlAdd === 'function') tlAdd(this, true);
    dialogFocus(this);
  });
  def(DlgP, 'close', function (v) {
    if (!this.hasAttribute('open')) return;
    this.removeAttribute('open');
    var wasModal = typeof tlRemove === 'function' && tlRemove(this);
    if (v !== undefined) this.returnValue = v;
    if (wasModal && dialogFocusBack) {
      var back = dialogFocusBack.get(this);
      dialogFocusBack.delete(this);
      if (back && back.isConnected && typeof back.focus === 'function') back.focus();
    }
    var self = this;
    later(function () { self.dispatchEvent(new g.Event('close')); });
  });
  def(DlgP, 'requestClose', function (v) {
    if (!this.hasAttribute('open')) return;
    if (this.dispatchEvent(new g.Event('cancel', { cancelable: true }))) this.close(v);
  });
  getter(DlgP, 'returnValue', function () { return this.__nirvanaReturnValue === undefined ? '' : this.__nirvanaReturnValue; },
    function (v) { this.__nirvanaReturnValue = String(v); });
  getter(DlgP, 'open', function () { return this.hasAttribute('open'); },
    function (v) { if (v) this.setAttribute('open', ''); else this.close(); });

  function popoverKind(el) {
    var v = el.getAttribute('popover');
    if (v === null) return null;
    v = v.toLowerCase();
    return v === '' || v === 'auto' ? 'auto' : v === 'hint' ? 'hint' : 'manual';
  }
  function openPopovers(kind) {
    var list = typeof tlList === 'function' ? tlList() : [], out = [];
    for (var i = 0; i < list.length; i++) if (!list[i][1] && (!kind || popoverKind(list[i][0]) === kind)) out.push(list[i][0]);
    return out;
  }
  function firePopoverToggle(el, oldState, newState) {
    later(function () { el.dispatchEvent(new g.ToggleEvent('toggle', { oldState: oldState, newState: newState })); });
  }
  function hidePopover(el, fireEvents) {
    if (stateOf(el) !== 2) return;
    if (fireEvents) el.dispatchEvent(new g.ToggleEvent('beforetoggle', { oldState: 'open', newState: 'closed' }));
    if (stateOf(el) !== 2) return;
    tlRemove(el);
    if (fireEvents) firePopoverToggle(el, 'open', 'closed');
  }
  // Hides the open auto popovers that are not `keep` or one of its DOM ancestors.
  function hideAutoPopoversExcept(keep) {
    var open = openPopovers('auto');
    for (var i = open.length - 1; i >= 0; i--) {
      if (keep && open[i].contains(keep)) continue;
      hidePopover(open[i], true);
    }
  }
  def(HP, 'showPopover', function () {
    var kind = popoverKind(this);
    if (!kind) throw new g.DOMException('Not supported on elements without a popover attribute.', 'NotSupportedError');
    if (stateOf(this) === 2) return;
    if (!this.isConnected) throw invalidState('The popover is not in a document.');
    if (this.localName === 'dialog' && this.hasAttribute('open')) throw invalidState('The dialog is already open.');
    var ok = this.dispatchEvent(new g.ToggleEvent('beforetoggle', { cancelable: true, oldState: 'closed', newState: 'open' }));
    if (!ok || stateOf(this) === 2 || !this.isConnected) return;
    if (kind === 'auto') hideAutoPopoversExcept(this);
    tlAdd(this, false);
    firePopoverToggle(this, 'closed', 'open');
  });
  def(HP, 'hidePopover', function () {
    if (!popoverKind(this)) throw new g.DOMException('Not supported on elements without a popover attribute.', 'NotSupportedError');
    hidePopover(this, true);
  });
  def(HP, 'togglePopover', function (force) {
    if (typeof force === 'object' && force !== null) force = force.force;
    var open = stateOf(this) === 2;
    if (force === undefined ? open : !force) { if (open) this.hidePopover(); }
    else if (!open) this.showPopover();
    return stateOf(this) === 2;
  });
  getter(HP, 'popover', function () { return popoverKind(this); },
    function (v) { if (v === null) this.removeAttribute('popover'); else this.setAttribute('popover', v); });
  getter(HP, 'popoverTargetElement', function () {
    var id = this.getAttribute('popovertarget');
    return id ? document.getElementById(id) : null;
  }, function (el) { if (el && el.id) this.setAttribute('popovertarget', el.id); else this.removeAttribute('popovertarget'); });
  getter(HP, 'popoverTargetAction', function () {
    var a = (this.getAttribute('popovertargetaction') || '').toLowerCase();
    return a === 'show' || a === 'hide' ? a : 'toggle';
  }, function (v) { this.setAttribute('popovertargetaction', v); });
  // `popovertarget` buttons (HTML §6.12.3) and light dismiss of auto popovers: a tap
  // outside every open auto popover closes them.
  if (typeof document !== 'undefined' && document.addEventListener) {
    document.addEventListener('click', function (e) {
      if (e.defaultPrevented) return;
      var t = e.target;
      var btn = t && t.closest ? t.closest('button[popovertarget], input[popovertarget]') : null;
      if (!btn || btn.disabled) return;
      if (btn.localName === 'input' && !/^(button|submit|reset|image)$/i.test(btn.type)) return;
      var target = btn.popoverTargetElement;
      if (!target || !popoverKind(target)) return;
      var action = btn.popoverTargetAction, open = stateOf(target) === 2;
      if (action === 'toggle' ? open : action === 'hide') { if (open) target.hidePopover(); }
      else if (!open) target.showPopover();
    });
    document.addEventListener('pointerdown', function (e) {
      var t = e.target, open = openPopovers('auto');
      if (!open.length) return;
      for (var i = 0; i < open.length; i++) if (open[i].contains(t)) { hideAutoPopoversExcept(open[i]); return; }
      var inv = t && t.closest ? t.closest('[popovertarget]') : null;
      if (inv) return;
      hideAutoPopoversExcept(null);
    }, true);
  }
  // Media elements: state, playback, MSE and text tracks live in media_prelude.js.
  // Images.
  var IP = g.HTMLImageElement.prototype;
  // An image is complete when it has no source, has loaded, or failed (HTML §4.8.4.3);
  // its natural size is 0 until it has loaded.
  function imgNatural(el) {
    try { return typeof __nirvanaImgNatural === 'function' ? __nirvanaImgNatural(el) : null; } catch (e) { return null; }
  }
  function imgBroken(el) {
    try { return typeof __nirvanaImgBroken === 'function' && __nirvanaImgBroken(el); } catch (e) { return false; }
  }
  function imgHasSource(el) { return !!(el.getAttribute('src') || el.getAttribute('srcset')); }
  getter(IP, 'complete', function () { return !imgHasSource(this) || !!imgNatural(this) || imgBroken(this); });
  getter(IP, 'naturalWidth', function () { var n = imgNatural(this); return n ? Math.round(n[0]) : 0; });
  getter(IP, 'naturalHeight', function () { var n = imgNatural(this); return n ? Math.round(n[1]) : 0; });
  getter(IP, 'currentSrc', function () { return this.src || ''; });
  // decode() settles when the image has loaded (resolve) or failed (EncodingError).
  def(IP, 'decode', function () {
    var img = this;
    return new Promise(function (resolve, reject) {
      function fail() { reject(new g.DOMException('The source image cannot be decoded.', 'EncodingError')); }
      if (!imgHasSource(img) || imgBroken(img)) return fail();
      if (imgNatural(img)) return resolve();
      img.addEventListener('load', function () { resolve(); }, { once: true });
      img.addEventListener('error', fail, { once: true });
    });
  });
  // Canvas: the 2D context lives in canvas_prelude.js.
  var CP = g.HTMLCanvasElement.prototype;
  def(CP, 'toBlob', function (cb) { if (typeof cb === 'function') setTimeout(function () { cb(null); }, 0); });
  // Templates: backed by a real DocumentFragment in DomHandle so cloneNode(true) preserves nested templates.
  var TP = g.HTMLTemplateElement.prototype;
  var tplContentNative = g.__nirvanaTemplateContent;
  getter(TP, 'content', function () {
    if (typeof tplContentNative === 'function') return tplContentNative(this);
    if (!this.__tplContent) {
      var f = doc.createDocumentFragment();
      var kids = Array.prototype.slice.call(this.childNodes || []);
      for (var i = 0; i < kids.length; i++) f.appendChild(kids[i].cloneNode(true));
      Object.defineProperty(this, '__tplContent', { value: f, writable: true, configurable: true, enumerable: false });
    }
    return this.__tplContent;
  });
  // Same-origin about:blank / srcdoc iframes expose a detached document for
  // feature-detection and polyfills (e.g. es-module-shims writing importMapTest).
  var FP = g.HTMLIFrameElement.prototype;
  function ensureIframeDoc(frame) {
    if (!frame.__iframeDoc) {
      var markup = frame.getAttribute ? (frame.getAttribute('srcdoc') || '') : '';
      var d = detachedDocument(markup);
      var buf = '';
      d.open = function () { buf = ''; return d; };
      d.write = function () { for (var i = 0; i < arguments.length; i++) buf += String(arguments[i]); };
      d.writeln = function () { for (var i = 0; i < arguments.length; i++) buf += String(arguments[i]); buf += '\n'; };
      d.close = function () {
        if (buf) {
          var next = detachedDocument(buf);
          if (d.head && next.head) d.head.innerHTML = next.head.innerHTML;
          if (d.body && next.body) d.body.innerHTML = next.body.innerHTML;
          buf = '';
        }
      };
      var w = {
        document: d, top: g.top || g, parent: g,
        location: { href: 'about:blank', origin: 'null', protocol: 'about:', pathname: 'blank', search: '', hash: '' },
        navigator: g.navigator,
        addEventListener: function () {}, removeEventListener: function () {},
        postMessage: function () {},
        getComputedStyle: g.getComputedStyle
      };
      w.window = w; w.self = w;
      d.defaultView = w;
      Object.defineProperty(frame, '__iframeDoc', { value: d, writable: true, configurable: true, enumerable: false });
      Object.defineProperty(frame, '__iframeWin', { value: w, writable: true, configurable: true, enumerable: false });
    }
    return frame.__iframeDoc;
  }
  getter(FP, 'srcdoc', function () { return this.getAttribute ? (this.getAttribute('srcdoc') || '') : ''; }, function (v) {
    var html = String(v);
    if (this.setAttribute) this.setAttribute('srcdoc', html);
    this.__iframeDoc = null;
    ensureIframeDoc(this);
    var self = this;
    if (typeof g.setTimeout === 'function') {
      g.setTimeout(function () {
        if (typeof self.onload === 'function') self.onload({ type: 'load', target: self });
        else if (typeof self.dispatchEvent === 'function') self.dispatchEvent(new g.Event('load'));
      }, 0);
    }
  });
  getter(FP, 'contentDocument', function () { return ensureIframeDoc(this); });
  getter(FP, 'contentWindow', function () { ensureIframeDoc(this); return this.__iframeWin; });
  // Links and anchors expose URL parts.
  ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin'].forEach(function (part) {
    getter(g.HTMLAnchorElement.prototype, part, function () {
      try { return new URL(this.href, g.location.href)[part]; } catch (e) { return ''; }
    });
  });
  var SP = g.HTMLScriptElement.prototype;
  getter(SP, 'text', function () { return this.textContent; }, function (v) { this.textContent = v; });
  g.HTMLScriptElement.supports = function (type) {
    var t = String(type || '').toLowerCase();
    return t === 'classic' || t === 'module' || t === 'importmap';
  };
  // `style.sheet` and `link.sheet` are CSSOM style sheets (webapi/cssom_prelude.js).
  getter(g.HTMLStyleElement.prototype, 'sheet', function () {
    return typeof g.__nirvanaStyleSheetFor === 'function' ? g.__nirvanaStyleSheetFor(this) : null;
  });
  // `style.disabled` (and its sheet's `disabled`) takes the sheet out of the cascade
  // (CSSOM §6.1); theme switchers and print previews toggle it. The engine reads the
  // internal marker attribute when it gathers the page's style sheets.
  getter(g.HTMLStyleElement.prototype, 'disabled', function () { return this.hasAttribute('nirvana-sheet-disabled'); },
    function (v) { if (v) this.setAttribute('nirvana-sheet-disabled', ''); else this.removeAttribute('nirvana-sheet-disabled'); });
  getter(g.HTMLLinkElement.prototype, 'sheet', function () {
    return typeof g.__nirvanaLinkSheetFor === 'function' ? g.__nirvanaLinkSheetFor(this) : null;
  });
  function makeRelList(el, supported) {
    var list = {
      supports: function (t) { return supported.indexOf(String(t).toLowerCase()) >= 0; },
      contains: function (t) { return String(el.getAttribute('rel') || '').toLowerCase().split(/\s+/).indexOf(String(t).toLowerCase()) >= 0; },
      add: function (t) { if (!this.contains(t)) el.setAttribute('rel', (el.getAttribute('rel') ? el.getAttribute('rel') + ' ' : '') + t); },
      remove: function (t) { var v = String(el.getAttribute('rel') || '').split(/\s+/).filter(function (x) { return x && x.toLowerCase() !== String(t).toLowerCase(); }).join(' '); el.setAttribute('rel', v); },
      toggle: function (t) { if (this.contains(t)) { this.remove(t); return false; } this.add(t); return true; },
      toString: function () { return el.getAttribute('rel') || ''; }
    };
    getter(list, 'value', function () { return el.getAttribute('rel') || ''; });
    return list;
  }
  getter(g.HTMLLinkElement.prototype, 'relList', function () { return makeRelList(this, ['stylesheet', 'preload', 'modulepreload', 'icon', 'prefetch', 'dns-prefetch', 'preconnect']); });
  getter(g.HTMLAnchorElement.prototype, 'relList', function () { return makeRelList(this, ['noopener', 'noreferrer', 'nofollow']); });

  // ---- Document -------------------------------------------------------------------------
  if (doc) {
    try { Object.setPrototypeOf(doc, g.HTMLDocument.prototype); } catch (e) {}
    // The Rust bindings define the document's native methods (querySelector, createElement,
    // ...) on this object; as in browsers they belong on Document.prototype so pages can
    // wrap them. A same-named fallback on HTMLDocument.prototype would shadow them: drop it.
    (function () {
      var DP = g.Document.prototype, HDP = g.HTMLDocument.prototype;
      var own = Object.getOwnPropertyNames(doc);
      for (var i = 0; i < own.length; i++) {
        var desc = Object.getOwnPropertyDescriptor(doc, own[i]);
        if (!desc || desc.enumerable || typeof desc.value !== 'function') continue;
        Object.defineProperty(DP, own[i], desc);
        if (HDP !== DP && Object.prototype.hasOwnProperty.call(HDP, own[i])) { try { delete HDP[own[i]]; } catch (e) {} }
        try { delete doc[own[i]]; } catch (e) {}
      }
    })();
    var D = doc;
    function dget(name, get) { if (!(name in D)) Object.defineProperty(D, name, { get: get, configurable: true }); }
    function dval(name, v) { if (!(name in D)) Object.defineProperty(D, name, { value: v, writable: true, configurable: true }); }
    dval('currentScript', null);
    dget('visibilityState', function () { return 'visible'; });
    dget('hidden', function () { return false; });
    dget('webkitHidden', function () { return false; });
    dget('scrollingElement', function () { return D.documentElement; });
    // The focused element (HTML §6.6.4), else the body.
    dget('activeElement', function () {
      var f = typeof g.__nirvanaFocused === 'function' ? g.__nirvanaFocused() : null;
      return f && f.isConnected !== false ? f : (D.body || D.documentElement);
    });
    dget('forms', function () { return D.querySelectorAll('form'); });
    dget('images', function () { return D.querySelectorAll('img'); });
    dget('links', function () { return D.querySelectorAll('a[href],area[href]'); });
    dget('scripts', function () { return D.querySelectorAll('script'); });
    dget('embeds', function () { return D.querySelectorAll('embed'); });
    dget('plugins', function () { return []; });
    dget('anchors', function () { return D.querySelectorAll('a[name]'); });
    var docSheets = null;
    dget('styleSheets', function () {
      if (!docSheets) docSheets = typeof g.__nirvanaDocSheets === 'function' ? g.__nirvanaDocSheets(D) : [];
      return docSheets;
    });
    dget('URL', function () { return String(g.location.href); });
    dget('documentURI', function () { return String(g.location.href); });
    dget('domain', function () { return String(g.location.hostname); });
    dget('baseURI', function () { var b = D.querySelector('base[href]'); return b ? new URL(b.getAttribute('href'), g.location.href).href : String(g.location.href); });
    // The document's children come from the tree; the doctype (a script object here)
    // stands first when there is one.
    function docKids(elementsOnly) {
      var kids = typeof g.__nirvanaDocChildren === 'function' ? g.__nirvanaDocChildren() : [D.documentElement];
      var out = [];
      if (!elementsOnly && D.doctype) out.push(D.doctype);
      for (var i = 0; i < kids.length; i++) if (kids[i] && (!elementsOnly || kids[i].nodeType === 1)) out.push(kids[i]);
      Object.defineProperty(out, 'item', { value: function (n) { return this[n >>> 0] || null; } });
      return out;
    }
    // These always stand for the document's own children: the Node accessors that the
    // prototype chain offers read the native node links, which have no doctype and (for the
    // document) no element children, so `document.firstElementChild` read as null.
    function dkid(name, get) { Object.defineProperty(D, name, { get: get, configurable: true }); }
    dkid('firstElementChild', function () { var k = docKids(true); return k.length ? k[0] : null; });
    dkid('lastElementChild', function () { var k = docKids(true); return k.length ? k[k.length - 1] : null; });
    dkid('childElementCount', function () { return docKids(true).length; });
    dkid('children', function () { return docKids(true); });
    dkid('childNodes', function () { return docKids(false); });
    dkid('firstChild', function () { var k = docKids(false); return k.length ? k[0] : null; });
    dkid('lastChild', function () { var k = docKids(false); return k.length ? k[k.length - 1] : null; });
    dget('parentNode', function () { return null; });
    dget('ownerDocument', function () { return null; });
    dval('referrer', '');
    dval('characterSet', 'UTF-8');
    dval('charset', 'UTF-8');
    dval('inputEncoding', 'UTF-8');
    dval('contentType', 'text/html');
    dval('compatMode', 'CSS1Compat');
    dval('designMode', 'off');
    dval('dir', '');
    dget('fullscreenEnabled', function () { return typeof g.__nirvanaFullscreenEnter === 'function'; });
    dget('webkitFullscreenEnabled', function () { return typeof g.__nirvanaFullscreenEnter === 'function'; });
    var fsEl = function () { return typeof g.__nirvanaFullscreenElement === 'function' ? g.__nirvanaFullscreenElement() : null; };
    dget('fullscreenElement', fsEl);
    dget('webkitFullscreenElement', fsEl);
    dget('webkitCurrentFullScreenElement', fsEl);
    dget('fullscreen', function () { return fsEl() !== null; });
    dget('webkitIsFullScreen', function () { return fsEl() !== null; });
    dval('pictureInPictureEnabled', false);
    dval('pointerLockElement', null);
    dval('adoptedStyleSheets', []);
    // The document timeline: its time is the page's clock (performance.now()).
    dval('timeline', { get currentTime() { return typeof performance !== 'undefined' ? performance.now() : 0; } });
    dval('lastModified', new Date().toLocaleString());
    dval('doctype', makeDocType('html', '', ''));
    // The document's doctype is its first child: it has the document as parent and the
    // next child (usually <html>) as its next sibling.
    (function (dt) {
      if (!dt) return;
      Object.defineProperty(dt, 'parentNode', { get: function () { return D.doctype === dt ? D : null; }, configurable: true });
      Object.defineProperty(dt, 'nextSibling', { get: function () { if (D.doctype !== dt) return null; var k = docKids(false); return k[1] || null; }, configurable: true });
      Object.defineProperty(dt, 'previousSibling', { get: function () { return null; }, configurable: true });
    })(D.doctype);
    dval('implementation', {
      hasFeature: function () { return true; },
      // Never hand back the live document: scripts write into these freely
      // (jQuery's startup sets `createHTMLDocument('').body.innerHTML`).
      createHTMLDocument: function (title) { return detachedDocument('', title); },
      createDocument: function (ns, qualifiedName, dt) {
        // DOM §4.5.1: always an XMLDocument, typed by the namespace of its element.
        var ct = ns === 'http://www.w3.org/1999/xhtml' ? 'application/xhtml+xml' : ns === 'http://www.w3.org/2000/svg' ? 'image/svg+xml' : 'application/xml';
        var d = detachedDocument('', undefined, ct, true);
        if (dt) d.doctype = dt;
        if (qualifiedName) {
          try {
            var qn = String(qualifiedName);
            var root = d.createElement(qn.indexOf(':') >= 0 ? qn.split(':')[1] : qn);
            d.documentElement = root; d.body = root; d.firstChild = root; d.lastChild = root; d.childNodes = [root];
          } catch (_) {}
        }
        return d;
      },
      createDocumentType: function (qualifiedName, publicId, systemId) {
        return makeDocType(qualifiedName, publicId, systemId);
      }
    });
    dval('fonts', typeof g.__nirvanaDocumentFonts === 'function' ? g.__nirvanaDocumentFonts(D) : (function () {
      var f = { status: 'loaded', size: 0, onloadingdone: null,
        load: function () { return Promise.resolve([]); }, check: function () { return true; },
        add: function () { return f; }, delete: function () { return false; }, clear: function () {},
        forEach: function () {}, has: function () { return false; }, values: function () { return [][Symbol.iterator](); },
        addEventListener: function () {}, removeEventListener: function () {} };
      f.ready = Promise.resolve(f);
      return f;
    })());
    dval('hasFocus', function () { return true; });
    dval('getElementsByName', function (n) { return D.querySelectorAll('[name="' + String(n).replace(/"/g, '\\"') + '"]'); });
    // DOM §4.5 createEvent: only the legacy interface names it lists; anything else throws.
    var CREATE_EVENT = {
      beforeunloadevent: 'BeforeUnloadEvent', compositionevent: 'CompositionEvent', customevent: 'CustomEvent',
      devicemotionevent: 'DeviceMotionEvent', deviceorientationevent: 'DeviceOrientationEvent', dragevent: 'DragEvent',
      event: 'Event', events: 'Event', focusevent: 'FocusEvent', hashchangeevent: 'HashChangeEvent', htmlevents: 'Event',
      keyboardevent: 'KeyboardEvent', messageevent: 'MessageEvent', mouseevent: 'MouseEvent', mouseevents: 'MouseEvent',
      storageevent: 'StorageEvent', svgevents: 'Event', textevent: 'TextEvent', touchevent: 'TouchEvent',
      uievent: 'UIEvent', uievents: 'UIEvent'
    };
    dval('createEvent', function createEvent(type) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'createEvent' on 'Document': 1 argument required, but only 0 present.");
      var key = String(type).replace(/[A-Z]/g, function (c) { return c.toLowerCase(); });
      var name = Object.prototype.hasOwnProperty.call(CREATE_EVENT, key) ? CREATE_EVENT[key] : null;
      if (!name) throw new g.DOMException("The provided event type ('" + String(type) + "') is invalid.", 'NotSupportedError');
      var C = typeof g[name] === 'function' ? g[name] : null;
      if (!C) throw new g.DOMException("The provided event type ('" + String(type) + "') is invalid.", 'NotSupportedError');
      return new C('');
    });
    if (typeof D.createElement === 'function') {
      var _origCreateElement = D.createElement;
      D.createElement = function createElement(tag, opts) {
        var el = _origCreateElement.call(this, tag, opts);
        if (el && typeof tag === 'string' && tag.indexOf('-') >= 0 && typeof g.__nirvanaUpgradeCustomElement === 'function') {
          g.__nirvanaUpgradeCustomElement(el);
        }
        return el;
      };
    }
    dval('createElementNS', D.createElementNS || function (_ns, tag) { return D.createElement(tag); });
    dval('createAttribute', function createAttribute(n) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'createAttribute' on 'Document': 1 argument required, but only 0 present.");
      n = String(n);
      if (!/^[^\t\n\f\r \u0000\/=>]+$/.test(n)) throw new g.DOMException("'" + n + "' is not a valid attribute name.", 'InvalidCharacterError');
      return g.__nirvanaMakeAttr(null, n.replace(/[A-Z]/g, function (c) { return c.toLowerCase(); }));
    });
    // createProcessingInstruction and createCDATASection live on Document.prototype
    // (range_prelude.js) and make real tree nodes.
    dval('createRange', function () { return new g.Range(); });
    dval('createTreeWalker', function (root, whatToShow, filter) { return makeWalker(root, whatToShow, filter); });
    dval('createNodeIterator', function (root, whatToShow, filter) {
      var w = makeWalker(root, whatToShow, filter, true), fresh = true;
      return { root: root, whatToShow: w.whatToShow, filter: w.filter, get referenceNode() { return w.currentNode; }, nextNode: function () { if (fresh) { fresh = false; if (w._accepts(root)) return root; } return w.nextNode(); }, previousNode: function () { var p = w.previousNode(); if (!p && !fresh && w.currentNode === root) { fresh = true; if (w._accepts(root)) return root; } return p; }, detach: function () {} };
    });
    dval('importNode', function (n, deep) { return n.cloneNode(!!deep); });
    dval('adoptNode', function (n) { if (n.parentNode) n.parentNode.removeChild(n); return n; });
    // CSSOM View 5.1: hit testing on the painted page. Hits are retargeted against the
    // scope asking (the document, or a shadow root): a node inside a shadow tree the scope
    // cannot see is reported as that tree's host, one level out at a time.
    function retargetTo(el, scope) {
      for (var i = 0; el && i < 64; i++) {
        var root = el.getRootNode ? el.getRootNode() : D;
        if (!root || root === scope || root === D || !root.host) return el;
        el = root.host;
      }
      return el;
    }
    function pointArg(v, method, owner) {
      var n = Number(v);
      // WebIDL `double`: NaN and the infinities are a TypeError, not a miss.
      if (!isFinite(n)) throw new TypeError("Failed to execute '" + method + "' on '" + owner + "': The provided double value is non-finite.");
      return n;
    }
    function pointHits(x, y, scope) {
      var vp = g.__nirvanaViewport ? g.__nirvanaViewport() : [g.innerWidth, g.innerHeight];
      // Points outside the viewport hit nothing.
      if (!(x >= 0 && y >= 0 && x <= vp[0] && y <= vp[1])) return [];
      var raw = g.__nirvanaHitTest ? g.__nirvanaHitTest(x, y) : [], out = [];
      for (var i = 0; i < raw.length; i++) {
        var el = retargetTo(raw[i], scope);
        if (el && out.indexOf(el) < 0) out.push(el);
      }
      // The root element is under every point of the viewport.
      var html = D.documentElement;
      if (html && out.indexOf(html) < 0) out.push(html);
      return out;
    }
    function pointMethods(target, owner, scopeOf) {
      function def(name, fn) {
        try { Object.defineProperty(target, name, { value: fn, writable: true, configurable: true, enumerable: true }); } catch (e) {}
      }
      def('elementFromPoint', function elementFromPoint(x, y) {
        if (arguments.length < 2) throw new TypeError("Failed to execute 'elementFromPoint' on '" + owner + "': 2 arguments required, but only " + arguments.length + " present.");
        x = pointArg(x, 'elementFromPoint', owner); y = pointArg(y, 'elementFromPoint', owner);
        var hits = pointHits(x, y, scopeOf(this));
        return hits.length ? hits[0] : null;
      });
      def('elementsFromPoint', function elementsFromPoint(x, y) {
        if (arguments.length < 2) throw new TypeError("Failed to execute 'elementsFromPoint' on '" + owner + "': 2 arguments required, but only " + arguments.length + " present.");
        x = pointArg(x, 'elementsFromPoint', owner); y = pointArg(y, 'elementsFromPoint', owner);
        return pointHits(x, y, scopeOf(this));
      });
    }
    // On the prototypes, so `document.elementFromPoint` is inherited (assert_inherits) and
    // a shadow root asks with itself as the scope.
    if (g.Document && g.Document.prototype) pointMethods(g.Document.prototype, 'Document', function () { return D; });
    else pointMethods(D, 'Document', function () { return D; });
    if (g.ShadowRoot && g.ShadowRoot.prototype) {
      pointMethods(g.ShadowRoot.prototype, 'ShadowRoot', function (sr) { return sr && sr.host ? sr : D; });
    }
    dval('caretRangeFromPoint', function () { return null; });
    dval('getSelection', function () { return g.getSelection(); });
    // Editing commands run in the DOM's rich-text editor at the document selection, then
    // the editing host gets an `input` event (HTML Editing APIs).
    function editHost() {
      var sel = g.getSelection ? g.getSelection() : null, n = sel && sel.rangeCount ? sel.getRangeAt(0).startContainer : null;
      while (n && !(n.nodeType === 1 && n.hasAttribute && n.hasAttribute('contenteditable'))) n = n.parentNode;
      return n;
    }
    // The Input Events `inputType` each command reports.
    var INPUT_TYPES = {
      bold: 'formatBold', italic: 'formatItalic', underline: 'formatUnderline', strikethrough: 'formatStrikeThrough',
      superscript: 'formatSuperscript', subscript: 'formatSubscript', indent: 'formatIndent', outdent: 'formatOutdent',
      justifyleft: 'formatJustifyLeft', justifycenter: 'formatJustifyCenter', justifyright: 'formatJustifyRight',
      justifyfull: 'formatJustifyFull', removeformat: 'formatRemove', forecolor: 'formatFontColor',
      backcolor: 'formatBackColor', hilitecolor: 'formatBackColor', fontname: 'formatFontName',
      createlink: 'insertLink', insertorderedlist: 'insertOrderedList', insertunorderedlist: 'insertUnorderedList',
      insertparagraph: 'insertParagraph', insertlinebreak: 'insertLineBreak', delete: 'deleteContentBackward',
      forwarddelete: 'deleteContentForward', inserthorizontalrule: 'insertHorizontalRule',
      undo: 'historyUndo', redo: 'historyRedo'
    };
    function inputTypeFor(name) { return INPUT_TYPES[name.toLowerCase()] || 'insertText'; }
    // copy/cut: a `copy`/`cut` event the page can fill (clipboardData.setData) or cancel,
    // then the selected text (or what the page set) goes to the device clipboard. Needs a
    // recent tap, as in browsers; paste is never allowed from script.
    function clipboardCommand(kind) {
      var sel = g.getSelection ? g.getSelection() : null, ae = D.activeElement, text = '';
      if (ae && (ae.tagName === 'TEXTAREA' || ae.tagName === 'INPUT') && typeof ae.selectionStart === 'number') {
        text = String(ae.value).slice(ae.selectionStart, ae.selectionEnd);
      } else if (sel) text = String(sel);
      var data = {}, types = [];
      var dt = {
        setData: function (t, v) { t = String(t).toLowerCase(); if (t === 'text') t = 'text/plain'; if (!(t in data)) types.push(t); data[t] = String(v); },
        getData: function (t) { t = String(t).toLowerCase(); if (t === 'text') t = 'text/plain'; return data[t] || ''; },
        clearData: function () { data = {}; types.length = 0; },
        get types() { return types.slice(); }, items: [], files: []
      };
      var target = ae && ae !== D.body ? ae : (sel && sel.anchorNode ? (sel.anchorNode.nodeType === 1 ? sel.anchorNode : sel.anchorNode.parentNode) : D.body);
      var ev = new (g.ClipboardEvent || g.Event)(kind, { bubbles: true, cancelable: true, composed: true });
      try { Object.defineProperty(ev, 'clipboardData', { value: dt }); } catch (e) {}
      var proceed = target ? target.dispatchEvent(ev) : true;
      var out = proceed ? text : (data['text/plain'] !== undefined ? data['text/plain'] : null);
      if (out === null || !clipWriteCmd(out)) return false;
      if (kind === 'cut' && proceed && text && typeof g.__nirvanaExecCommand === 'function') g.__nirvanaExecCommand('delete', false, null);
      return true;
    }
    function clipWriteCmd(t) { return typeof g.__nirvanaClipboardWrite === 'function' && g.__nirvanaClipboardWrite(String(t)); }
    dval('execCommand', function (name, showUI, value) {
      var lname = String(name).toLowerCase();
      if (lname === 'copy' || lname === 'cut') return clipboardCommand(lname);
      if (lname === 'paste') return false;
      if (typeof g.__nirvanaExecCommand !== 'function') return false;
      var host = editHost();
      var ok = g.__nirvanaExecCommand(String(name), !!showUI, value === undefined ? null : String(value));
      if (ok && (host = host || editHost())) {
        var E = g.InputEvent || g.Event;
        host.dispatchEvent(new E('input', { bubbles: true, inputType: inputTypeFor(String(name)) }));
      }
      return ok;
    });
    dval('queryCommandSupported', function (n) {
      if (/^(copy|cut|paste)$/i.test(String(n))) return true;
      return typeof g.__nirvanaCommandSupported === 'function' && g.__nirvanaCommandSupported(String(n));
    });
    dval('queryCommandEnabled', function (n) {
      // copy and cut work during a tap; paste never from script.
      if (/^(copy|cut)$/i.test(String(n))) return !!(g.navigator && g.navigator.userActivation && g.navigator.userActivation.isActive);
      if (/^paste$/i.test(String(n))) return false;
      return typeof g.__nirvanaCommandEnabled === 'function' && g.__nirvanaCommandEnabled(String(n));
    });
    dval('queryCommandState', function (n) { return typeof g.__nirvanaCommandState === 'function' && g.__nirvanaCommandState(String(n)); });
    dval('queryCommandValue', function (n) { return typeof g.__nirvanaCommandValue === 'function' ? g.__nirvanaCommandValue(String(n)) : ''; });
    dval('queryCommandIndeterm', function () { return false; });
    dval('open', function () { return D; });
    dval('close', function () {});
    dval('write', function () {
      // Late document.write: append the markup to the body instead of replacing the page.
      var html = Array.prototype.join.call(arguments, '');
      if (!D.body || !html) return;
      var tpl = D.createElement('body');
      tpl.innerHTML = html;
      g.__nirvanaRunnableScripts(tpl);
      while (tpl.firstChild) D.body.appendChild(tpl.firstChild);
    });
    dval('writeln', function () { D.write(Array.prototype.join.call(arguments, '') + '\n'); });
    var exitFullscreen = function () {
      var left = typeof g.__nirvanaFullscreenExit === 'function' ? g.__nirvanaFullscreenExit() : null;
      if (!left) return Promise.reject(new TypeError("Failed to execute 'exitFullscreen' on 'Document': Document not active"));
      return fireFullscreenChange(left);
    };
    dval('exitFullscreen', exitFullscreen);
    dval('webkitExitFullscreen', exitFullscreen);
    dval('webkitCancelFullScreen', exitFullscreen);
    dval('startViewTransition', function (cb) {
      var p = Promise.resolve().then(function () { if (typeof cb === 'function') return cb(); });
      return { finished: p, ready: p, updateCallbackDone: p, skipTransition: function () {} };
    });
    dval('dispatchEvent', function (e) { return dispatch(D, e); });
    dval('contains', function (n) { return !!n && (n === D || (n.isConnected === true)); });
    dval('hasChildNodes', function () { return true; });
    dval('append', function () {});
    dval('prepend', function () {});
  }

  // The host points document.currentScript at each classic script while it runs.
  Object.defineProperty(g, '__nirvanaSetCurrentScript', {
    value: function (index) {
      var all = doc.querySelectorAll('script'), k = 0;
      for (var i = 0; i < all.length; i++) {
        var t = String(all[i].getAttribute('type') || '').toLowerCase().split(';')[0].trim();
        if (t && !/^(text|application)\/(x-)?(java|ecma|j|live)script$/.test(t)) continue;
        if (k === index) { doc.currentScript = all[i]; return; }
        k++;
      }
      doc.currentScript = null;
    },
    enumerable: false
  });

  // A document-like object over a detached <html> tree (createHTMLDocument, DOMParser).
  var XML_ENT = { lt: '<', gt: '>', amp: '&', quot: '"', apos: "'" };
  function xmlText(t) {
    return t.indexOf('&') < 0 ? t : t.replace(/&(#x[0-9a-fA-F]+|#[0-9]+|[A-Za-z]+);/g, function (m, e) {
      if (e[0] === '#') {
        var cp = e[1] === 'x' || e[1] === 'X' ? parseInt(e.slice(2), 16) : parseInt(e.slice(1), 10);
        return cp > 0 && cp <= 0x10FFFF ? String.fromCodePoint(cp) : m;
      }
      return XML_ENT[e] !== undefined ? XML_ENT[e] : m;
    });
  }
  // A small non-validating XML 1.0 parser: elements, attributes, namespaces, text,
  // CDATA and comments; the prolog, doctype and processing instructions are skipped.
  function parseXmlRoot(src) {
    var i = 0, n = src.length, stack = [], scopes = [{ '': null, xml: 'http://www.w3.org/XML/1998/namespace' }], root = null;
    function fail(why) {
      var e = doc.createElementNS('http://www.w3.org/1999/xhtml', 'parsererror');
      e.textContent = 'XML parse error: ' + why;
      return e;
    }
    var nameRe = /[^\s\/>=]+/y, attrRe = /\s*([^\s\/>=]+)\s*=\s*("([^"]*)"|'([^']*)')/y, wsRe = /\s*/y;
    while (i < n) {
      var lt = src.indexOf('<', i);
      if (lt < 0) lt = n;
      if (lt > i) {
        var text = src.slice(i, lt);
        if (stack.length) stack[stack.length - 1].appendChild(doc.createTextNode(xmlText(text)));
        else if (/\S/.test(text)) return fail('text outside the root element');
        i = lt;
        continue;
      }
      if (src.startsWith('<!--', i)) {
        var ce = src.indexOf('-->', i + 4);
        if (ce < 0) return fail('unclosed comment');
        if (stack.length) stack[stack.length - 1].appendChild(doc.createComment(src.slice(i + 4, ce)));
        i = ce + 3;
      } else if (src.startsWith('<![CDATA[', i)) {
        var de = src.indexOf(']]>', i + 9);
        if (de < 0) return fail('unclosed CDATA section');
        if (!stack.length) return fail('CDATA outside the root element');
        var data = src.slice(i + 9, de), top = stack[stack.length - 1];
        top.appendChild(typeof g.__nirvanaCreateCDataChecked === 'function' ? g.__nirvanaCreateCDataChecked(data) : doc.createTextNode(data));
        i = de + 3;
      } else if (src.startsWith('<?', i)) {
        var pe = src.indexOf('?>', i + 2);
        if (pe < 0) return fail('unclosed processing instruction');
        i = pe + 2;
      } else if (src.startsWith('<!', i)) {
        // DOCTYPE, with an internal subset in brackets.
        var depth = 0, j = i + 2;
        for (; j < n; j++) {
          var ch = src[j];
          if (ch === '[') depth++;
          else if (ch === ']') depth--;
          else if (ch === '>' && depth <= 0) break;
        }
        i = j + 1;
      } else if (src[i + 1] === '/') {
        var ge = src.indexOf('>', i + 2);
        if (ge < 0) return fail('unclosed end tag');
        var endName = src.slice(i + 2, ge).trim(), open = stack.pop();
        scopes.pop();
        if (!open || open.tagName !== endName) return fail('end tag </' + endName + '> does not match');
        i = ge + 1;
      } else {
        nameRe.lastIndex = i + 1;
        var m = nameRe.exec(src);
        if (!m) return fail('bad start tag');
        var qname = m[0], attrs = [];
        i = nameRe.lastIndex;
        for (;;) {
          attrRe.lastIndex = i;
          var a = attrRe.exec(src);
          if (!a) break;
          attrs.push([a[1], xmlText(a[3] !== undefined ? a[3] : a[4])]);
          i = attrRe.lastIndex;
        }
        wsRe.lastIndex = i; wsRe.exec(src); i = wsRe.lastIndex;
        var selfClose = src[i] === '/';
        if (selfClose) i++;
        if (src[i] !== '>') return fail('bad attribute in <' + qname + '>');
        i++;
        var scope = Object.create(scopes[scopes.length - 1]);
        attrs.forEach(function (at) {
          if (at[0] === 'xmlns') scope[''] = at[1] || null;
          else if (at[0].indexOf('xmlns:') === 0) scope[at[0].slice(6)] = at[1];
        });
        var colon = qname.indexOf(':'), prefix = colon > 0 ? qname.slice(0, colon) : '';
        var ns = scope[prefix];
        if (prefix && ns === undefined) return fail('unbound prefix ' + prefix);
        var el = doc.createElementNS(ns || null, qname);
        attrs.forEach(function (at) {
          var an = at[0], ac = an.indexOf(':');
          if (an === 'xmlns' || an.indexOf('xmlns:') === 0) {
            if (el.setAttributeNS) { try { el.setAttributeNS('http://www.w3.org/2000/xmlns/', an, at[1]); return; } catch (e) {} }
          } else if (ac > 0 && el.setAttributeNS && scope[an.slice(0, ac)]) {
            try { el.setAttributeNS(scope[an.slice(0, ac)], an, at[1]); return; } catch (e) {}
          }
          el.setAttribute(an, at[1]);
        });
        if (stack.length) stack[stack.length - 1].appendChild(el);
        else if (root) return fail('more than one root element');
        else root = el;
        if (!selfClose) { stack.push(el); scopes.push(scope); }
      }
    }
    if (stack.length) return fail('unclosed <' + stack[stack.length - 1].tagName + '>');
    return root || fail('no root element');
  }

  function detachedDocument(markup, title, contentType, xmlDocument) {
    var ct = String(contentType || 'text/html');
    var isXml = !!xmlDocument || (/(xml|svg)/i.test(ct) && !/html/i.test(ct));
    var root, head = null, body = null;
    if (xmlDocument && !markup) {
      // An empty XML document: no element until a script appends one.
      root = null;
    } else if (isXml && markup) {
      // XML keeps names as written and puts elements in the namespaces their xmlns
      // attributes give (a DASH manifest's <Period> in urn:mpeg:dash:schema:mpd:2011),
      // which dash.js and other XML readers go by. Malformed XML gives <parsererror>.
      root = parseXmlRoot(String(markup));
      body = root;
    } else {
      root = doc.createElement('html');
      head = doc.createElement('head');
      body = doc.createElement('body');
      root.appendChild(head); root.appendChild(body);
      if (markup) {
        var headPart = (/<head[^>]*>([\s\S]*?)<\/head>/i.exec(markup) || [])[1];
        if (headPart) head.innerHTML = headPart;
        body.innerHTML = markup.replace(/^[\s\S]*?<body[^>]*>/i, '').replace(/<\/body>[\s\S]*$/i, '')
          .replace(/<head[^>]*>[\s\S]*?<\/head>/i, '').replace(/<\/?html[^>]*>/gi, '').replace(/<!doctype[^>]*>/i, '');
      }
      if (title !== undefined) { var t = doc.createElement('title'); t.textContent = String(title); head.appendChild(t); }
    }
    var d = {
      nodeType: 9, nodeName: '#document', documentElement: root, head: head, body: body,
      doctype: isXml ? null : makeDocType('html', '', ''),
      readyState: 'complete', contentType: ct, characterSet: 'UTF-8', compatMode: 'CSS1Compat',
      location: null, defaultView: null, childNodes: root ? [root] : [], firstChild: root, lastChild: root,
      get title() { var t = head && head.querySelector('title'); return t ? t.textContent : ''; },
      createElement: function (t) { return doc.createElement(t); },
      createElementNS: function (ns, t) { return doc.createElementNS ? doc.createElementNS(ns, t) : doc.createElement(t); },
      createTextNode: function (t) { return doc.createTextNode(t); },
      createComment: function (t) { return doc.createComment(t); },
      createProcessingInstruction: function (t, v) { return doc.createProcessingInstruction(t, v); },
      createCDATASection: function (v) {
        if (!isXml) throw new g.DOMException('This operation is not supported for HTML documents.', 'NotSupportedError');
        return g.__nirvanaCreateCDataChecked(v);
      },
      createDocumentFragment: function () { return doc.createDocumentFragment(); },
      createEvent: function (t) { return doc.createEvent(t); },
      createRange: function () { return new g.Range(); },
      importNode: function (n, deep) { return n.cloneNode(!!deep); },
      adoptNode: function (n) { return n; },
      querySelector: function (s) { if (!root) return null; return root.matches && root.matches(s) ? root : root.querySelector(s); },
      querySelectorAll: function (s) {
        if (!root) return [];
        var list = Array.prototype.slice.call(root.querySelectorAll(s));
        if (root.matches && root.matches(s)) list.unshift(root);
        return list;
      },
      getElementById: function (id) { return d.querySelector('#' + (g.CSS && CSS.escape ? CSS.escape(id) : id)); },
      getElementsByTagName: function (t) {
        if (!isXml || !root) return d.querySelectorAll(t);
        var out = [];
        var lower = String(t).toLowerCase(), XH = 'http://www.w3.org/1999/xhtml';
        (function walk(n) {
          if (n.nodeType === 1) {
            // XML names match exactly; an HTML element (a parsererror) ignores case.
            if (t === '*' || n.tagName === t || (n.namespaceURI === XH && n.tagName.toLowerCase() === lower)) out.push(n);
            for (var c = n.firstChild; c; c = c.nextSibling) walk(c);
          }
        })(root);
        return out;
      },
      getElementsByTagNameNS: function (ns, local) {
        var out = [];
        if (root) (function walk(n) {
          if (n.nodeType === 1) {
            if ((ns === '*' || (n.namespaceURI || null) === (ns || null)) && (local === '*' || n.localName === local)) out.push(n);
            for (var c = n.firstChild; c; c = c.nextSibling) walk(c);
          }
        })(root);
        return out;
      },
      getElementsByClassName: function (c) {
        var sel = String(c).trim().split(/\s+/).filter(Boolean).map(function (x) { return '.' + (g.CSS && CSS.escape ? CSS.escape(x) : x); }).join('');
        return sel ? d.querySelectorAll(sel) : [];
      },
      getElementsByName: function (n) { return d.querySelectorAll('[name="' + n + '"]'); },
      addEventListener: function () {}, removeEventListener: function () {},
      contains: function (n) { return n === d || (!!root && (n === root || root.contains(n))); },
      hasFocus: function () { return false; }
    };
    d.implementation = doc.implementation;
    try { Object.setPrototypeOf(d, (isXml ? g.XMLDocument : g.Document).prototype); } catch (e) {}
    return d;
  }

  // Live TreeWalker per the DOM spec: traversal starts from `currentNode` (which scripts may
  // reassign, as lit-html does), sees mutations made mid-walk, and honours FILTER_REJECT.
  function makeWalker(root, whatToShow, filter, rejectAsSkip) {
    whatToShow = whatToShow === undefined || whatToShow === null ? 0xFFFFFFFF : (whatToShow >>> 0);
    function filt(n) {
      var bit = 1 << (n.nodeType - 1);
      if (!(whatToShow & bit)) return 3;
      if (!filter) return 1;
      var fn = typeof filter === 'function' ? filter : filter.acceptNode;
      var r = fn ? fn.call(filter, n) : 1;
      r = r === true ? 1 : r === false ? 3 : +r;
      if (r === 2 && rejectAsSkip) r = 3;
      return r === 1 || r === 2 ? r : 3;
    }
    function take(n) { w.currentNode = n; return n; }
    function children(first) {
      var node = first ? w.currentNode.firstChild : w.currentNode.lastChild;
      while (node) {
        var r = filt(node);
        if (r === 1) return take(node);
        if (r === 3) { var c = first ? node.firstChild : node.lastChild; if (c) { node = c; continue; } }
        while (node) {
          var s = first ? node.nextSibling : node.previousSibling;
          if (s) { node = s; break; }
          var p = node.parentNode;
          if (!p || p === root || p === w.currentNode) return null;
          node = p;
        }
      }
      return null;
    }
    function siblings(next) {
      var node = w.currentNode;
      if (node === root) return null;
      for (;;) {
        var s = next ? node.nextSibling : node.previousSibling;
        while (s) {
          node = s;
          var r = filt(node);
          if (r === 1) return take(node);
          s = next ? node.firstChild : node.lastChild;
          if (r === 2 || !s) s = next ? node.nextSibling : node.previousSibling;
        }
        node = node.parentNode;
        if (!node || node === root) return null;
        if (filt(node) === 1) return null;
      }
    }
    var w = {
      root: root, whatToShow: whatToShow, filter: filter || null, currentNode: root,
      _accepts: function (n) { return filt(n) === 1; },
      nextNode: function () {
        var node = w.currentNode, r = 1;
        for (;;) {
          while (r !== 2 && node.firstChild) {
            node = node.firstChild;
            r = filt(node);
            if (r === 1) return take(node);
          }
          var t = node, s = null;
          while (t) {
            if (t === root) return null;
            s = t.nextSibling;
            if (s) break;
            t = t.parentNode;
          }
          if (!s) return null;
          node = s;
          r = filt(node);
          if (r === 1) return take(node);
        }
      },
      previousNode: function () {
        var node = w.currentNode;
        while (node && node !== root) {
          var s = node.previousSibling;
          while (s) {
            node = s;
            var r = filt(node);
            while (r !== 2 && node.lastChild) { node = node.lastChild; r = filt(node); }
            if (r === 1) return take(node);
            s = node.previousSibling;
          }
          if (node === root || !node.parentNode) return null;
          node = node.parentNode;
          if (filt(node) === 1) return take(node);
        }
        return null;
      },
      firstChild: function () { return children(true); },
      lastChild: function () { return children(false); },
      nextSibling: function () { return siblings(true); },
      previousSibling: function () { return siblings(false); },
      parentNode: function () {
        var node = w.currentNode;
        while (node && node !== root) {
          node = node.parentNode;
          if (node && filt(node) === 1) return take(node);
        }
        return null;
      }
    };
    return w;
  }
  g.NodeFilter = { FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xFFFFFFFF, SHOW_ELEMENT: 1, SHOW_ATTRIBUTE: 2, SHOW_TEXT: 4, SHOW_CDATA_SECTION: 8, SHOW_PROCESSING_INSTRUCTION: 64, SHOW_COMMENT: 128, SHOW_DOCUMENT: 256, SHOW_DOCUMENT_TYPE: 512, SHOW_DOCUMENT_FRAGMENT: 1024 };

  // ---- Window extras --------------------------------------------------------------------
  if (typeof g.dispatchEvent !== 'function') g.dispatchEvent = function (e) { return dispatch(g, e); };
  function wval(name, v) { if (typeof g[name] === 'undefined') g[name] = v; }
  // The page scroll offset, live from the engine.
  function pageScroll(i) {
    try { return typeof __nirvanaPageScroll === 'function' ? __nirvanaPageScroll()[i] : 0; } catch (e) { return 0; }
  }
  [['scrollX', 0], ['pageXOffset', 0], ['scrollY', 1], ['pageYOffset', 1]].forEach(function (p) {
    try {
      Object.defineProperty(g, p[0], { get: function () { return pageScroll(p[1]); }, set: function () {}, configurable: true, enumerable: true });
    } catch (e) { wval(p[0], 0); }
  });
  wval('outerWidth', g.innerWidth || 392); wval('outerHeight', g.innerHeight || 844);
  wval('screenX', 0); wval('screenY', 0); wval('screenLeft', 0); wval('screenTop', 0);
  wval('opener', null); wval('frameElement', null); wval('name', '');
  wval('isSecureContext', /^https:/.test(String(g.location && g.location.href)));
  wval('closed', false); wval('length', 0); wval('status', '');
  if (typeof g.top === 'undefined' || g.top === null) g.top = g;
  if (typeof g.parent === 'undefined' || g.parent === null) g.parent = g;
  if (typeof g.frames === 'undefined') g.frames = g;
  if (typeof g.origin === 'undefined') { try { g.origin = g.location.origin; } catch (e) {} }
  wval('scrollBy', function () {});
  wval('focus', function () {});
  wval('blur', function () {});
  // window.print(): `beforeprint`, the app's print / save-as-PDF sheet (after a tap), then
  // `afterprint`.
  wval('print', function () {
    if (typeof g.__nirvanaPrint !== 'function') return;
    g.dispatchEvent(new g.Event('beforeprint'));
    g.__nirvanaPrint();
    g.dispatchEvent(new g.Event('afterprint'));
  });
  wval('stop', function () {});
  // alert / confirm / prompt ask the embedder (the app shows a real dialog and the script
  // waits for the answer). Without one (headless, tests) they answer as a browser that
  // can't show dialogs: alert returns, confirm is false, prompt is null.
  function askUser(kind, message, dflt) {
    if (typeof __nirvanaDialog !== 'function') return null;
    try { return __nirvanaDialog(kind, message === undefined ? '' : String(message), dflt === undefined ? '' : String(dflt)); }
    catch (e) { return null; }
  }
  wval('alert', function (message) { askUser(0, arguments.length ? message : ''); });
  wval('confirm', function (message) { var a = askUser(1, message); return !!(a && a[0]); });
  wval('prompt', function (message, dflt) {
    var a = askUser(2, message, dflt === undefined ? '' : dflt);
    return a && a[0] ? String(a[1] == null ? '' : a[1]) : null;
  });
  // window.open: with a recent tap (user activation) the URL opens in a new tab (or in
  // this one for _self/_top/_parent); without one it is a blocked popup and returns null,
  // as in browsers. The new tab is not scriptable from here, so the returned object only
  // reports that the window opened.
  wval('open', function (url, target, features) {
    var r = 0;
    try { r = __nirvanaOpenWindow(url === undefined ? '' : String(url), target === undefined ? '' : String(target), features === undefined ? '' : String(features)); }
    catch (e) { return null; }
    if (r === 2) return g;
    if (r !== 1 || /(^|,)\s*no(opener|referrer)\b/i.test(String(features || ''))) return null;
    return { closed: false, opener: g, close: function () { this.closed = true; }, focus: function () {}, blur: function () {}, postMessage: function () {} };
  });
  // window.close(): the app closes the tab when the page was opened by window.open (it
  // ignores the request otherwise, as browsers do for windows the user opened).
  wval('close', function () { if (typeof g.__nirvanaWindowClose === 'function') g.__nirvanaWindowClose(); });
  wval('postMessage', function (data, _origin) {
    setTimeout(function () { dispatch(g, new g.MessageEvent('message', { data: data, origin: String(g.location && g.location.origin), source: g })); }, 0);
  });
  wval('moveTo', function () {}); wval('resizeTo', function () {});
  wval('getSelection', function () {
    return { rangeCount: 0, isCollapsed: true, type: 'None', anchorNode: null, focusNode: null,
      toString: function () { return ''; }, removeAllRanges: function () {}, addRange: function () {},
      getRangeAt: function () { return new g.Range(); }, collapse: function () {}, selectAllChildren: function () {},
      empty: function () {}, containsNode: function () { return false; }, deleteFromDocument: function () {} };
  });
  wval('Range', function Range() {
    this.collapsed = true; this.startOffset = 0; this.endOffset = 0;
    this.startContainer = doc; this.endContainer = doc; this.commonAncestorContainer = doc;
  });
  var RP = g.Range.prototype;
  ['setStart', 'setEnd', 'setStartBefore', 'setStartAfter', 'setEndBefore', 'setEndAfter', 'selectNode', 'selectNodeContents', 'collapse', 'detach', 'insertNode', 'surroundContents', 'deleteContents'].forEach(function (m) { def(RP, m, function () {}); });
  def(RP, 'cloneRange', function () { return new g.Range(); });
  def(RP, 'getBoundingClientRect', function () { return { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0 }; });
  def(RP, 'getClientRects', function () { return []; });
  def(RP, 'toString', function () { return ''; });
  def(RP, 'createContextualFragment', function (html) {
    var t = doc.createElement('div'); t.innerHTML = String(html);
    runnableScripts(t);
    var f = doc.createDocumentFragment();
    while (t.firstChild) f.appendChild(t.firstChild);
    return f;
  });
  def(RP, 'cloneContents', function () { return doc.createDocumentFragment(); });
  def(RP, 'extractContents', function () { return doc.createDocumentFragment(); });

  // DOMException comes from the web API prelude (domexception_prelude.js), so workers have it too.
  // new Image(): a detached <img>; the engine loads its source like any image and fires
  // its load or error event.
  if (typeof g.Image === 'undefined' || !g.Image.prototype || !(g.Image.prototype instanceof HTMLElement)) {
    g.Image = function Image(w, h) {
      var img = doc.createElement('img');
      if (w !== undefined) img.setAttribute('width', w);
      if (h !== undefined) img.setAttribute('height', h);
      return img;
    };
    g.Image.prototype = g.HTMLImageElement.prototype;
  }
  if (typeof g.Option === 'undefined') {
    g.Option = function Option(text, value, defSel, sel) {
      var o = doc.createElement('option');
      if (text !== undefined) o.textContent = text;
      if (value !== undefined) o.setAttribute('value', value);
      // `defaultSelected` sets the attribute; `selected` sets the selectedness.
      if (defSel) o.setAttribute('selected', '');
      if (sel) o.selected = true;
      return o;
    };
  }
  // Blob and File come from the web API prelude (webapi/mod.rs), installed first.
  // FileReader (File API §6): reads a Blob asynchronously with loadstart, progress,
  // load (or abort/error) and loadend, as handlers and listeners.
  if (typeof g.FileReader === 'undefined') {
    var FR = function FileReader() {
      this.readyState = 0; this.result = null; this.error = null;
      Object.defineProperty(this, '_l', { value: {}, enumerable: false });
      Object.defineProperty(this, '_job', { value: 0, writable: true, enumerable: false });
    };
    FR.EMPTY = 0; FR.LOADING = 1; FR.DONE = 2;
    FR.prototype.EMPTY = 0; FR.prototype.LOADING = 1; FR.prototype.DONE = 2;
    FR.prototype.addEventListener = function (t, fn) { if (typeof fn === 'function') (this._l[t] = this._l[t] || []).push(fn); };
    FR.prototype.removeEventListener = function (t, fn) { var l = this._l[t]; if (l) { var i = l.indexOf(fn); if (i >= 0) l.splice(i, 1); } };
    FR.prototype._fire = function (t, loaded, total) {
      var ev = typeof g.ProgressEvent === 'function' ? new g.ProgressEvent(t, { lengthComputable: true, loaded: loaded, total: total })
        : { type: t, lengthComputable: true, loaded: loaded, total: total };
      try { Object.defineProperty(ev, 'target', { value: this }); Object.defineProperty(ev, 'currentTarget', { value: this }); } catch (e) {}
      var h = this['on' + t];
      if (typeof h === 'function') { try { h.call(this, ev); } catch (e) { if (g.console) console.error(e); } }
      (this._l[t] || []).slice().forEach(function (fn) { try { fn.call(this, ev); } catch (e) { if (g.console) console.error(e); } }, this);
    };
    FR.prototype._read = function (blob, convert) {
      if (this.readyState === 1) throw new g.DOMException('The object is already busy reading Blobs.', 'InvalidStateError');
      if (!(blob instanceof g.Blob)) throw new TypeError("Failed to execute 'read' on 'FileReader': parameter 1 is not of type 'Blob'.");
      var self = this, job = ++this._job, u8 = blob._u8 || new Uint8Array(0), n = u8.length;
      this.readyState = 1; this.result = null; this.error = null;
      setTimeout(function () {
        if (self._job !== job) return;
        self._fire('loadstart', 0, n);
        setTimeout(function () {
          if (self._job !== job) return;
          var out;
          try { out = convert(u8, blob); } catch (e) {
            self.readyState = 2; self.error = new g.DOMException(String(e && e.message || e), 'NotReadableError');
            self._fire('error', 0, n); self._fire('loadend', 0, n); return;
          }
          self.readyState = 2; self.result = out;
          self._fire('progress', n, n); self._fire('load', n, n); self._fire('loadend', n, n);
        }, 0);
      }, 0);
    };
    function binStr(u8) { var s = ''; for (var i = 0; i < u8.length; i += 0x8000) s += String.fromCharCode.apply(null, u8.subarray(i, i + 0x8000)); return s; }
    FR.prototype.readAsText = function (b, enc) {
      this._read(b, function (u8) { return new TextDecoder(enc === undefined ? 'utf-8' : String(enc)).decode(u8); });
    };
    FR.prototype.readAsDataURL = function (b) {
      this._read(b, function (u8, blob) { return 'data:' + (blob.type || 'application/octet-stream') + ';base64,' + btoa(binStr(u8)); });
    };
    FR.prototype.readAsArrayBuffer = function (b) { this._read(b, function (u8) { return u8.slice().buffer; }); };
    FR.prototype.readAsBinaryString = function (b) { this._read(b, binStr); };
    FR.prototype.abort = function () {
      if (this.readyState !== 1) return;
      this._job++; this.readyState = 2; this.result = null;
      this._fire('abort', 0, 0); this._fire('loadend', 0, 0);
    };
    g.FileReader = FR;
  }
  if (typeof g.DOMParser === 'undefined') {
    g.DOMParser = class DOMParser {
      parseFromString(str, type) { return detachedDocument(String(str), undefined, type); }
    };
  }
  if (typeof g.XMLSerializer === 'undefined') {
    var xmlEsc = function (t, attr) {
      t = String(t).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
      return attr ? t.replace(/"/g, '&quot;') : t;
    };
    var xmlSer = function (n) {
      if (!n) return '';
      if (n.nodeType === 9) { var r = ''; for (var c = n.firstChild || n.documentElement; c; c = c.nextSibling) r += xmlSer(c); return r; }
      if (n.nodeType === 3) return xmlEsc(n.data !== undefined ? n.data : n.textContent);
      if (n.nodeType === 4) return '<![CDATA[' + n.data + ']]>';
      if (n.nodeType === 8) return '<!--' + n.data + '-->';
      if (n.nodeType !== 1) return String(n.textContent || '');
      // HTML elements serialize as the page does; XML ones keep their names' case.
      if (n.namespaceURI === 'http://www.w3.org/1999/xhtml' && n.outerHTML !== undefined) return n.outerHTML;
      var out = '<' + n.tagName, at = n.attributes || [];
      for (var i = 0; i < at.length; i++) out += ' ' + at[i].name + '="' + xmlEsc(at[i].value, true) + '"';
      if (!n.firstChild) return out + '/>';
      out += '>';
      for (var k = n.firstChild; k; k = k.nextSibling) out += xmlSer(k);
      return out + '</' + n.tagName + '>';
    };
    g.XMLSerializer = class XMLSerializer { serializeToString(n) { return xmlSer(n); } };
  }
  if (g.Element && g.Element.prototype && typeof g.Element.prototype.getElementsByTagNameNS !== 'function') {
    Object.defineProperty(g.Element.prototype, 'getElementsByTagNameNS', {
      configurable: true, writable: true,
      value: function (ns, local) {
        var out = [];
        for (var c = this.firstChild; c; c = c.nextSibling) (function walk(n) {
          if (n.nodeType !== 1) return;
          if ((ns === '*' || (n.namespaceURI || null) === (ns || null)) && (local === '*' || n.localName === local)) out.push(n);
          for (var k = n.firstChild; k; k = k.nextSibling) walk(k);
        })(c);
        return out;
      }
    });
  }
  if (typeof g.CSS === 'undefined') g.CSS = {};
  if (typeof g.CSS.supports !== 'function') {
    g.CSS.supports = function (prop, value) {
      var s = value === undefined ? String(prop) : prop + ':' + value;
      // Container queries, `:has()` and scroll-driven animations are supported; anchor
      // positioning and view transitions are not yet.
      return !/(^|[^-])(anchor-name|position-anchor|view-transition)/.test(s);
    };
  }
  if (typeof g.CSS.escape !== 'function') {
    g.CSS.escape = function (v) {
      return String(v).replace(/^-?\d/, function (m) { return '\\3' + m.slice(-1) + ' '; }).replace(/[^a-zA-Z0-9_\- -￿]/g, function (c) { return '\\' + c; });
    };
  }
  // MessageChannel, BroadcastChannel, Worker and WebSocket come from workers.rs and
  // ws_prelude.js, installed before this prelude.
  // Interface objects that feature-detection code looks up by name.
  ['DOMTokenList', 'NamedNodeMap', 'Attr', 'CSSStyleDeclaration', 'CSSRule', 'CSSStyleRule',
   'CSSMediaRule', 'CSSConditionRule', 'CSSGroupingRule', 'CSSImportRule', 'CSSFontFaceRule',
   'CSSKeyframesRule', 'CSSKeyframeRule', 'CSSLayerBlockRule', 'CSSLayerStatementRule',
   'CSSSupportsRule', 'StyleSheet', 'StyleSheetList', 'MediaList', 'MediaQueryList', 'Selection',
   'TreeWalker', 'NodeIterator', 'Location', 'History', 'Navigator', 'Screen', 'Storage',
   'DOMStringMap', 'DOMImplementation', 'ElementInternals',
   'Window', 'XPathResult', 'HTMLAllCollection', 'HTMLFormControlsCollection',
   'HTMLOptionsCollection', 'RadioNodeList', 'ValidityState', 'TextMetrics', 'TimeRanges',
   'MediaError', 'TextTrack', 'Crypto', 'SubtleCrypto', 'CryptoKey',
   'FontFaceSet', 'DocumentTimeline', 'TouchList', 'CustomElementRegistry', 'Plugin',
   'PluginArray', 'MimeType', 'MimeTypeArray', 'BarProp', 'VisualViewport', 'Geolocation',
   'Permissions', 'PermissionStatus', 'NetworkInformation', 'MediaDevices', 'HTMLFrameSetElement',
   'HTMLFrameElement', 'HTMLMarqueeElement', 'HTMLFontElement', 'HTMLDirectoryElement',
   'SVGPathElement', 'SVGGElement', 'SVGUseElement', 'SVGImageElement', 'SVGTextElement',
   'SVGAnimatedString', 'SVGAnimatedLength'
  ].forEach(function (name) {
    if (typeof g[name] === 'undefined') {
      var F = function () { throw new TypeError('Illegal constructor'); };
      try { Object.defineProperty(F, 'name', { value: name }); } catch (e) {}
      g[name] = F;
    }
  });
  if (g.CSSRule.STYLE_RULE === undefined) {
    Object.assign(g.CSSRule, {
      STYLE_RULE: 1, CHARSET_RULE: 2, IMPORT_RULE: 3, MEDIA_RULE: 4, FONT_FACE_RULE: 5,
      PAGE_RULE: 6, KEYFRAMES_RULE: 7, KEYFRAME_RULE: 8, NAMESPACE_RULE: 10, SUPPORTS_RULE: 12
    });
  }
  if (doc && doc.implementation) {
    ['hasFeature', 'createHTMLDocument', 'createDocument', 'createDocumentType'].forEach(function (m) {
      def(g.DOMImplementation.prototype, m, doc.implementation[m]);
    });
    try { Object.setPrototypeOf(doc.implementation, g.DOMImplementation.prototype); } catch (_) {}
  }
  (function (TP) {
    function tokens(list) { var a = []; for (var i = 0; i < list.length; i++) a.push(list.item(i)); return a; }
    def(TP, 'values', function () { return tokens(this)[Symbol.iterator](); });
    def(TP, 'keys', function () { return tokens(this).map(function (_, i) { return i; })[Symbol.iterator](); });
    def(TP, 'entries', function () { return tokens(this).map(function (t, i) { return [i, t]; })[Symbol.iterator](); });
    def(TP, Symbol.iterator, TP.values);
    def(TP, 'supports', function () { throw new TypeError('DOMTokenList has no supported tokens'); });
    ['toggle', 'contains', 'add', 'remove', 'replace', 'item', 'forEach'].forEach(function (m) {
      def(TP, m, function () {});
    });
  })(g.DOMTokenList.prototype);
  if (typeof g.PerformanceEntry !== 'function') {
    g.PerformanceEntry = class PerformanceEntry {
      constructor(name, entryType, startTime, duration) {
        this.name = String(name || '');
        this.entryType = String(entryType || '');
        this.startTime = Number(startTime) || 0;
        this.duration = Number(duration) || 0;
      }
      toJSON() { return { name: this.name, entryType: this.entryType, startTime: this.startTime, duration: this.duration }; }
    };
  }
  if (typeof g.PerformanceMark !== 'function') {
    g.PerformanceMark = class PerformanceMark extends g.PerformanceEntry {
      constructor(name, options) {
        var o = options || {};
        var st = o.startTime !== undefined ? Number(o.startTime) : ((g.performance && g.performance.now) ? g.performance.now() : 0);
        super(name, 'mark', st, 0);
        this.detail = o.detail !== undefined ? o.detail : null;
      }
    };
  }
  if (typeof g.PerformanceMeasure !== 'function') {
    g.PerformanceMeasure = class PerformanceMeasure extends g.PerformanceEntry {
      constructor(name, options) {
        var o = options || {};
        super(name, 'measure', o.startTime || 0, o.duration || 0);
        this.detail = o.detail !== undefined ? o.detail : null;
      }
    };
  }
  ['PerformanceNavigationTiming', 'PerformanceResourceTiming', 'PerformancePaintTiming'].forEach(function (name) {
    if (typeof g[name] === 'undefined') {
      g[name] = class extends g.PerformanceEntry {};
      try { Object.defineProperty(g[name], 'name', { value: name }); } catch (_) {}
    }
  });
  if (typeof g.PerformanceObserver === 'undefined') {
    g.PerformanceObserver = class PerformanceObserver {
      constructor(cb) { this._cb = cb; }
      observe() {}
      disconnect() {}
      takeRecords() { return []; }
    };
    g.PerformanceObserver.supportedEntryTypes = [];
  }
  if (typeof g.FontFace === 'undefined') {
    g.FontFace = class FontFace {
      constructor(family, source, desc) {
        this.family = family; this.source = source; this.status = 'loaded';
        Object.assign(this, desc || {});
        this.loaded = Promise.resolve(this);
      }
      load() { return Promise.resolve(this); }
    };
  }
  if (typeof g.NodeList === 'undefined') g.NodeList = function NodeList() {};
  def(g.NodeList.prototype, 'item', function (i) { return (i >= 0 && i < this.length) ? this[i] : null; });
  def(g.NodeList.prototype, 'forEach', Array.prototype.forEach);
  def(g.NodeList.prototype, 'entries', Array.prototype.entries);
  def(g.NodeList.prototype, 'keys', Array.prototype.keys);
  def(g.NodeList.prototype, 'values', Array.prototype.values);
  if (typeof Symbol !== 'undefined' && Symbol.iterator) {
    def(g.NodeList.prototype, Symbol.iterator, Array.prototype[Symbol.iterator]);
  }
  if (typeof g.HTMLCollection === 'undefined') g.HTMLCollection = function HTMLCollection() {};
  def(g.HTMLCollection.prototype, 'item', function (i) { return (i >= 0 && i < this.length) ? this[i] : null; });
  def(g.HTMLCollection.prototype, 'namedItem', function (name) {
    name = String(name);
    for (var i = 0; i < this.length; i++) {
      var el = this[i];
      if (el && (el.id === name || (el.getAttribute && el.getAttribute('name') === name))) return el;
    }
    return null;
  });
  if (typeof Symbol !== 'undefined' && Symbol.iterator) {
    def(g.HTMLCollection.prototype, Symbol.iterator, Array.prototype[Symbol.iterator]);
  }
  // Geometry interfaces come from the geometry prelude; switch on the
  // Window-only members (string constructor, stringifier, WebKitCSSMatrix).
  if (typeof g.__nirvanaGeomWindow === 'function') g.__nirvanaGeomWindow();
  // A shadow root's styles apply only inside it. The engine keeps shadow content as
  // children of the host, so its sheet is added to the document with every selector
  // scoped under the host tag: `a` becomes `tag a`, `:host(.x)` becomes `tag.x`, and
  // `::slotted(p)` becomes `tag p`. Without this a component's private `a { display:
  // grid }` would restyle every link on the page.
  function scopeShadowCss(css, tag) {
    var n = css.length;
    function skipString(i) {
      var q = css[i++];
      while (i < n) {
        if (css[i] === '\\') { i += 2; continue; }
        if (css[i++] === q) break;
      }
      return i;
    }
    // Index just past the `}` matching the `{` at `open`.
    function blockEnd(open) {
      var depth = 0, i = open;
      while (i < n) {
        var c = css[i];
        if (c === '"' || c === "'") { i = skipString(i); continue; }
        if (c === '/' && css[i + 1] === '*') { var e = css.indexOf('*/', i + 2); i = e < 0 ? n : e + 2; continue; }
        if (c === '{') depth++;
        else if (c === '}') { depth--; if (depth === 0) return i + 1; }
        i++;
      }
      return n;
    }
    function splitTop(sel) {
      var parts = [], depth = 0, start = 0;
      for (var i = 0; i < sel.length; i++) {
        var c = sel[i];
        if (c === '"' || c === "'") {
          var q = c; i++;
          while (i < sel.length && sel[i] !== q) { if (sel[i] === '\\') i++; i++; }
        } else if (c === '(' || c === '[') depth++;
        else if (c === ')' || c === ']') depth--;
        else if (c === ',' && depth === 0) { parts.push(sel.slice(start, i)); start = i + 1; }
      }
      parts.push(sel.slice(start));
      return parts;
    }
    function scopeOne(s) {
      s = s.trim();
      if (!s) return s;
      if (s.indexOf(':host') !== -1) s = scopeHostCss(s, tag);
      if (s.indexOf('::slotted(') !== -1) {
        var replaced = s.replace(/::slotted\(([^)]*)\)/g, function (_m, inner) { return inner.trim(); });
        return replaced.indexOf(tag) === 0 ? replaced : tag + ' ' + replaced;
      }
      return s.indexOf(tag) === 0 ? s : tag + ' ' + s;
    }
    function scopeRange(from, to) {
      var out = '', i = from;
      while (i < to) {
        var c = css[i];
        if (/\s/.test(c)) { out += c; i++; continue; }
        if (c === '/' && css[i + 1] === '*') {
          var e = css.indexOf('*/', i + 2); e = e < 0 ? to : Math.min(e + 2, to);
          out += css.slice(i, e); i = e; continue;
        }
        // Find this statement's `{` or `;`, skipping strings and parentheses.
        var j = i, depth = 0;
        while (j < to) {
          var d = css[j];
          if (d === '"' || d === "'") { j = skipString(j); continue; }
          if (d === '(') depth++;
          else if (d === ')') depth--;
          else if (depth === 0 && (d === '{' || d === ';' || d === '}')) break;
          j++;
        }
        if (j >= to || css[j] !== '{') {
          out += css.slice(i, Math.min(j + 1, to));
          i = j + 1;
          continue;
        }
        var prelude = css.slice(i, j), end = Math.min(blockEnd(j), to);
        if (prelude.charAt(0) === '@') {
          var name = /^@([\w-]+)/.exec(prelude);
          name = name ? name[1].toLowerCase() : '';
          if (name === 'media' || name === 'supports' || name === 'container' || name === 'layer' || name === 'document') {
            out += prelude + '{' + scopeRange(j + 1, end - 1) + '}';
          } else {
            out += css.slice(i, end); // @keyframes, @font-face, @property: not selectors
          }
        } else {
          out += splitTop(prelude).map(scopeOne).join(', ') + /\s*$/.exec(prelude)[0] + css.slice(j, end);
        }
        i = end;
      }
      return out;
    }
    return scopeRange(0, n);
  }
  function scopeHostCss(css, tag) {
    if (!tag || css.indexOf(':host') === -1) return css;
    var out = '', i = 0, n = css.length;
    while (i < n) {
      var ch = css[i];
      if (ch === '"' || ch === "'") {
        var q = ch, s = i++;
        while (i < n) {
          if (css[i] === '\\') { i += 2; continue; }
          if (css[i++] === q) break;
        }
        out += css.slice(s, i);
      } else if (ch === '/' && css[i + 1] === '*') {
        var end = css.indexOf('*/', i + 2);
        end = end < 0 ? n : end + 2;
        out += css.slice(i, end);
        i = end;
      } else if (ch === ':' && css.slice(i, i + 5) === ':host') {
        var prev = i > 0 ? css[i - 1] : '';
        var next = css[i + 5] || '';
        if (/[a-zA-Z0-9_:-]/.test(prev) || /[a-zA-Z0-9_-]/.test(next)) {
          out += ':host';
          i += 5;
        } else if (next === '(') {
          var j = i + 6, depth = 1, hasComma = false;
          while (j < n && depth > 0) {
            var c = css[j];
            if (c === '"' || c === "'") {
              j++;
              while (j < n) {
                if (css[j] === '\\') { j += 2; continue; }
                if (css[j++] === c) break;
              }
              continue;
            }
            if (c === '(') depth++;
            else if (c === ')') depth--;
            else if (c === ',' && depth === 1) hasComma = true;
            j++;
          }
          var inner = css.slice(i + 6, depth === 0 ? j - 1 : j).trim();
          out += hasComma ? tag + ':is(' + inner + ')' : tag + inner;
          i = j;
        } else {
          out += tag;
          i += 5;
        }
      } else {
        out += ch;
        i++;
      }
    }
    return out;
  }
  g.__nirvanaAdoptedCache = g.__nirvanaAdoptedCache || Object.create(null);
  g.__nirvanaSyncAdopted = function (sheets, targetOrHost, hostEl) {
    try {
      var target = (doc && doc.head) || (doc && doc.documentElement);
      if (!target || !Array.isArray(sheets)) return;
      var owner = hostEl || targetOrHost;
      var tag = hostEl && hostEl.tagName ? String(hostEl.tagName).toLowerCase() : '';
      var css = sheets.map(function (s) {
        if (!s) return '';
        // A CSSOM sheet re-syncs its adopters when script changes its rules.
        if (typeof g.__nirvanaSheetEngineText === 'function' && s instanceof g.CSSStyleSheet) {
          g.__nirvanaSheetAdopted(s, sheets, targetOrHost, hostEl);
          return g.__nirvanaSheetEngineText(s);
        }
        if (s._text) return s._text;
        if (Array.isArray(s.cssRules)) return s.cssRules.map(function (r) { return typeof r === 'string' ? r : (r && r.cssText || ''); }).join('\n');
        return '';
      }).filter(Boolean).join('\n');
      if (tag && css) css = scopeShadowCss(css, tag);
      var key = css ? (tag || '@doc') + '\u0000' + css : '';
      if (owner && owner.__adoptedKey === key) return;
      var cache = g.__nirvanaAdoptedCache;
      if (owner && owner.__adoptedKey) {
        var oldEntry = cache[owner.__adoptedKey];
        if (oldEntry) {
          oldEntry.count--;
          if (oldEntry.count <= 0) {
            if (oldEntry.el && oldEntry.el.parentNode) oldEntry.el.parentNode.removeChild(oldEntry.el);
            delete cache[owner.__adoptedKey];
          }
        }
        owner.__adoptedKey = '';
        owner.__adoptedStyleEl = null;
      }
      if (!css) return;
      var entry = cache[key];
      if (!entry) {
        var holder = doc.createElement('style');
        holder.setAttribute('data-nirvana-adopted', '1');
        holder.textContent = css;
        target.appendChild(holder);
        entry = cache[key] = { el: holder, count: 0 };
      }
      entry.count++;
      if (owner) {
        Object.defineProperty(owner, '__adoptedKey', { value: key, writable: true, configurable: true, enumerable: false });
        Object.defineProperty(owner, '__adoptedStyleEl', { value: entry.el, writable: true, configurable: true, enumerable: false });
      }
    } catch (_) {}
  };
  if (doc) {
    var _docAdopted = [];
    try {
      Object.defineProperty(doc, 'adoptedStyleSheets', {
        get: function () { return _docAdopted; },
        set: function (v) {
          if (typeof g.__nirvanaCheckAdopted === 'function') v = g.__nirvanaCheckAdopted(v);
          _docAdopted = Array.isArray(v) ? v : [];
          g.__nirvanaSyncAdopted(_docAdopted, doc);
        },
        configurable: true
      });
    } catch (_) {}
  }
  // The visual viewport (CSSOM View §VisualViewport). The app has no pinch zoom, so it
  // is the layout viewport at scale 1; it is a real EventTarget and gets `resize` when
  // the viewport changes size (rotation, the keyboard), dispatched by the engine.
  if (typeof g.visualViewport === 'undefined' && g.EventTarget) {
    var VisualViewport = function VisualViewport() { throw new TypeError('Illegal constructor'); };
    VisualViewport.prototype = Object.create(g.EventTarget.prototype, { constructor: { value: VisualViewport, writable: true, configurable: true } });
    var VVP = VisualViewport.prototype;
    getter(VVP, 'width', function () { return g.innerWidth; });
    getter(VVP, 'height', function () { return g.innerHeight; });
    getter(VVP, 'offsetLeft', function () { return 0; });
    getter(VVP, 'offsetTop', function () { return 0; });
    getter(VVP, 'pageLeft', function () { return g.scrollX || 0; });
    getter(VVP, 'pageTop', function () { return g.scrollY || 0; });
    getter(VVP, 'scale', function () { return 1; });
    // `onresize` and friends: dispatchEvent calls `this['on' + type]` after the listeners.
    ['resize', 'scroll', 'scrollend'].forEach(function (t) {
      var key = '__on' + t;
      getter(VVP, 'on' + t, function () { return this[key] || null; }, function (fn) {
        this[key] = typeof fn === 'function' ? fn : null;
      });
    });
    g.VisualViewport = VisualViewport;
    g.visualViewport = Object.create(VVP);
  }
  if (typeof g.speechSynthesis === 'undefined') {
    g.speechSynthesis = { speak: function () {}, cancel: function () {}, getVoices: function () { return []; }, addEventListener: function () {} };
  }
  if (typeof g.__nirvanaPermState === 'function') {
    // Web notifications and site permissions, backed by the browser's per-site decisions.
    var _permPending = {};
    var _permStatuses = {};
    var _liveNotes = {};
    var _permState = function (kind) { try { return g.__nirvanaPermState(kind); } catch (e) { return 'denied'; } };
    var _apiState = function (s) { return s === 'default' ? 'prompt' : s; };
    var _fire = function (target, type, ev) {
      ev = ev || { type: type, target: target, currentTarget: target, defaultPrevented: false, preventDefault: function () { ev.defaultPrevented = true; } };
      var handler = target['on' + type];
      try { if (typeof handler === 'function') handler.call(target, ev); } catch (err) { if (g.console) g.console.error(err); }
      var list = (target.__listeners && target.__listeners[type]) ? target.__listeners[type].slice() : [];
      for (var i = 0; i < list.length; i++) {
        try { if (typeof list[i] === 'function') list[i].call(target, ev); else if (list[i] && typeof list[i].handleEvent === 'function') list[i].handleEvent(ev); } catch (err2) { if (g.console) g.console.error(err2); }
      }
      return ev;
    };
    var _listen = function (proto) {
      proto.addEventListener = function (type, fn) {
        if (!fn) return;
        if (!this.__listeners) Object.defineProperty(this, '__listeners', { value: {}, enumerable: false });
        var l = this.__listeners[type] || (this.__listeners[type] = []);
        if (l.indexOf(fn) < 0) l.push(fn);
      };
      proto.removeEventListener = function (type, fn) {
        var l = this.__listeners && this.__listeners[type];
        if (!l) return;
        var i = l.indexOf(fn);
        if (i >= 0) l.splice(i, 1);
      };
      proto.dispatchEvent = function (ev) { _fire(this, ev.type, ev); return !ev.defaultPrevented; };
    };
    var Notification = function Notification(title, options) {
      if (!(this instanceof Notification)) throw new TypeError("Failed to construct 'Notification': Please use the 'new' operator.");
      if (arguments.length < 1) throw new TypeError("Failed to construct 'Notification': 1 argument required, but only 0 present.");
      options = options || {};
      this.title = String(title);
      this.body = options.body == null ? '' : String(options.body);
      this.icon = options.icon == null ? '' : String(options.icon);
      this.badge = options.badge == null ? '' : String(options.badge);
      this.image = options.image == null ? '' : String(options.image);
      this.tag = options.tag == null ? '' : String(options.tag);
      this.lang = options.lang == null ? '' : String(options.lang);
      this.dir = options.dir || 'auto';
      this.data = options.data === undefined ? null : options.data;
      this.silent = options.silent === true ? true : (options.silent === false ? false : null);
      this.renotify = !!options.renotify;
      this.requireInteraction = !!options.requireInteraction;
      this.timestamp = typeof options.timestamp === 'number' ? options.timestamp : Date.now();
      this.vibrate = Array.isArray(options.vibrate) ? options.vibrate.slice() : [];
      this.actions = [];
      this.onclick = null; this.onshow = null; this.onclose = null; this.onerror = null;
      var id = 0;
      try { id = g.__nirvanaNotify(this.title, this.body, this.icon, this.tag, this.silent === true); } catch (e) { id = 0; }
      Object.defineProperty(this, '__id', { value: id, enumerable: false });
      var self = this;
      if (id) {
        if (this.tag) {
          for (var k in _liveNotes) {
            if (_liveNotes[k] !== self && _liveNotes[k].tag === this.tag) { var old = _liveNotes[k]; delete _liveNotes[k]; setTimeout(function () { _fire(old, 'close'); }, 0); }
          }
        }
        _liveNotes[id] = this;
        setTimeout(function () { _fire(self, 'show'); }, 0);
      } else {
        setTimeout(function () { _fire(self, 'error'); }, 0);
      }
    };
    _listen(Notification.prototype);
    Notification.prototype.close = function () {
      var id = this.__id;
      if (!id || !_liveNotes[id]) return;
      delete _liveNotes[id];
      try { g.__nirvanaNotifyClose(id); } catch (e) {}
      var self = this;
      setTimeout(function () { _fire(self, 'close'); }, 0);
    };
    Object.defineProperty(Notification, 'permission', { get: function () { return _permState('notifications'); }, enumerable: true, configurable: true });
    Notification.maxActions = 2;
    Notification.requestPermission = function (callback) {
      var state = 'denied';
      try { state = g.__nirvanaPermRequest('notifications'); } catch (e) {}
      var p = state !== 'default'
        ? Promise.resolve(state)
        : new Promise(function (resolve) { (_permPending.notifications || (_permPending.notifications = [])).push(resolve); });
      if (typeof callback === 'function') p.then(function (s) { callback(s); });
      return p;
    };
    g.Notification = Notification;

    var PermissionStatus = function PermissionStatus(name) {
      this.name = name;
      this.onchange = null;
      Object.defineProperty(this, '__last', { value: { s: null }, enumerable: false });
    };
    _listen(PermissionStatus.prototype);
    Object.defineProperty(PermissionStatus.prototype, 'state', {
      get: function () {
        if (this.name === 'notifications' || this.name === 'push') return _apiState(_permState('notifications'));
        return 'denied';
      },
      enumerable: true, configurable: true
    });
    g.PermissionStatus = PermissionStatus;
    var _permissions = {
      query: function (desc) {
        if (!desc || typeof desc.name !== 'string') return Promise.reject(new TypeError("Failed to execute 'query' on 'Permissions': required member name is undefined."));
        var known = ['notifications', 'push', 'geolocation', 'camera', 'microphone', 'clipboard-read', 'clipboard-write', 'persistent-storage', 'midi', 'background-sync', 'accelerometer', 'gyroscope', 'magnetometer', 'screen-wake-lock', 'storage-access', 'local-fonts', 'window-management'];
        if (known.indexOf(desc.name) < 0) return Promise.reject(new TypeError("Failed to execute 'query' on 'Permissions': The provided value '" + desc.name + "' is not a valid enum value of type PermissionName."));
        var st = new PermissionStatus(desc.name);
        if (desc.name === 'clipboard-write' || desc.name === 'background-sync') {
          Object.defineProperty(st, 'state', { value: 'granted', enumerable: true });
        }
        (_permStatuses[desc.name] || (_permStatuses[desc.name] = [])).push(st);
        st.__last.s = st.state;
        return Promise.resolve(st);
      }
    };
    g.__nirvanaPermissionsApi = _permissions;
    g.__nirvanaPermissionAnswered = function (kind) {
      var state = _permState(kind);
      var pending = _permPending[kind] || [];
      _permPending[kind] = [];
      for (var i = 0; i < pending.length; i++) { try { pending[i](state); } catch (e) {} }
      var names = kind === 'notifications' ? ['notifications', 'push'] : [kind];
      for (var n = 0; n < names.length; n++) {
        var list = _permStatuses[names[n]] || [];
        for (var j = 0; j < list.length; j++) {
          var s = list[j].state;
          if (s !== list[j].__last.s) { list[j].__last.s = s; _fire(list[j], 'change'); }
        }
      }
      return pending.length;
    };
    g.__nirvanaNotificationEvent = function (id, type) {
      var note = _liveNotes[id];
      if (!note) return false;
      if (type === 'click') {
        _fire(note, 'click');
      } else if (type === 'close') {
        delete _liveNotes[id];
        _fire(note, 'close');
      }
      return true;
    };
  } else if (typeof g.Notification === 'undefined') {
    g.Notification = function Notification() {};
    g.Notification.permission = 'denied';
    g.Notification.requestPermission = function () { return Promise.resolve('denied'); };
  }
  if (g.navigator) {
    var nav = g.navigator;
    function nval(name, v) { try { if (typeof nav[name] === 'undefined') nav[name] = v; } catch (e) {} }
    nval('onLine', true);
    nval('cookieEnabled', true);
    nval('maxTouchPoints', 5);
    nval('hardwareConcurrency', 8);
    nval('deviceMemory', 8);
    nval('webdriver', false);
    nval('pdfViewerEnabled', false);
    nval('doNotTrack', null);
    nval('vendor', 'Google Inc.');
    nval('languages', ['en-US', 'en']);
    nval('plugins', []);
    nval('mimeTypes', []);
    nval('javaEnabled', function () { return false; });
    nval('vibrate', function () { return false; });
    // Screen Wake Lock: the app keeps the screen on while the page holds a sentinel; it is
    // released by release() or when the page goes away.
    if (typeof g.__nirvanaWakeLock === 'function') {
      var WakeLockSentinel = function WakeLockSentinel() { throw new TypeError('Illegal constructor'); };
      var WLP = WakeLockSentinel.prototype;
      if (g.EventTarget) Object.setPrototypeOf(WLP, g.EventTarget.prototype);
      WLP.release = function () {
        var s = this;
        if (!s._released) {
          s._released = true;
          g.__nirvanaWakeLock(-1);
          setTimeout(function () {
            var ev = new g.Event('release');
            // EventTarget's dispatch also runs `onrelease`.
            if (typeof s.dispatchEvent === 'function') s.dispatchEvent(ev);
            else if (typeof s.onrelease === 'function') s.onrelease(ev);
          }, 0);
        }
        return Promise.resolve();
      };
      Object.defineProperty(WLP, 'released', { get: function () { return !!this._released; }, configurable: true });
      Object.defineProperty(WLP, 'type', { get: function () { return 'screen'; }, configurable: true });
      g.WakeLockSentinel = WakeLockSentinel;
      nval('wakeLock', {
        request: function (type) {
          var t = type === undefined ? 'screen' : String(type);
          if (t !== 'screen') return Promise.reject(new TypeError("Failed to execute 'request' on 'WakeLock': The provided value '" + t + "' is not a valid enum value of type WakeLockType."));
          if (g.document && g.document.visibilityState !== 'visible') return Promise.reject(new g.DOMException('The requesting page is not visible', 'NotAllowedError'));
          var s = Object.create(WLP);
          s._released = false; s.onrelease = null;
          if (g.EventTarget) { try { g.EventTarget.call(s); } catch (e) {} }
          g.__nirvanaWakeLock(1);
          return Promise.resolve(s);
        }
      });
    }
    // Web Share: title, text and an http(s) url go to the app's share sheet after a tap.
    function shareData(data) {
      if (!data || typeof data !== 'object') throw new TypeError("Failed to execute 'share' on 'Navigator': No known share data fields supplied.");
      var out = { title: data.title === undefined ? '' : String(data.title), text: data.text === undefined ? '' : String(data.text), url: '' };
      if (data.files !== undefined && data.files.length) throw new TypeError('Sharing files is not supported.');
      if (data.url !== undefined) {
        var u;
        try { u = new g.URL(String(data.url), g.document && g.document.baseURI || undefined); } catch (e) { throw new TypeError("Failed to execute 'share' on 'Navigator': Invalid URL"); }
        if (!/^https?:$/.test(u.protocol)) throw new TypeError("Failed to execute 'share' on 'Navigator': Invalid URL");
        out.url = u.href;
      }
      if (data.title === undefined && data.text === undefined && data.url === undefined) throw new TypeError("Failed to execute 'share' on 'Navigator': No known share data fields supplied.");
      return out;
    }
    nval('share', function (data) {
      var d;
      try { d = shareData(data); } catch (e) { return Promise.reject(e); }
      if (typeof g.__nirvanaShare !== 'function' || !g.__nirvanaShare(d.title, d.text, d.url)) {
        return Promise.reject(new g.DOMException("Failed to execute 'share' on 'Navigator': Must be handling a user gesture to perform a share request.", 'NotAllowedError'));
      }
      return Promise.resolve();
    });
    nval('canShare', function (data) { try { shareData(data); return typeof g.__nirvanaShare === 'function'; } catch (e) { return false; } });
    // Async Clipboard: writing goes to the device clipboard after a tap; the page may not
    // read the clipboard.
    function clipWrite(text) {
      return typeof g.__nirvanaClipboardWrite === 'function' && g.__nirvanaClipboardWrite(String(text));
    }
    var notAllowed = function (what) { return Promise.reject(new g.DOMException('Clipboard ' + what + ' is not allowed: the page needs a recent tap (write) and cannot read the clipboard.', 'NotAllowedError')); };
    nval('clipboard', {
      writeText: function (text) { return clipWrite(text) ? Promise.resolve() : notAllowed('write'); },
      write: function (items) {
        var item = items && items[0];
        if (!item || typeof item.getType !== 'function' || !item.types || item.types.indexOf('text/plain') < 0) return notAllowed('write');
        // Text is taken while the tap still counts, then copied.
        return Promise.resolve(item.getType('text/plain')).then(function (b) { return typeof b === 'string' ? b : b.text(); })
          .then(function (t) { if (!clipWrite(t)) throw new g.DOMException('Clipboard write is not allowed.', 'NotAllowedError'); });
      },
      readText: function () { return notAllowed('read'); },
      read: function () { return notAllowed('read'); },
      addEventListener: function () {}, removeEventListener: function () {}
    });
    if (typeof g.ClipboardItem === 'undefined') {
      g.ClipboardItem = function ClipboardItem(items) {
        this._items = items || {}; this.types = Object.keys(this._items); this.presentationStyle = 'unspecified';
      };
      g.ClipboardItem.prototype.getType = function (t) {
        if (!(t in this._items)) return Promise.reject(new g.DOMException('The type was not found', 'NotFoundError'));
        var v = this._items[t];
        return Promise.resolve(v).then(function (x) { return typeof x === 'string' ? new g.Blob([x], { type: t }) : x; });
      };
      g.ClipboardItem.supports = function (t) { return t === 'text/plain'; };
    }
    nval('permissions', g.__nirvanaPermissionsApi || { query: function () { return Promise.resolve({ state: 'prompt', onchange: null, addEventListener: function () {} }); } });
    nval('serviceWorker', { register: function () { return Promise.reject(new Error('Service workers are not supported')); }, getRegistrations: function () { return Promise.resolve([]); }, getRegistration: function () { return Promise.resolve(undefined); }, ready: new Promise(function () {}), controller: null, addEventListener: function () {} });
    nval('storage', { estimate: function () { return Promise.resolve({ quota: 0, usage: 0 }); }, persist: function () { return Promise.resolve(false); }, persisted: function () { return Promise.resolve(false); } });
    nval('connection', { effectiveType: '4g', downlink: 10, rtt: 50, saveData: false, addEventListener: function () {} });
    nval('mediaDevices', { enumerateDevices: function () { return Promise.resolve([]); }, getUserMedia: function () { return Promise.reject(new g.DOMException('Not allowed', 'NotAllowedError')); }, addEventListener: function () {} });
    nval('geolocation', { getCurrentPosition: function (_s, e) { if (typeof e === 'function') setTimeout(function () { e({ code: 1, message: 'User denied Geolocation' }); }, 0); }, watchPosition: function () { return 0; }, clearWatch: function () {} });
    // Real user activation: a tap the engine delivered in the last few seconds.
    var activation = {};
    ['isActive', 'hasBeenActive'].forEach(function (k, i) {
      Object.defineProperty(activation, k, {
        get: function () { try { return !!__nirvanaUserActivation()[i]; } catch (e) { return false; } },
        enumerable: true
      });
    });
    nval('userActivation', activation);
    nval('scheduling', { isInputPending: function () { return false; } });
  }
})();

// Named access on Window (`<div id="menu">` is the global `menu`). The names live on a
// plain object between the global object and Object.prototype, as the spec's
// WindowProperties object does, so the page's own globals shadow them. The engine
// fills it through __nirvanaNamedApply(removedNames, [name, element, ...]).
(function () {
  var g = globalThis;
  if (typeof g.__nirvanaNamedApply === 'function') return;
  var holder = Object.create(Object.getPrototypeOf(g));
  try {
    Object.setPrototypeOf(g, holder);
  } catch (e) {
    return;
  }
  if (Object.getPrototypeOf(g) !== holder) return;
  var hasOwn = Object.prototype.hasOwnProperty;
  var defineProperty = Object.defineProperty;
  // Named properties are live (HTML 7.2.2.3): script that adds or moves an element
  // sees it at once, before the next sync. The id lookup runs on each read; the element
  // found at the last sync answers for `name=` matches. Assigning the global makes an
  // own property of the window that hides the name, as in browsers.
  function named(name, el) {
    return {
      get: function () {
        var d = g.document;
        var live = d && typeof d.getElementById === 'function' ? d.getElementById(name) : null;
        return live || el;
      },
      set: function (v) {
        defineProperty(g, name, { value: v, writable: true, configurable: true, enumerable: true });
      },
      configurable: true,
      enumerable: false
    };
  }
  Object.defineProperty(g, '__nirvanaNamedApply', {
    value: function (removes, adds) {
      for (var i = 0; i < removes.length; i++) {
        if (hasOwn.call(holder, removes[i])) delete holder[removes[i]];
      }
      for (var j = 0; j + 1 < adds.length; j += 2) {
        defineProperty(holder, adds[j], named(adds[j], adds[j + 1]));
      }
    },
    writable: false, configurable: false, enumerable: false
  });

  // ---- Session history (HTML §7.4): history.pushState / replaceState / go and fragment
  // navigation change the document's URL in place, keep a stack of entries for this
  // document, and fire popstate / hashchange when moving between them. ----
  (function () {
    if (typeof g.__nirvanaSetDocumentUrl !== 'function' || !g.location) return;
    var MAX_ENTRIES = 50;
    var entries = [{ url: String(g.location.href), state: null }], index = 0, restoration = 'auto';
    function securityError(method, url) {
      return new g.DOMException("Failed to execute '" + method + "' on 'History': A history state object with URL '" +
        url + "' cannot be created in a document with origin '" + g.location.origin + "' and URL '" + g.location.href + "'.", 'SecurityError');
    }
    function sameDocumentTarget(url, method) {
      var cur = new g.URL(String(g.location.href));
      if (url === undefined || url === null) return cur.href;
      var u;
      try { u = new g.URL(String(url), cur.href); } catch (e) { throw securityError(method, String(url)); }
      // Same origin only; a document with an opaque origin (file:, data:) may change only
      // its query and fragment.
      var opaque = cur.origin === 'null' || !cur.origin;
      if (u.protocol !== cur.protocol) throw securityError(method, u.href);
      if (opaque ? (u.href.split(/[?#]/)[0] !== cur.href.split(/[?#]/)[0]) : u.origin !== cur.origin) throw securityError(method, u.href);
      return u.href;
    }
    function cloneState(s) {
      if (s === undefined || s === null) return null;
      return typeof g.structuredClone === 'function' ? g.structuredClone(s) : s;
    }
    function addEntry(url, state) {
      entries.splice(index + 1);
      entries.push({ url: url, state: state });
      index = entries.length - 1;
      if (entries.length > MAX_ENTRIES) { entries.shift(); index--; }
    }
    function noHash(u) { var i = u.indexOf('#'); return i < 0 ? u : u.slice(0, i); }
    function scrollToFragment(url) {
      // The engine scrolls to the fragment's target and sets :target, as for a tapped link.
      if (url.indexOf('#') >= 0 && typeof g.__nirvanaNavigate === 'function') g.__nirvanaNavigate(url);
    }
    function fireHashChange(oldURL, newURL) {
      g.setTimeout(function () {
        g.dispatchEvent(new g.HashChangeEvent('hashchange', { oldURL: oldURL, newURL: newURL }));
      }, 0);
    }
    function traverse(target) {
      if (target < 0 || target >= entries.length || target === index) return;
      var oldURL = entries[index].url, e = entries[target];
      index = target;
      g.__nirvanaSetDocumentUrl(e.url);
      g.dispatchEvent(new g.PopStateEvent('popstate', { state: e.state }));
      if (noHash(oldURL) === noHash(e.url) && oldURL !== e.url) {
        scrollToFragment(e.url);
        g.dispatchEvent(new g.HashChangeEvent('hashchange', { oldURL: oldURL, newURL: e.url }));
      }
    }
    function History() { throw new TypeError('Illegal constructor'); }
    var HSP = History.prototype;
    function acc(name, get, set) { Object.defineProperty(HSP, name, { get: get, set: set, configurable: true, enumerable: true }); }
    acc('length', function () { return entries.length; });
    acc('state', function () { return entries[index].state; });
    acc('scrollRestoration', function () { return restoration; }, function (v) { if (v === 'auto' || v === 'manual') restoration = v; });
    HSP.pushState = function pushState(state, unused, url) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'pushState' on 'History': 2 arguments required.");
      var href = sameDocumentTarget(url, 'pushState');
      addEntry(href, cloneState(state));
      g.__nirvanaSetDocumentUrl(href);
    };
    HSP.replaceState = function replaceState(state, unused, url) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'replaceState' on 'History': 2 arguments required.");
      var href = sameDocumentTarget(url, 'replaceState');
      entries[index] = { url: href, state: cloneState(state) };
      g.__nirvanaSetDocumentUrl(href);
    };
    HSP.go = function go(delta) {
      var d = Math.trunc(Number(delta) || 0);
      if (d === 0) { g.location.reload(); return; }
      var target = index + d;
      g.setTimeout(function () { traverse(target); }, 0);
    };
    HSP.back = function back() { this.go(-1); };
    HSP.forward = function forward() { this.go(1); };
    History.prototype.constructor = History;
    g.History = History;
    var history = Object.create(HSP);
    Object.defineProperty(g, 'history', { value: history, writable: true, configurable: true, enumerable: true });
    // The app's back and forward buttons step through this document's entries first:
    // true when there was an entry to move to.
    g.__nirvanaHistoryStep = function (d) {
      var target = index + d;
      if (target < 0 || target >= entries.length) return false;
      traverse(target);
      return true;
    };
    // Navigate to a fragment (HTML §7.4.2.3.3): a new entry, the URL changes in place, the
    // page scrolls to the target, and hashchange follows.
    function fragmentNavigate(href, replace) {
      var oldURL = String(g.location.href);
      if (replace) entries[index] = { url: href, state: null };
      else if (href !== oldURL) addEntry(href, null);
      g.__nirvanaSetDocumentUrl(href);
      scrollToFragment(href);
      if (href !== oldURL) fireHashChange(oldURL, href);
    }
    g.__nirvanaFragmentNavigate = fragmentNavigate;
    // location's setters (HTML §7.2.4): the new URL from the current one, then a fragment
    // navigation when only the fragment changes, else a navigation.
    g.__nirvanaLocationSet = function (prop, value) {
      var cur = String(g.location.href), u;
      if (prop === 'href' || prop === 'assign' || prop === 'replace') {
        try { u = new g.URL(String(value), cur); } catch (e) {
          throw new TypeError("Failed to set the 'href' property on 'Location': '" + value + "' is not a valid URL.");
        }
      } else {
        u = new g.URL(cur);
        var v = String(value);
        if (prop === 'hash' && v !== '' && v.charAt(0) !== '#') v = '#' + v;
        try { u[prop] = v; } catch (e) { return; }
        if (prop === 'hash' && u.hash === '' ) u = new g.URL(noHash(cur) + '#');
      }
      var href = u.href;
      if (u.protocol !== 'javascript:' && noHash(href) === noHash(cur) && href.indexOf('#') >= 0) {
        fragmentNavigate(href, prop === 'replace');
        return;
      }
      g.__nirvanaNavigate(href);
    };
  })();
})();
