// ECMA-402 (`Intl`): the part that runs with the prelude in every realm. It captures the
// intrinsics that intl.js uses and installs a lazy `globalThis.Intl` getter; intl.js itself is
// compiled only on first access (see the comment there).
(function () {
  'use strict';
  var g = globalThis;
  var O = Object;
  var defProp = O.defineProperty;
  var getOwnDesc = O.getOwnPropertyDescriptor;
  var objCreate = O.create;
  var getProto = O.getPrototypeOf;
  var objFreeze = O.freeze;
  var isArrayFn = Array.isArray;
  var FunctionProto = Function.prototype;
  var uncurry = FunctionProto.bind.bind(FunctionProto.call);
  var reflectApply = Reflect.apply;
  var reflectHas = Reflect.has;
  var reflectConstruct = Reflect.construct;
  var WM = WeakMap;
  var wmGet = uncurry(WM.prototype.get);
  var wmSet = uncurry(WM.prototype.set);
  var wmHas = uncurry(WM.prototype.has);
  var strLower = uncurry(String.prototype.toLowerCase);
  var strUpper = uncurry(String.prototype.toUpperCase);
  var nativeLocaleLower = uncurry(String.prototype.toLocaleLowerCase);
  var nativeLocaleUpper = uncurry(String.prototype.toLocaleUpperCase);
  var strSlice = uncurry(String.prototype.slice);
  var strIndexOf = uncurry(String.prototype.indexOf);
  var strCharCode = uncurry(String.prototype.charCodeAt);
  var numToString = uncurry(Number.prototype.toString);
  var MathFloor = Math.floor;
  var MathAbs = Math.abs;
  var MathMin = Math.min;
  var MathMax = Math.max;
  var NumberIsNaN = Number.isNaN;
  var NumberIsFinite = Number.isFinite;
  var NativeNumber = Number;
  var NativeString = String;
  var NativeDate = Date;
  var dateNow = Date.now;
  var dateValueOf = uncurry(Date.prototype.valueOf);
  var SymbolIterator = Symbol.iterator;
  var SymbolToStringTag = Symbol.toStringTag;
  var TypeErr = TypeError;
  var RangeErr = RangeError;

  // Native hooks (see `intl::mod`). Captured now; they stay on the global object for the
  // embedders that already use them.
  var H = {
    canon: g.__pritiIntlCanonicalize, likely: g.__pritiIntlLikely, info: g.__pritiIntlLocaleInfo,
    nfFmt: g.__pritiIntlNfFormat, nfPrepare: g.__pritiIntlNfPrepare, nfParts: g.__pritiIntlNfParts, nfRange: g.__pritiIntlNfRange,
    dtfFmt: g.__pritiIntlDtfFormat, dtfParts: g.__pritiIntlDtfParts, dtfRange: g.__pritiIntlDtfRange, dtfResolve: g.__pritiIntlDtfResolve, temporalEpochMs: g.__pritiIntlTemporalEpochMs, temporalCalClash: g.__pritiIntlTemporalCalendarClash, temporalKind: g.__pritiIntlTemporalKind, zonedTimeZone: g.__pritiIntlZonedTimeZone,
    plural: g.__pritiIntlPluralSelect, pluralRange: g.__pritiIntlPluralRange, collate: g.__pritiIntlColCompare, colPrepare: g.__pritiIntlColPrepare, colBind: g.__pritiIntlColBind, caseMap: g.__pritiIntlCaseMap, realmIntl: g.__pritiIntlRealmIntl,
    rtf: g.__pritiIntlRtfFormat, rtfParts: g.__pritiIntlRtfParts, list: g.__pritiIntlListParts, duration: g.__pritiIntlDurationParts,
    dn: g.__pritiIntlDisplayName, seg: g.__pritiIntlSegment
  };
  var SymbolToPrimitive = Symbol.toPrimitive;
  var loadIntl = g.__pritiIntlLoad;
  // Spec-internal entry points that intl.js fills in (e.g. `numberToLocale`).
  var INTERNAL = objCreate(null);
  var intlValue;
  // The realm's %Intl%: made once, whether through `globalThis.Intl` or a toLocaleString.
  function getIntl() {
    if (intlValue === undefined) {
      var makeIntl = loadIntl()(
        g, O, defProp, getOwnDesc, objCreate, getProto, objFreeze, isArrayFn, FunctionProto, uncurry,
        reflectApply, reflectHas, reflectConstruct, WM, wmGet, wmSet, wmHas, strLower, strUpper,
        strSlice, strIndexOf, strCharCode, numToString, MathFloor, MathAbs, MathMin, MathMax,
        NumberIsNaN, NumberIsFinite, NativeNumber, NativeString, NativeDate, dateNow, dateValueOf,
        SymbolIterator, SymbolToStringTag, TypeErr, RangeErr, H, SymbolToPrimitive, INTERNAL
      );
      intlValue = makeIntl();
    }
    return intlValue;
  }

  if (!O.prototype.hasOwnProperty.call(g, 'Intl') && typeof H.canon === 'function' && typeof loadIntl === 'function') {
    var settle = function (v) { defProp(g, 'Intl', { value: v, writable: true, configurable: true, enumerable: false }); };
    defProp(g, 'Intl', {
      get: function () {
        var v = getIntl();
        settle(v);
        return v;
      },
      set: settle,
      configurable: true,
      enumerable: false
    });
    // String.prototype.localeCompare compares as a new Intl.Collator would (ECMA-402 §19.1.1).
    defProp(String.prototype, 'localeCompare', {
      value: function localeCompare(that) {
        if (this === undefined || this === null) throw new TypeErr('String.prototype.localeCompare called on null or undefined');
        var s = NativeString(this);
        var t = NativeString(that);
        getIntl();
        return INTERNAL.localeCompare(s, t, arguments[1], arguments[2]);
      },
      writable: true, configurable: true, enumerable: false
    });
    // toLocaleLowerCase and toLocaleUpperCase map case by the requested locale's language
    // (ECMA-402 §19.1.2, §19.1.3). The default locale's language is looked up once.
    var defaultCaseLanguage;
    function caseLanguage(locales) {
      if (locales === undefined && defaultCaseLanguage !== undefined) return defaultCaseLanguage;
      getIntl();
      var lang = INTERNAL.caseLanguage(locales);
      if (locales === undefined) defaultCaseLanguage = lang;
      return lang;
    }
    defProp(String.prototype, 'toLocaleLowerCase', {
      value: function toLocaleLowerCase() {
        if (this === undefined || this === null) throw new TypeErr('String.prototype.toLocaleLowerCase called on null or undefined');
        var s = NativeString(this);
        var lang = caseLanguage(arguments[0]);
        return lang === 'und' ? nativeLocaleLower(s) : H.caseMap(s, lang, false);
      },
      writable: true, configurable: true, enumerable: false
    });
    defProp(String.prototype, 'toLocaleUpperCase', {
      value: function toLocaleUpperCase() {
        if (this === undefined || this === null) throw new TypeErr('String.prototype.toLocaleUpperCase called on null or undefined');
        var s = NativeString(this);
        var lang = caseLanguage(arguments[0]);
        return lang === 'und' ? nativeLocaleUpper(s) : H.caseMap(s, lang, true);
      },
      writable: true, configurable: true, enumerable: false
    });
    // Number and BigInt toLocaleString go through Intl.NumberFormat (ECMA-402 §19.2, §20.1).
    var numValueOf = uncurry(Number.prototype.valueOf);
    defProp(Number.prototype, 'toLocaleString', {
      value: function toLocaleString() {
        var x = numValueOf(this);
        getIntl();
        return INTERNAL.numberToLocale(x, arguments[0], arguments[1]);
      },
      writable: true, configurable: true, enumerable: false
    });
    // Date.prototype.toLocaleString, toLocaleDateString and toLocaleTimeString (native).
    defProp(g, '__pritiIntlDateToLocale', { value: function (t, l, o, required, defaults) {
      getIntl();
      return INTERNAL.dateToLocale(t, l, o, required, defaults);
    } });
    // The toLocaleString of the Temporal date and time classes (native) formats through this.
    defProp(g, '__pritiIntlTemporalToLocale', { value: function (x, l, o) {
      getIntl();
      return INTERNAL.temporalToLocale(x, l, o);
    } });
    // Temporal.Duration.prototype.toLocaleString (native) formats through this.
    defProp(g, '__pritiIntlDurationToLocale', { value: function (d, l, o) {
      getIntl();
      return INTERNAL.durationToLocale(d, l, o);
    } });
    if (typeof BigInt === 'function') {
      var bigValueOf = uncurry(BigInt.prototype.valueOf);
      defProp(BigInt.prototype, 'toLocaleString', {
        value: function toLocaleString() {
          var x = bigValueOf(this);
          getIntl();
          return INTERNAL.numberToLocale(x, arguments[0], arguments[1]);
        },
        writable: true, configurable: true, enumerable: false
      });
    }
  }
})();
