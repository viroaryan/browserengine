// ECMA-402 (Intl) for priti12, the JavaScript half.
//
// This file is compiled lazily, once per thread, on the first access to `globalThis.Intl`.
// `intl_boot.js` runs with the prelude in every realm: it captures the intrinsics used here
// up front, so later changes to built-in prototypes by user code (test262's `taintArray`,
// setters on Object.prototype, ...) cannot change how Intl behaves, and installs the lazy
// `Intl` getter. The getter asks the native `__pritiIntlLoad` hook for this script, whose
// completion value is the function below, calls it with the captured intrinsics and then
// calls the returned `makeIntl`. Realms (and programs) that never use Intl do not parse or
// compile any of it.
//
// The spec machinery lives here: locale lists, ResolveLocale, option reading in spec
// order, internal slots, resolvedOptions, the constructors and their prototypes. Locale
// identifier work (UTS #35 canonicalisation, likely subtags, CLDR region data) and the
// actual formatting, collation, plural rules and segmentation are native hooks in
// `priti12::intl`.
(function (
  g, O, defProp, getOwnDesc, objCreate, getProto, objFreeze, isArrayFn, FunctionProto, uncurry,
  reflectApply, reflectHas, reflectConstruct, WM, wmGet, wmSet, wmHas, strLower, strUpper,
  strSlice, strIndexOf, strCharCode, numToString, MathFloor, MathAbs, MathMin, MathMax,
  NumberIsNaN, NumberIsFinite, NativeNumber, NativeString, NativeDate, dateNow, dateValueOf,
  SymbolIterator, SymbolToStringTag, TypeErr, RangeErr, H, SymbolToPrimitive, INTERNAL
) {
  'use strict';

  // ---- Small helpers that never touch user-modifiable prototypes ------------------------

  function cdp(o, k, v) {
    defProp(o, k, { value: v, writable: true, enumerable: true, configurable: true });
    return o;
  }
  function hidden(o, k, v) {
    defProp(o, k, { value: v, writable: true, enumerable: false, configurable: true });
  }
  // One descriptor for every lpush: it has no prototype, so reading it runs no script code,
  // and reusing it saves an allocation on the hottest helper here.
  var PUSH_DESC = objCreate(null);
  PUSH_DESC.writable = true;
  PUSH_DESC.enumerable = true;
  PUSH_DESC.configurable = true;
  function lpush(list, v) {
    PUSH_DESC.value = v;
    defProp(list, list.length, PUSH_DESC);
    PUSH_DESC.value = undefined;
  }
  function lhas(list, v) {
    for (var i = 0; i < list.length; i++) if (list[i] === v) return true;
    return false;
  }
  function ljoin(list, sep) {
    var s = '';
    for (var i = 0; i < list.length; i++) s += (i ? sep : '') + list[i];
    return s;
  }
  function lsort(list) {
    for (var i = 1; i < list.length; i++) {
      var v = list[i], j = i - 1;
      while (j >= 0 && list[j] > v) { list[j + 1] = list[j]; j--; }
      list[j + 1] = v;
    }
    return list;
  }
  function split(s, sep) {
    var out = [], start = 0;
    for (;;) {
      var i = strIndexOf(s, sep, start);
      if (i < 0) { lpush(out, strSlice(s, start)); return out; }
      lpush(out, strSlice(s, start, i));
      start = i + sep.length;
    }
  }
  // CreateArrayFromList, with a fresh array that has the realm's Array.prototype.
  function arrayFrom(list) {
    var a = [];
    for (var i = 0; i < list.length; i++) lpush(a, list[i]);
    return a;
  }
  function isObject(v) {
    return v !== null && (typeof v === 'object' || typeof v === 'function');
  }
  function toObject(v) {
    if (v == null) throw new TypeErr('Cannot convert undefined or null to object');
    return O(v);
  }
  function toStr(v) {
    if (typeof v === 'symbol') throw new TypeErr('Cannot convert a Symbol value to a string');
    return NativeString(v);
  }
  function toNum(v) {
    return +v;
  }
  function toLength(v) {
    var n = toNum(v);
    if (NumberIsNaN(n) || n <= 0) return 0;
    n = n < 0 ? -MathFloor(-n) : MathFloor(n);
    return n > 9007199254740991 ? 9007199254740991 : n;
  }
  function setLength(f, n) {
    defProp(f, 'length', { value: n, writable: false, enumerable: false, configurable: true });
    return f;
  }
  function setName(f, n) {
    defProp(f, 'name', { value: n, writable: false, enumerable: false, configurable: true });
    return f;
  }
  function asciiLower(s) {
    var out = '';
    for (var i = 0; i < s.length; i++) {
      var c = strCharCode(s, i);
      out += c >= 65 && c <= 90 ? NativeString.fromCharCode(c + 32) : s[i];
    }
    return out;
  }
  function asciiUpper(s) {
    var out = '';
    for (var i = 0; i < s.length; i++) {
      var c = strCharCode(s, i);
      out += c >= 97 && c <= 122 ? NativeString.fromCharCode(c - 32) : s[i];
    }
    return out;
  }
  function isAlpha(c) { return (c >= 65 && c <= 90) || (c >= 97 && c <= 122); }
  function isDigit(c) { return c >= 48 && c <= 57; }
  function allChars(s, pred) {
    for (var i = 0; i < s.length; i++) if (!pred(strCharCode(s, i))) return false;
    return true;
  }
  function isAlnum(c) { return isAlpha(c) || isDigit(c); }

  // ---- Internal slots ---------------------------------------------------------------------

  var SLOTS = new WM();
  // OrdinaryHasInstance(C, O) for Intl's own constructors: a prototype-chain walk, without
  // the Symbol.hasInstance lookup that `instanceof` makes.
  function ordinaryHasInstance(C, o) {
    if (!isObject(o)) return false;
    var p = getOwnDesc(C, 'prototype').value;
    for (o = getProto(o); o !== null; o = getProto(o)) {
      if (o === p) return true;
    }
    return false;
  }
  function slotsOf(obj, kind) {
    if (isObject(obj) && wmHas(SLOTS, obj)) {
      var s = wmGet(SLOTS, obj);
      if (s.kind === kind) return s;
    }
    return null;
  }
  function requireSlots(obj, kind, method) {
    var s = slotsOf(obj, kind);
    if (s === null) {
      throw new TypeErr('Method Intl.' + kind + '.prototype.' + method + ' called on incompatible receiver');
    }
    return s;
  }
  function newSlots(obj, kind) {
    var s = objCreate(null);
    s.kind = kind;
    wmSet(SLOTS, obj, s);
    return s;
  }

  // GetPrototypeFromConstructor: newTarget.prototype, or the intrinsic default when that
  // is not an object (falling back to the realm of newTarget is not observable here).
  // The prototypes of the Intl constructors, by constructor name (see defCtor).
  var CTOR_PROTOS = [];
  // GetPrototypeFromConstructor: when newTarget has no prototype object, the intrinsic comes
  // from newTarget's own realm (GetFunctionRealm), not the running one.
  function protoFrom(newTarget, fallback) {
    var p = newTarget.prototype;
    if (isObject(p)) return p;
    var otherIntl = H.realmIntl(newTarget);
    if (otherIntl === undefined) return fallback;
    for (var i = 0; i < CTOR_PROTOS.length; i += 2) {
      if (CTOR_PROTOS[i + 1] === fallback) {
        var other = otherIntl[CTOR_PROTOS[i]];
        if (other !== undefined && isObject(other.prototype)) return other.prototype;
      }
    }
    return fallback;
  }

  // ---- Options (ECMA-402 §9.2) -------------------------------------------------------------

  function coerceOptionsToObject(options) {
    return options === undefined ? objCreate(null) : toObject(options);
  }
  function getOptionsObject(options) {
    if (options === undefined) return objCreate(null);
    if (isObject(options)) return options;
    throw new TypeErr('Options must be an object');
  }
  // GetOption(options, property, type, values, default). `values` is a list or undefined.
  function getOption(options, property, type, values, fallback) {
    var value = options[property];
    if (value === undefined) return fallback;
    if (type === 'boolean') value = !!value;
    else if (type === 'number') {
      value = toNum(value);
      if (NumberIsNaN(value)) throw new RangeErr(property + ' value is out of range.');
    } else value = toStr(value);
    if (values !== undefined && !lhas(values, value)) {
      throw new RangeErr('Value ' + value + ' out of range for ' + property);
    }
    return value;
  }
  function defaultNumberOption(value, minimum, maximum, fallback) {
    if (value === undefined) return fallback;
    value = toNum(value);
    if (NumberIsNaN(value) || value < minimum || value > maximum) {
      throw new RangeErr('Value ' + value + ' out of range [' + minimum + ', ' + maximum + ']');
    }
    return MathFloor(value);
  }
  function getNumberOption(options, property, minimum, maximum, fallback) {
    return defaultNumberOption(options[property], minimum, maximum, fallback);
  }
  // A Unicode `type` value: (3*8alphanum) *("-" (3*8alphanum)).
  function isUnicodeType(s) {
    if (s === '') return false;
    var parts = split(s, '-');
    for (var i = 0; i < parts.length; i++) {
      var p = parts[i];
      if (p.length < 3 || p.length > 8 || !allChars(p, isAlnum)) return false;
    }
    return true;
  }

  // ---- Locales (ECMA-402 §9.2) --------------------------------------------------------------

  // Canonical forms of recently seen tags. Canonicalization is a pure function of the tag,
  // and pages ask for the same few tags over and over.
  var CANON_CACHE = objCreate(null), CANON_COUNT = 0;
  function canonicalizeTag(tag) {
    var c = CANON_CACHE[tag];
    if (c !== undefined) return c;
    c = H.canon(tag);
    if (c === null) throw new RangeErr('Incorrect locale information provided: ' + tag);
    if (CANON_COUNT >= 512) { CANON_CACHE = objCreate(null); CANON_COUNT = 0; }
    CANON_CACHE[tag] = c;
    CANON_COUNT++;
    return c;
  }
  // Formatters made for toLocaleString, localeCompare and the like when no options are
  // given: with an undefined or string locale, making one runs no script code, so the same
  // arguments always give the same formatter and it can be reused.
  var QUICK = objCreate(null), QUICK_COUNT = 0;
  function quickKey(kind, locales, options) {
    if (options !== undefined) return undefined;
    if (locales === undefined) return kind;
    if (typeof locales === 'string') return kind + '|' + locales;
    return undefined;
  }
  function quickSet(key, v) {
    if (key === undefined) return v;
    if (QUICK_COUNT >= 256) { QUICK = objCreate(null); QUICK_COUNT = 0; }
    QUICK[key] = v;
    QUICK_COUNT++;
    return v;
  }
  // The tag of an `Intl.Locale`, or undefined.
  var localeTagOf = null;
  function canonicalizeLocaleList(locales) {
    var seen = [];
    if (locales === undefined) return seen;
    // A single string: the one-element list the steps below would make from it.
    if (typeof locales === 'string') {
      lpush(seen, canonicalizeTag(locales));
      return seen;
    }
    var o;
    if (typeof locales === 'string' || (localeTagOf !== null && localeTagOf(locales) !== undefined)) {
      o = [locales];
    } else {
      o = toObject(locales);
    }
    var len = toLength(o.length);
    for (var k = 0; k < len; k++) {
      var pk = toStr(k);
      if (reflectHas(o, pk)) {
        var kValue = o[pk];
        if (typeof kValue !== 'string' && !isObject(kValue)) {
          throw new TypeErr('Language ID should be string or object.');
        }
        var t = localeTagOf !== null ? localeTagOf(kValue) : undefined;
        var tag = t !== undefined ? t : toStr(kValue);
        var canonical = canonicalizeTag(tag);
        if (!lhas(seen, canonical)) lpush(seen, canonical);
      }
    }
    return seen;
  }

  // The locales this implementation has data for (its CLDR subset).
  var AVAILABLE = H.info('available');
  // The same list as a lookup table (BestAvailableLocale runs on every constructor call).
  var AVAILABLE_SET = objCreate(null);
  for (var ai = 0; ai < AVAILABLE.length; ai++) AVAILABLE_SET[AVAILABLE[ai]] = true;
  // Removes Unicode extensions: the base for locale matching.
  function removeUnicodeExtension(locale) {
    var i = strIndexOf(locale, '-u-');
    if (i < 0) return locale;
    // `-u-` inside a private use part is not an extension.
    var x = strIndexOf(locale, '-x-');
    if (x >= 0 && x < i) return locale;
    var rest = strSlice(locale, i + 3), end = rest.length, j = 0;
    while (j < rest.length) {
      var dash = strIndexOf(rest, '-', j);
      var sub = dash < 0 ? strSlice(rest, j) : strSlice(rest, j, dash);
      if (sub.length === 1) { end = j - 1; break; }
      if (dash < 0) break;
      j = dash + 1;
    }
    return strSlice(locale, 0, i) + (end < rest.length ? strSlice(rest, end) : '');
  }
  function unicodeExtensionOf(locale) {
    var i = strIndexOf(locale, '-u-');
    if (i < 0) return '';
    var x = strIndexOf(locale, '-x-');
    if (x >= 0 && x < i) return '';
    var base = removeUnicodeExtension(locale);
    var tail = strSlice(locale, i);
    var baseTail = strSlice(base, i);
    return strSlice(tail, 0, tail.length - baseTail.length);
  }
  // Lookup tables for the other available-locale lists (Collator, PluralRules, case
  // mapping), made on first use. The lists never change once made.
  var AVAILABLE_SETS = new WM();
  function availableSet(list) {
    if (list === AVAILABLE) return AVAILABLE_SET;
    var set = wmGet(AVAILABLE_SETS, list);
    if (set === undefined) {
      set = objCreate(null);
      for (var i = 0; i < list.length; i++) set[list[i]] = true;
      wmSet(AVAILABLE_SETS, list, set);
    }
    return set;
  }
  function bestAvailableLocale(available, locale) {
    var set = availableSet(available);
    var candidate = locale;
    for (;;) {
      if (set[candidate] === true) return candidate;
      var pos = candidate.length;
      for (;;) {
        pos = candidate.lastIndexOf('-', pos - 1);
        if (pos < 0) return undefined;
        if (pos >= 2 && candidate[pos - 2] === '-') { pos -= 2; continue; }
        break;
      }
      candidate = strSlice(candidate, 0, pos);
    }
  }
  function lookupMatcher(available, requested) {
    for (var i = 0; i < requested.length; i++) {
      var locale = requested[i];
      var noExt = removeUnicodeExtension(locale);
      var a = bestAvailableLocale(available, noExt);
      if (a !== undefined) return { locale: a, extension: unicodeExtensionOf(locale) };
    }
    return { locale: defaultLocale(), extension: '' };
  }
  var DEFAULT_LOCALE;
  function defaultLocale() {
    if (DEFAULT_LOCALE === undefined) DEFAULT_LOCALE = H.info('default');
    return DEFAULT_LOCALE;
  }
  // UnicodeExtensionComponents: attributes and keywords of a `-u-...` string.
  function unicodeExtensionComponents(ext) {
    var attributes = [], keywords = [];
    var parts = split(strSlice(ext, 3), '-');
    var i = 0;
    while (i < parts.length && parts[i].length !== 2) {
      if (!lhas(attributes, parts[i])) lpush(attributes, parts[i]);
      i++;
    }
    while (i < parts.length) {
      var key = parts[i++], value = '';
      while (i < parts.length && parts[i].length !== 2) {
        value = value === '' ? parts[i] : value + '-' + parts[i];
        i++;
      }
      var dup = false;
      for (var k = 0; k < keywords.length; k++) if (keywords[k].key === key) dup = true;
      if (!dup) lpush(keywords, { key: key, value: value });
    }
    return { attributes: attributes, keywords: keywords };
  }
  function insertUnicodeExtensionAndCanonicalize(locale, attributes, keywords) {
    var ext = '';
    for (var i = 0; i < attributes.length; i++) ext += '-' + attributes[i];
    for (var k = 0; k < keywords.length; k++) {
      ext += '-' + keywords[k].key;
      if (keywords[k].value !== '') ext += '-' + keywords[k].value;
    }
    if (ext === '') return locale;
    var x = strIndexOf(locale, '-x-');
    var head = x < 0 ? locale : strSlice(locale, 0, x);
    var tail = x < 0 ? '' : strSlice(locale, x);
    return canonicalizeTag(head + '-u' + ext + tail);
  }
  // ResolveLocale(availableLocales, requestedLocales, options, relevantExtensionKeys,
  // localeData). `localeData(locale, key)` returns the supported values, default first.
  function resolveLocale(available, requested, options, relevantKeys, localeData) {
    var r = lookupMatcher(available, requested);
    var foundLocale = r.locale;
    var result = objCreate(null);
    result.dataLocale = foundLocale;
    var keywords = [], attributes = [];
    if (r.extension !== '') {
      var comps = unicodeExtensionComponents(r.extension);
      keywords = comps.keywords;
      attributes = comps.attributes;
    }
    var supported = [];
    for (var i = 0; i < relevantKeys.length; i++) {
      var key = relevantKeys[i];
      var keyData = localeData(foundLocale, key);
      var value = keyData[0];
      var supportedKeyword = null;
      for (var k = 0; k < keywords.length; k++) {
        if (keywords[k].key !== key) continue;
        var requestedValue = keywords[k].value;
        if (requestedValue !== '') {
          if (lhas(keyData, requestedValue)) {
            value = requestedValue;
            supportedKeyword = { key: key, value: value };
          }
        } else if (lhas(keyData, 'true')) {
          value = 'true';
          supportedKeyword = { key: key, value: '' };
        }
      }
      var optionsValue = options[key];
      if (typeof optionsValue === 'string') {
        optionsValue = H.info('uvalue', key, asciiLower(optionsValue));
        if (optionsValue === '') optionsValue = 'true';
      }
      if (optionsValue !== undefined && optionsValue !== value && lhas(keyData, optionsValue)) {
        value = optionsValue;
        supportedKeyword = null;
      }
      if (supportedKeyword !== null) lpush(supported, supportedKeyword);
      result[key] = value;
    }
    if (supported.length > 0) {
      foundLocale = insertUnicodeExtensionAndCanonicalize(foundLocale, [], supported);
    }
    result.locale = foundLocale;
    return result;
  }
  // FilterLocales / SupportedLocales: the requested locales the implementation supports.
  function supportedLocales(available, requested, options) {
    options = coerceOptionsToObject(options);
    getOption(options, 'localeMatcher', 'string', ['lookup', 'best fit'], 'best fit');
    var out = [];
    for (var i = 0; i < requested.length; i++) {
      if (bestAvailableLocale(available, removeUnicodeExtension(requested[i])) !== undefined) {
        lpush(out, requested[i]);
      }
    }
    return arrayFrom(out);
  }
  // PluralRules has rules for every CLDR language, more than the other services.
  var PLURAL_AVAILABLE;
  function pluralAvailable() {
    if (PLURAL_AVAILABLE === undefined) PLURAL_AVAILABLE = H.info('available', 'plural');
    return PLURAL_AVAILABLE;
  }
  // Collator also has the locales that only have collation data (CLDR tailorings).
  var COLLATOR_AVAILABLE;
  function collatorAvailable() {
    if (COLLATOR_AVAILABLE === undefined) COLLATOR_AVAILABLE = H.info('available', 'collator');
    return COLLATOR_AVAILABLE;
  }
  function makeSupportedLocalesOf(availableFn) {
    return setLength(setName(function (locales) {
      var options = arguments.length > 1 ? arguments[1] : undefined;
      return supportedLocales(availableFn === undefined ? AVAILABLE : availableFn(), canonicalizeLocaleList(locales), options);
    }, 'supportedLocalesOf'), 1);
  }
  // Locale data helpers shared by the services.
  function regionOf(locale) {
    var max = H.likely(removeUnicodeExtension(locale), true);
    var parts = split(max, '-');
    for (var i = 1; i < parts.length; i++) {
      var p = parts[i];
      if (p.length === 1) break;
      if ((p.length === 2 && allChars(p, isAlpha)) || (p.length === 3 && allChars(p, isDigit))) return p;
    }
    return '001';
  }
  function languageOf(locale) {
    var i = strIndexOf(locale, '-');
    return i < 0 ? locale : strSlice(locale, 0, i);
  }
  var NUMBERING_SYSTEMS;
  function numberingSystems() {
    if (NUMBERING_SYSTEMS === undefined) NUMBERING_SYSTEMS = H.info('numberingSystems');
    return NUMBERING_SYSTEMS;
  }
  function defaultNumberingSystem(locale) {
    return H.info('defaultNumberingSystem', locale);
  }
  // The supported `nu` values for a locale, its default first.
  var NU_DATA = objCreate(null);
  function nuData(locale) {
    if (NU_DATA[locale] !== undefined) return NU_DATA[locale];
    return (NU_DATA[locale] = nuDataUncached(locale));
  }
  // The lists themselves depend only on the default system, so locales share them.
  var NU_LISTS = objCreate(null);
  function nuDataUncached(locale) {
    var d = defaultNumberingSystem(locale);
    if (NU_LISTS[d] !== undefined) return NU_LISTS[d];
    var all = numberingSystems();
    var out = [d];
    for (var i = 0; i < all.length; i++) if (all[i] !== d) lpush(out, all[i]);
    return (NU_LISTS[d] = out);
  }

  var CALENDARS = ['buddhist', 'chinese', 'coptic', 'dangi', 'ethioaa', 'ethiopic', 'gregory', 'hebrew', 'indian',
    'islamic-civil', 'islamic-tbla', 'islamic-umalqura', 'iso8601', 'japanese', 'persian', 'roc'];
  // CLDR calendar aliases (`ca` values that name another calendar).
  function canonicalCalendar(ca) {
    if (ca === 'islamicc') return 'islamic-civil';
    if (ca === 'ethiopic-amete-alem') return 'ethioaa';
    if (ca === 'gregorian') return 'gregory';
    return ca;
  }
  var HOUR_CYCLES = ['h11', 'h12', 'h23', 'h24'];

  // The Intl object itself is built on first use.
  function makeIntl() {
    var Intl = {};
    function defMethod(target, name, fn, length) {
      setName(fn, name);
      if (length !== undefined) setLength(fn, length);
      hidden(target, name, fn);
      return fn;
    }
    function defGetter(target, name, fn) {
      setName(fn, 'get ' + name);
      defProp(target, name, { get: fn, set: undefined, enumerable: false, configurable: true });
    }
    function defTag(target, tag) {
      defProp(target, SymbolToStringTag, { value: tag, writable: false, enumerable: false, configurable: true });
    }
    // A constructor: `prototype` is fixed and points back via `constructor`.
    function defCtor(name, ctor, length, proto) {
      setName(ctor, name);
      setLength(ctor, length);
      defProp(ctor, 'prototype', { value: proto, writable: false, enumerable: false, configurable: false });
      hidden(proto, 'constructor', ctor);
      lpush(CTOR_PROTOS, name);
      lpush(CTOR_PROTOS, proto);
      defMethod(ctor, 'supportedLocalesOf', makeSupportedLocalesOf(name === 'PluralRules' ? pluralAvailable : name === 'Collator' ? collatorAvailable : undefined), 1);
      hidden(Intl, name, ctor);
      return ctor;
    }

    // ---- Intl.getCanonicalLocales / Intl.supportedValuesOf --------------------------------
    defMethod(Intl, 'getCanonicalLocales', function (locales) {
      return arrayFrom(canonicalizeLocaleList(locales));
    }, 1);
    defMethod(Intl, 'supportedValuesOf', function (key) {
      key = toStr(key);
      var list;
      if (key === 'calendar') list = CALENDARS;
      else if (key === 'collation') list = H.info('collations');
      else if (key === 'currency') list = H.info('currencies');
      else if (key === 'numberingSystem') list = numberingSystems();
      else if (key === 'timeZone') list = H.info('timeZones');
      else if (key === 'unit') list = SANCTIONED_UNITS;
      else throw new RangeErr('Invalid key : ' + key);
      var copy = [];
      for (var i = 0; i < list.length; i++) lpush(copy, list[i]);
      return arrayFrom(lsort(copy));
    }, 1);
    defTag(Intl, 'Intl');

    makeLocale(Intl, defCtor, defMethod, defGetter, defTag);
    makeCollator(Intl, defCtor, defMethod, defGetter, defTag);
    makeNumberFormat(Intl, defCtor, defMethod, defGetter, defTag);
    makePluralRules(Intl, defCtor, defMethod, defGetter, defTag);
    makeDateTimeFormat(Intl, defCtor, defMethod, defGetter, defTag);
    makeRelativeTimeFormat(Intl, defCtor, defMethod, defGetter, defTag);
    makeListFormat(Intl, defCtor, defMethod, defGetter, defTag);
    makeDurationFormat(Intl, defCtor, defMethod, defGetter, defTag);
    makeDisplayNames(Intl, defCtor, defMethod, defGetter, defTag);
    makeSegmenter(Intl, defCtor, defMethod, defGetter, defTag);
    return Intl;
  }

  // ---- Intl.Locale (ECMA-402 §14) ----------------------------------------------------------

  var LOCALE_KEYS = ['ca', 'co', 'fw', 'hc', 'kf', 'kn', 'nu'];
  var WEEKDAYS = ['sun', 'mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];
  var RTL_SCRIPTS = ['adlm', 'arab', 'hebr', 'mand', 'mani', 'nkoo', 'rohg', 'samr', 'syrc', 'thaa', 'yezi',
    'avst', 'chrs', 'elym', 'hatr', 'khar', 'lydi', 'mend', 'narb', 'nbat', 'orkh', 'palm', 'phli', 'phlp',
    'phnx', 'prti', 'sarb', 'sogd', 'sogo', 'ougr', 'armi', 'cprt', 'aran', 'syre', 'syrj', 'syrn'];

  function parseBase(tag) {
    // language, script, region, variants of a canonical tag's base name.
    var parts = split(tag, '-');
    var r = { language: parts[0], script: undefined, region: undefined, variants: [], restIndex: parts.length };
    var i = 1;
    if (i < parts.length && parts[i].length === 4 && allChars(parts[i], isAlpha)) r.script = parts[i++];
    if (i < parts.length && ((parts[i].length === 2 && allChars(parts[i], isAlpha)) ||
        (parts[i].length === 3 && allChars(parts[i], isDigit)))) r.region = parts[i++];
    while (i < parts.length && parts[i].length >= 4) lpush(r.variants, parts[i++]);
    r.restIndex = i;
    r.parts = parts;
    return r;
  }
  function baseNameOf(tag) {
    var b = parseBase(tag);
    var s = b.language;
    if (b.script !== undefined) s += '-' + b.script;
    if (b.region !== undefined) s += '-' + b.region;
    for (var i = 0; i < b.variants.length; i++) s += '-' + b.variants[i];
    return s;
  }
  function isLanguageSubtag(s) {
    return allChars(s, isAlpha) && ((s.length >= 2 && s.length <= 3) || (s.length >= 5 && s.length <= 8));
  }
  function isScriptSubtag(s) { return s.length === 4 && allChars(s, isAlpha); }
  function isRegionSubtag(s) {
    return (s.length === 2 && allChars(s, isAlpha)) || (s.length === 3 && allChars(s, isDigit));
  }
  function isVariantSubtag(s) {
    if (!allChars(s, isAlnum)) return false;
    return (s.length >= 5 && s.length <= 8) || (s.length === 4 && isDigit(strCharCode(s, 0)));
  }
  function keywordValue(tag, key) {
    var ext = unicodeExtensionOf(tag);
    if (ext === '') return undefined;
    var kws = unicodeExtensionComponents(ext).keywords;
    for (var i = 0; i < kws.length; i++) if (kws[i].key === key) return kws[i].value;
    return undefined;
  }

  function makeLocale(Intl, defCtor, defMethod, defGetter, defTag) {
    var proto = {};
    function Locale(tag) {
      if (new.target === undefined) throw new TypeErr("Constructor Intl.Locale requires 'new'");
      var options = arguments.length > 1 ? arguments[1] : undefined;
      var locale = objCreate(protoFrom(new.target, proto));
      if (typeof tag !== 'string' && !isObject(tag)) throw new TypeErr('First argument to Intl.Locale must be a string or an object');
      var t = localeTagOf(tag);
      tag = t !== undefined ? t : toStr(tag);
      options = coerceOptionsToObject(options);
      tag = canonicalizeTag(tag);
      tag = updateLanguageId(tag, options);
      var opt = objCreate(null);
      var calendar = getOption(options, 'calendar', 'string', undefined, undefined);
      if (calendar !== undefined && !isUnicodeType(calendar)) throw new RangeErr('Invalid calendar : ' + calendar);
      opt.ca = calendar;
      var collation = getOption(options, 'collation', 'string', undefined, undefined);
      if (collation !== undefined && !isUnicodeType(collation)) throw new RangeErr('Invalid collation : ' + collation);
      opt.co = collation;
      var fw = getOption(options, 'firstDayOfWeek', 'string', undefined, undefined);
      if (fw !== undefined) {
        if (fw.length === 1 && strCharCode(fw, 0) >= 48 && strCharCode(fw, 0) <= 55) fw = WEEKDAYS[strCharCode(fw, 0) - 48];
        if (!isUnicodeType(fw)) throw new RangeErr('Invalid firstDayOfWeek : ' + fw);
      }
      opt.fw = fw;
      opt.hc = getOption(options, 'hourCycle', 'string', HOUR_CYCLES, undefined);
      opt.kf = getOption(options, 'caseFirst', 'string', ['upper', 'lower', 'false'], undefined);
      var kn = getOption(options, 'numeric', 'boolean', undefined, undefined);
      opt.kn = kn === undefined ? undefined : toStr(kn);
      var nu = getOption(options, 'numberingSystem', 'string', undefined, undefined);
      if (nu !== undefined && !isUnicodeType(nu)) throw new RangeErr('Invalid numberingSystem : ' + nu);
      opt.nu = nu;
      var r = makeLocaleRecord(tag, opt);
      var s = newSlots(locale, 'Locale');
      s.locale = r.locale;
      s.ca = r.ca; s.co = r.co; s.fw = r.fw; s.hc = r.hc; s.kf = r.kf; s.nu = r.nu;
      s.kn = r.kn === undefined ? undefined : r.kn === 'true' || r.kn === '';
      return locale;
    }
    function updateLanguageId(tag, options) {
      var base = parseBase(tag);
      var language = getOption(options, 'language', 'string', undefined, base.language);
      if (!isLanguageSubtag(language)) throw new RangeErr('Invalid language : ' + language);
      var script = getOption(options, 'script', 'string', undefined, base.script);
      if (script !== undefined && !isScriptSubtag(script)) throw new RangeErr('Invalid script : ' + script);
      var region = getOption(options, 'region', 'string', undefined, base.region);
      if (region !== undefined && !isRegionSubtag(region)) throw new RangeErr('Invalid region : ' + region);
      var variants = getOption(options, 'variants', 'string', undefined, base.variants.length ? ljoin(base.variants, '-') : undefined);
      if (variants !== undefined) {
        if (variants === '') throw new RangeErr('Invalid variants');
        var vs = split(asciiLower(variants), '-'), seen = [];
        for (var i = 0; i < vs.length; i++) {
          if (!isVariantSubtag(vs[i]) || lhas(seen, vs[i])) throw new RangeErr('Invalid variants : ' + variants);
          lpush(seen, vs[i]);
        }
      }
      var rest = '';
      for (var j = base.restIndex; j < base.parts.length; j++) rest += '-' + base.parts[j];
      var newTag = language;
      if (script !== undefined) newTag += '-' + script;
      if (region !== undefined) newTag += '-' + region;
      if (variants !== undefined) newTag += '-' + variants;
      return canonicalizeTag(newTag + rest);
    }
    function makeLocaleRecord(tag, opt) {
      var ext = unicodeExtensionOf(tag);
      var attributes = [], keywords = [];
      if (ext !== '') {
        var comps = unicodeExtensionComponents(ext);
        attributes = comps.attributes;
        keywords = comps.keywords;
      }
      var result = objCreate(null);
      var newKeywords = [];
      for (var i = 0; i < keywords.length; i++) {
        if (!lhas(LOCALE_KEYS, keywords[i].key)) lpush(newKeywords, keywords[i]);
      }
      for (var k = 0; k < LOCALE_KEYS.length; k++) {
        var key = LOCALE_KEYS[k], value = undefined;
        for (var j = 0; j < keywords.length; j++) if (keywords[j].key === key) value = keywords[j].value;
        var overrideValue = opt[key];
        if (overrideValue !== undefined) {
          value = H.info('uvalue', key, asciiLower(overrideValue));
        }
        if (value !== undefined) lpush(newKeywords, { key: key, value: value });
        result[key] = value;
      }
      var base = baseNameOf(tag);
      var x = strIndexOf(tag, '-x-');
      var others = '';
      // Keep non-`u` extensions and private use as they are.
      var b = parseBase(tag);
      var parts = b.parts, i2 = b.restIndex, current = '';
      while (i2 < parts.length) {
        var p = parts[i2];
        if (p.length === 1 && current !== 'x') current = p;
        if (current !== 'u') others += '-' + p;
        i2++;
      }
      var locale = base + others;
      void x;
      result.locale = insertUnicodeExtensionAndCanonicalize(locale, attributes, newKeywords);
      return result;
    }
    localeTagOf = function (v) {
      var s = slotsOf(v, 'Locale');
      return s === null ? undefined : s.locale;
    };

    defCtor('Locale', Locale, 1, proto);
    function L(t, m) { return requireSlots(t, 'Locale', m); }
    defMethod(proto, 'maximize', function () {
      var s = L(this, 'maximize');
      return new Locale(H.likely(s.locale, true));
    }, 0);
    defMethod(proto, 'minimize', function () {
      var s = L(this, 'minimize');
      return new Locale(H.likely(s.locale, false));
    }, 0);
    defMethod(proto, 'toString', function () { return L(this, 'toString').locale; }, 0);
    defGetter(proto, 'baseName', function () { return baseNameOf(L(this, 'baseName').locale); });
    defGetter(proto, 'calendar', function () { return L(this, 'calendar').ca; });
    defGetter(proto, 'caseFirst', function () { return L(this, 'caseFirst').kf; });
    defGetter(proto, 'collation', function () { return L(this, 'collation').co; });
    defGetter(proto, 'firstDayOfWeek', function () { return L(this, 'firstDayOfWeek').fw; });
    defGetter(proto, 'hourCycle', function () { return L(this, 'hourCycle').hc; });
    defGetter(proto, 'numeric', function () { return L(this, 'numeric').kn === true; });
    defGetter(proto, 'numberingSystem', function () { return L(this, 'numberingSystem').nu; });
    defGetter(proto, 'language', function () { return parseBase(L(this, 'language').locale).language; });
    defGetter(proto, 'script', function () { return parseBase(L(this, 'script').locale).script; });
    defGetter(proto, 'region', function () { return parseBase(L(this, 'region').locale).region; });
    defGetter(proto, 'variants', function () {
      var v = parseBase(L(this, 'variants').locale).variants;
      return v.length ? ljoin(v, '-') : undefined;
    });

    // Intl Locale Info.
    function preferredRegion(tag) {
      var rg = keywordValue(tag, 'rg');
      if (rg !== undefined && rg.length === 6 && strSlice(rg, 2) === 'zzzz') return asciiUpper(strSlice(rg, 0, 2));
      var b = parseBase(tag);
      if (b.region !== undefined) return b.region;
      var sd = keywordValue(tag, 'sd');
      if (sd !== undefined && sd.length >= 3) return asciiUpper(strSlice(sd, 0, 2));
      return regionOf(tag);
    }
    defMethod(proto, 'getCalendars', function () {
      var s = L(this, 'getCalendars');
      if (s.ca !== undefined) return arrayFrom([s.ca]);
      return arrayFrom(H.info('calendars', preferredRegion(s.locale)));
    }, 0);
    defMethod(proto, 'getCollations', function () {
      var s = L(this, 'getCollations');
      if (s.co !== undefined) return arrayFrom([s.co]);
      return arrayFrom(['emoji', 'eor']);
    }, 0);
    defMethod(proto, 'getHourCycles', function () {
      var s = L(this, 'getHourCycles');
      if (s.hc !== undefined) return arrayFrom([s.hc]);
      return arrayFrom([H.info('hourCycles', languageOf(s.locale), preferredRegion(s.locale))[0]]);
    }, 0);
    defMethod(proto, 'getNumberingSystems', function () {
      var s = L(this, 'getNumberingSystems');
      if (s.nu !== undefined) return arrayFrom([s.nu]);
      var list = [defaultNumberingSystem(s.locale)];
      var native = H.info('nativeNumberingSystem', baseNameOf(s.locale));
      if (native !== undefined) lpush(list, native);
      return arrayFrom(list);
    }, 0);
    defMethod(proto, 'getTimeZones', function () {
      var s = L(this, 'getTimeZones');
      var region = parseBase(s.locale).region;
      if (region === undefined) return undefined;
      return arrayFrom(H.info('regionTimeZones', region));
    }, 0);
    defMethod(proto, 'getTextInfo', function () {
      var s = L(this, 'getTextInfo');
      // TextDirectionOfLocale: the explicit script, else the likely one; undefined when the
      // script is unknown, special (Zyyy, Zxxx, ...) or private use.
      var script = parseBase(s.locale).script;
      if (script === undefined) {
        var max = H.likely(baseNameOf(s.locale), true);
        if (max !== null && max !== undefined) script = parseBase(max).script;
      }
      var dir;
      if (script !== undefined) {
        if (lhas(RTL_SCRIPTS, asciiLower(script))) dir = 'rtl';
        else if (H.info('scriptKnown', script)) dir = 'ltr';
      }
      return cdp({}, 'direction', dir);
    }, 0);
    defMethod(proto, 'getWeekInfo', function () {
      var s = L(this, 'getWeekInfo');
      var w = H.info('week', preferredRegion(s.locale));
      var first = w[0];
      if (s.fw !== undefined) {
        for (var d = 1; d <= 7; d++) if (WEEKDAYS[d] === s.fw) first = d;
      }
      var weekend = [], day = w[2];
      for (var n = 0; n < 7; n++) {
        lpush(weekend, day);
        if (day === w[3]) break;
        day = day === 7 ? 1 : day + 1;
      }
      var out = {};
      cdp(out, 'firstDay', first);
      cdp(out, 'weekend', arrayFrom(lsort(weekend)));
      return out;
    }, 0);
    defTag(proto, 'Intl.Locale');
  }

  // ---- Intl.Collator (ECMA-402 §10) --------------------------------------------------------

  function makeCollator(Intl, defCtor, defMethod, defGetter, defTag) {
    var proto = {};
    function collatorData(locale, key) {
      if (key === 'co') return [null].concat(H.info('localeCollations', locale));
      if (key === 'kn') return ['false', 'true'];
      var cf = H.info('collationCaseFirst', locale);
      return cf === 'upper' ? ['upper', 'false', 'lower'] : cf === 'lower' ? ['lower', 'false', 'upper'] : ['false', 'lower', 'upper'];
    }
    function Collator() {
      var locales = arguments[0], options = arguments[1];
      var newTarget = new.target === undefined ? Collator : new.target;
      var collator = objCreate(protoFrom(newTarget, proto));
      var requested = canonicalizeLocaleList(locales);
      options = coerceOptionsToObject(options);
      var usage = getOption(options, 'usage', 'string', ['sort', 'search'], 'sort');
      var opt = objCreate(null);
      getOption(options, 'localeMatcher', 'string', ['lookup', 'best fit'], 'best fit');
      var collation = getOption(options, 'collation', 'string', undefined, undefined);
      if (collation !== undefined && !isUnicodeType(collation)) throw new RangeErr('Invalid collation : ' + collation);
      opt.co = collation;
      var numeric = getOption(options, 'numeric', 'boolean', undefined, undefined);
      opt.kn = numeric === undefined ? undefined : toStr(numeric);
      opt.kf = getOption(options, 'caseFirst', 'string', ['upper', 'lower', 'false'], undefined);
      var r = resolveLocale(collatorAvailable(), requested, opt, ['co', 'kf', 'kn'], collatorData);
      var s = newSlots(collator, 'Collator');
      s.locale = r.locale;
      s.usage = usage;
      s.collation = r.co === null ? 'default' : r.co;
      s.numeric = r.kn === 'true';
      s.caseFirst = r.kf;
      var sensitivity = getOption(options, 'sensitivity', 'string', ['base', 'accent', 'case', 'variant'], undefined);
      s.sensitivity = sensitivity === undefined ? 'variant' : sensitivity;
      var ip = getOption(options, 'ignorePunctuation', 'boolean', undefined, undefined);
      s.ignorePunctuation = ip === undefined ? H.info('collationShifted', r.dataLocale, r.co === null ? undefined : r.co) : ip;
      s.dataLocale = r.dataLocale;
      s.bound = undefined;
      return collator;
    }
    defCtor('Collator', Collator, 0, proto);
    // String.prototype.localeCompare (ECMA-402 §19.1.1): a fresh %Collator%'s comparison.
    // TransformCase's locale step (ECMA-402 §19.1.2.1): the language whose case rules apply.
    var CASE_LANGUAGES = ['az', 'lt', 'tr'];
    INTERNAL.caseLanguage = function (locales) {
      var requested = canonicalizeLocaleList(locales);
      var locale = requested.length > 0 ? requested[0] : defaultLocale();
      var match = bestAvailableLocale(CASE_LANGUAGES, removeUnicodeExtension(locale));
      return match === undefined ? 'und' : match;
    };
    INTERNAL.localeCompare = function (x, y, locales, options) {
      var key = quickKey('col', locales, options);
      var handle = key === undefined ? undefined : QUICK[key];
      if (handle === undefined) {
        var s = slotsOf(reflectConstruct(Collator, [locales, options]), 'Collator');
        handle = quickSet(key, collatorHandle(s));
      }
      return H.collate(handle, undefined, x, y);
    };
    // The native handle of a collator's resolved configuration, made on first use.
    function collatorHandle(s) {
      if (s.handle === undefined) {
        s.handle = H.colPrepare(s.dataLocale, { sensitivity: s.sensitivity, caseFirst: s.caseFirst, numeric: s.numeric,
          ignorePunctuation: s.ignorePunctuation, usage: s.usage, collation: s.collation });
      }
      return s.handle;
    }
    defGetter(proto, 'compare', function () {
      var s = requireSlots(this, 'Collator', 'compare');
      if (s.bound === undefined) {
        var f = H.colBind(collatorHandle(s));
        s.bound = f;
      }
      return s.bound;
    });
    defMethod(proto, 'resolvedOptions', function () {
      var s = requireSlots(this, 'Collator', 'resolvedOptions');
      var o = {};
      cdp(o, 'locale', s.locale);
      cdp(o, 'usage', s.usage);
      cdp(o, 'sensitivity', s.sensitivity);
      cdp(o, 'ignorePunctuation', s.ignorePunctuation);
      cdp(o, 'collation', s.collation);
      cdp(o, 'numeric', s.numeric);
      cdp(o, 'caseFirst', s.caseFirst);
      return o;
    }, 0);
    defTag(proto, 'Intl.Collator');
  }

  // ---- Number formatting options (ECMA-402 §15.1) -------------------------------------------

  var ROUNDING_INCREMENTS = [1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000];
  var ROUNDING_MODES = ['ceil', 'floor', 'expand', 'trunc', 'halfCeil', 'halfFloor', 'halfExpand', 'halfTrunc', 'halfEven'];
  var SANCTIONED_UNITS = ['acre', 'bit', 'byte', 'celsius', 'centimeter', 'day', 'degree', 'fahrenheit', 'fluid-ounce',
    'foot', 'gallon', 'gigabit', 'gigabyte', 'gram', 'hectare', 'hour', 'inch', 'kilobit', 'kilobyte', 'kilogram',
    'kilometer', 'liter', 'megabit', 'megabyte', 'meter', 'microsecond', 'mile', 'mile-scandinavian', 'milliliter',
    'millimeter', 'millisecond', 'minute', 'month', 'nanosecond', 'ounce', 'percent', 'petabyte', 'pound', 'second',
    'stone', 'terabit', 'terabyte', 'week', 'yard', 'year'];

  function isWellFormedCurrencyCode(c) {
    return c.length === 3 && allChars(c, isAlpha);
  }
  function isWellFormedUnitIdentifier(unit) {
    if (lhas(SANCTIONED_UNITS, unit)) return true;
    var i = strIndexOf(unit, '-per-');
    if (i < 0) return false;
    var num = strSlice(unit, 0, i), den = strSlice(unit, i + 5);
    return lhas(SANCTIONED_UNITS, num) && lhas(SANCTIONED_UNITS, den);
  }
  function setNumberFormatDigitOptions(s, options, mnfdDefault, mxfdDefault, notation) {
    var mnid = getNumberOption(options, 'minimumIntegerDigits', 1, 21, 1);
    var mnfd = options.minimumFractionDigits;
    var mxfd = options.maximumFractionDigits;
    var mnsd = options.minimumSignificantDigits;
    var mxsd = options.maximumSignificantDigits;
    s.minimumIntegerDigits = mnid;
    var roundingIncrement = getNumberOption(options, 'roundingIncrement', 1, 5000, 1);
    if (!lhas(ROUNDING_INCREMENTS, roundingIncrement)) throw new RangeErr('Invalid roundingIncrement');
    var roundingMode = getOption(options, 'roundingMode', 'string', ROUNDING_MODES, 'halfExpand');
    var roundingPriority = getOption(options, 'roundingPriority', 'string', ['auto', 'morePrecision', 'lessPrecision'], 'auto');
    var trailingZeroDisplay = getOption(options, 'trailingZeroDisplay', 'string', ['auto', 'stripIfInteger'], 'auto');
    if (roundingIncrement !== 1) mxfdDefault = mnfdDefault;
    s.roundingIncrement = roundingIncrement;
    s.roundingMode = roundingMode;
    s.trailingZeroDisplay = trailingZeroDisplay;
    var hasSd = mnsd !== undefined || mxsd !== undefined;
    var hasFd = mnfd !== undefined || mxfd !== undefined;
    var needSd = true, needFd = true;
    if (roundingPriority === 'auto') {
      needSd = hasSd;
      if (needSd || (!hasFd && notation === 'compact')) needFd = false;
    }
    if (needSd) {
      if (hasSd) {
        mnsd = defaultNumberOption(mnsd, 1, 21, 1);
        mxsd = defaultNumberOption(mxsd, mnsd, 21, 21);
        s.minimumSignificantDigits = mnsd;
        s.maximumSignificantDigits = mxsd;
      } else {
        s.minimumSignificantDigits = 1;
        s.maximumSignificantDigits = 21;
      }
    }
    if (needFd) {
      if (hasFd) {
        mnfd = defaultNumberOption(mnfd, 0, 100, undefined);
        mxfd = defaultNumberOption(mxfd, 0, 100, undefined);
        if (mnfd === undefined) mnfd = MathMin(mnfdDefault, mxfd);
        else if (mxfd === undefined) mxfd = MathMax(mxfdDefault, mnfd);
        else if (mnfd > mxfd) throw new RangeErr('maximumFractionDigits is less than minimumFractionDigits');
        s.minimumFractionDigits = mnfd;
        s.maximumFractionDigits = mxfd;
      } else {
        s.minimumFractionDigits = mnfdDefault;
        s.maximumFractionDigits = mxfdDefault;
      }
    }
    if (!needSd && !needFd) {
      s.minimumFractionDigits = 0;
      s.maximumFractionDigits = 0;
      s.minimumSignificantDigits = 1;
      s.maximumSignificantDigits = 2;
      s.roundingType = 'morePrecision';
      s.roundingPriority = 'morePrecision';
    } else if (roundingPriority === 'auto') {
      s.roundingType = needSd ? 'significantDigits' : 'fractionDigits';
      s.roundingPriority = 'auto';
    } else {
      s.roundingType = roundingPriority;
      s.roundingPriority = roundingPriority;
    }
    if (roundingIncrement !== 1) {
      if (s.roundingType !== 'fractionDigits') throw new TypeErr('roundingIncrement requires fraction digit rounding');
      if (s.maximumFractionDigits !== s.minimumFractionDigits) {
        throw new RangeErr('roundingIncrement requires equal minimum and maximum fraction digits');
      }
    }
  }
  // The options object handed to the native formatter.
  function nativeNumberOptions(s) {
    var o = objCreate(null);
    o.numberingSystem = s.numberingSystem;
    o.style = s.style;
    if (s.style === 'currency') {
      o.currency = s.currency;
      o.currencyDisplay = s.currencyDisplay;
      o.currencySign = s.currencySign;
    }
    if (s.style === 'unit') {
      o.unit = s.unit;
      o.unitDisplay = s.unitDisplay;
    }
    o.notation = s.notation;
    if (s.notation === 'compact') o.compactDisplay = s.compactDisplay;
    o.signDisplay = s.signDisplay;
    o.useGrouping = s.useGrouping === false ? 'false' : s.useGrouping;
    o.minimumIntegerDigits = s.minimumIntegerDigits;
    if (s.roundingType !== 'significantDigits' && s.minimumFractionDigits !== undefined) {
      o.minimumFractionDigits = s.minimumFractionDigits;
      o.maximumFractionDigits = s.maximumFractionDigits;
    }
    if (s.roundingType !== 'fractionDigits' && s.minimumSignificantDigits !== undefined) {
      o.minimumSignificantDigits = s.minimumSignificantDigits;
      o.maximumSignificantDigits = s.maximumSignificantDigits;
    }
    o.roundingType = s.roundingType;
    o.roundingMode = s.roundingMode;
    o.roundingIncrement = s.roundingIncrement;
    o.trailingZeroDisplay = s.trailingZeroDisplay;
    return o;
  }
  // ToIntlMathematicalValue, kept as a Number or, for exact values, a decimal string.
  function toIntlMathematicalValue(value) {
    var prim = value;
    if (isObject(value)) prim = toPrimitiveNumber(value);
    if (typeof prim === 'bigint') return toStr(prim);
    if (typeof prim === 'string') {
      var n = toNum(prim);
      // Keep long decimal strings exact for the formatter; it parses them itself.
      return NumberIsNaN(n) ? n : prim;
    }
    return toNum(prim);
  }
  function toPrimitiveNumber(value) {
    // OrdinaryToPrimitive / @@toPrimitive with hint "number".
    var exotic = value[SymbolToPrimitive];
    if (exotic !== undefined && exotic !== null) {
      var r = reflectApply(exotic, value, ['number']);
      if (isObject(r)) throw new TypeErr('Cannot convert object to primitive value');
      return r;
    }
    var methods = ['valueOf', 'toString'];
    for (var i = 0; i < 2; i++) {
      var m = value[methods[i]];
      if (typeof m === 'function') {
        var v = reflectApply(m, value, []);
        if (!isObject(v)) return v;
      }
    }
    throw new TypeErr('Cannot convert object to primitive value');
  }

  // ---- Intl.NumberFormat (ECMA-402 §15) ------------------------------------------------------

  var FALLBACK_SYMBOL = Symbol('IntlLegacyConstructedSymbol');
  var nfCtorRef = null;

  function initNumberFormat(nf, locales, options) {
    var requested = canonicalizeLocaleList(locales);
    options = coerceOptionsToObject(options);
    var opt = objCreate(null);
    getOption(options, 'localeMatcher', 'string', ['lookup', 'best fit'], 'best fit');
    var nu = getOption(options, 'numberingSystem', 'string', undefined, undefined);
    if (nu !== undefined && !isUnicodeType(nu)) throw new RangeErr('Invalid numberingSystem : ' + nu);
    opt.nu = nu;
    var r = resolveLocale(AVAILABLE, requested, opt, ['nu'], function (l) { return nuData(l); });
    var s = newSlots(nf, 'NumberFormat');
    s.locale = r.locale;
    s.dataLocale = r.dataLocale;
    s.numberingSystem = r.nu;
    // SetNumberFormatUnitOptions.
    var style = getOption(options, 'style', 'string', ['decimal', 'percent', 'currency', 'unit'], 'decimal');
    var currency = getOption(options, 'currency', 'string', undefined, undefined);
    if (currency === undefined) {
      if (style === 'currency') throw new TypeErr('Currency code is required with currency style.');
    } else if (!isWellFormedCurrencyCode(currency)) throw new RangeErr('Invalid currency code : ' + currency);
    var currencyDisplay = getOption(options, 'currencyDisplay', 'string', ['code', 'symbol', 'narrowSymbol', 'name'], 'symbol');
    var currencySign = getOption(options, 'currencySign', 'string', ['standard', 'accounting'], 'standard');
    var unit = getOption(options, 'unit', 'string', undefined, undefined);
    if (unit === undefined) {
      if (style === 'unit') throw new TypeErr('Unit is required with unit style.');
    } else if (!isWellFormedUnitIdentifier(unit)) throw new RangeErr('Invalid unit argument : ' + unit);
    var unitDisplay = getOption(options, 'unitDisplay', 'string', ['short', 'narrow', 'long'], 'short');
    s.style = style;
    if (style === 'currency') {
      s.currency = asciiUpper(currency);
      s.currencyDisplay = currencyDisplay;
      s.currencySign = currencySign;
    }
    if (style === 'unit') {
      s.unit = unit;
      s.unitDisplay = unitDisplay;
    }
    var notation = getOption(options, 'notation', 'string', ['standard', 'scientific', 'engineering', 'compact'], 'standard');
    s.notation = notation;
    var mnfdDefault, mxfdDefault;
    if (style === 'currency' && notation === 'standard') {
      var cDigits = H.info('currencyDigits', s.currency);
      mnfdDefault = cDigits;
      mxfdDefault = cDigits;
    } else {
      mnfdDefault = 0;
      mxfdDefault = style === 'percent' ? 0 : 3;
    }
    setNumberFormatDigitOptions(s, options, mnfdDefault, mxfdDefault, notation);
    var compactDisplay = getOption(options, 'compactDisplay', 'string', ['short', 'long'], 'short');
    var defaultUseGrouping = notation === 'compact' ? 'min2' : 'auto';
    var useGrouping = getBooleanOrStringOption(options, 'useGrouping', ['min2', 'auto', 'always', 'true', 'false'], defaultUseGrouping);
    if (useGrouping === 'true' || useGrouping === 'false') useGrouping = defaultUseGrouping;
    if (useGrouping === true) useGrouping = 'always';
    s.useGrouping = useGrouping;
    if (notation === 'compact') s.compactDisplay = compactDisplay;
    s.signDisplay = getOption(options, 'signDisplay', 'string', ['auto', 'never', 'always', 'exceptZero', 'negative'], 'auto');
    s.native = nativeNumberOptions(s);
    s.bound = undefined;
    return nf;
  }
  function getBooleanOrStringOption(options, property, values, fallback) {
    var value = options[property];
    if (value === undefined) return fallback;
    if (value === true) return true;
    if (!value) return false;
    value = toStr(value);
    if (value === 'true' || value === 'false') return fallback;
    if (!lhas(values, value)) throw new RangeErr('Value ' + value + ' out of range for ' + property);
    return value;
  }
  // The native handle of a number format's options, made on first use.
  function numberHandle(s) {
    if (s.nfHandle === undefined) s.nfHandle = H.nfPrepare(s.dataLocale, s.native);
    return s.nfHandle;
  }
  function formatNumeric(s, x) {
    return H.nfFmt(numberHandle(s), undefined, x);
  }
  function formatNumericToParts(s, x) {
    return H.nfParts(numberHandle(s), undefined, x);
  }
  // UnwrapNumberFormat, with the legacy `Intl.FallbackSymbol` path.
  function unwrapNumberFormat(nf, method) {
    if (!isObject(nf)) throw new TypeErr('Intl.NumberFormat.prototype.' + method + ' called on incompatible receiver');
    if (slotsOf(nf, 'NumberFormat') === null && nfCtorRef !== null && ordinaryHasInstance(nfCtorRef, nf)) {
      var inner = nf[FALLBACK_SYMBOL];
      if (slotsOf(inner, 'NumberFormat') !== null) return slotsOf(inner, 'NumberFormat');
    }
    return requireSlots(nf, 'NumberFormat', method);
  }

  function makeNumberFormat(Intl, defCtor, defMethod, defGetter, defTag) {
    var proto = {};
    function NumberFormat() {
      var locales = arguments[0], options = arguments[1];
      var newTarget = new.target === undefined ? NumberFormat : new.target;
      var nf = objCreate(protoFrom(newTarget, proto));
      initNumberFormat(nf, locales, options);
      // ChainNumberFormat (legacy constructor semantics).
      if (new.target === undefined && this !== undefined && this !== null && isObject(this) && ordinaryHasInstance(NumberFormat, this)) {
        defProp(this, FALLBACK_SYMBOL, { value: nf, writable: false, enumerable: false, configurable: false });
        return this;
      }
      return nf;
    }
    nfCtorRef = NumberFormat;
    defCtor('NumberFormat', NumberFormat, 0, proto);
    // Number.prototype.toLocaleString and BigInt.prototype.toLocaleString (ECMA-402 §19):
    // construct %NumberFormat% and FormatNumeric, without the user-visible `format` getter.
    INTERNAL.numberToLocale = function (x, locales, options) {
      var key = quickKey('nf', locales, options);
      var s = key === undefined ? undefined : QUICK[key];
      if (s === undefined) {
        var nf = objCreate(proto);
        initNumberFormat(nf, locales, options);
        s = quickSet(key, slotsOf(nf, 'NumberFormat'));
      }
      return formatNumeric(s, toIntlMathematicalValue(x));
    };
    defGetter(proto, 'format', function () {
      var s = unwrapNumberFormat(this, 'format');
      if (s.bound === undefined) {
        s.bound = setLength(setName(function (value) {
          return formatNumeric(s, toIntlMathematicalValue(value));
        }, ''), 1);
      }
      return s.bound;
    });
    defMethod(proto, 'formatToParts', function (value) {
      var s = requireSlots(this, 'NumberFormat', 'formatToParts');
      return formatNumericToParts(s, toIntlMathematicalValue(value));
    }, 1);
    function rangeParts(s, start, end) {
      if (start === undefined || end === undefined) throw new TypeErr('start and end are required');
      var x = toIntlMathematicalValue(start), y = toIntlMathematicalValue(end);
      if (NumberIsNaN(toNum(x)) || NumberIsNaN(toNum(y))) throw new RangeErr('Invalid range');
      return H.nfRange(s.dataLocale, s.native, x, y);
    }
    defMethod(proto, 'formatRange', function (start, end) {
      var s = requireSlots(this, 'NumberFormat', 'formatRange');
      var parts = rangeParts(s, start, end), out = '';
      for (var i = 0; i < parts.length; i++) out += parts[i].value;
      return out;
    }, 2);
    defMethod(proto, 'formatRangeToParts', function (start, end) {
      var s = requireSlots(this, 'NumberFormat', 'formatRangeToParts');
      var parts = rangeParts(s, start, end), out = [];
      for (var i = 0; i < parts.length; i++) {
        var p = {};
        cdp(p, 'type', parts[i].type);
        cdp(p, 'value', parts[i].value);
        cdp(p, 'source', parts[i].source);
        lpush(out, p);
      }
      return out;
    }, 2);
    defMethod(proto, 'resolvedOptions', function () {
      var s = unwrapNumberFormat(this, 'resolvedOptions');
      var o = {};
      cdp(o, 'locale', s.locale);
      cdp(o, 'numberingSystem', s.numberingSystem);
      cdp(o, 'style', s.style);
      if (s.currency !== undefined) {
        cdp(o, 'currency', s.currency);
        cdp(o, 'currencyDisplay', s.currencyDisplay);
        cdp(o, 'currencySign', s.currencySign);
      }
      if (s.unit !== undefined) {
        cdp(o, 'unit', s.unit);
        cdp(o, 'unitDisplay', s.unitDisplay);
      }
      cdp(o, 'minimumIntegerDigits', s.minimumIntegerDigits);
      if (s.minimumFractionDigits !== undefined) {
        cdp(o, 'minimumFractionDigits', s.minimumFractionDigits);
        cdp(o, 'maximumFractionDigits', s.maximumFractionDigits);
      }
      if (s.minimumSignificantDigits !== undefined) {
        cdp(o, 'minimumSignificantDigits', s.minimumSignificantDigits);
        cdp(o, 'maximumSignificantDigits', s.maximumSignificantDigits);
      }
      cdp(o, 'useGrouping', s.useGrouping);
      cdp(o, 'notation', s.notation);
      if (s.compactDisplay !== undefined) cdp(o, 'compactDisplay', s.compactDisplay);
      cdp(o, 'signDisplay', s.signDisplay);
      cdp(o, 'roundingIncrement', s.roundingIncrement);
      cdp(o, 'roundingMode', s.roundingMode);
      cdp(o, 'roundingPriority', s.roundingPriority);
      cdp(o, 'trailingZeroDisplay', s.trailingZeroDisplay);
      return o;
    }, 0);
    defTag(proto, 'Intl.NumberFormat');
  }

  // ---- Intl.PluralRules (ECMA-402 §16) -------------------------------------------------------

  function makePluralRules(Intl, defCtor, defMethod, defGetter, defTag) {
    var proto = {};
    function PluralRules() {
      if (new.target === undefined) throw new TypeErr("Constructor Intl.PluralRules requires 'new'");
      var locales = arguments[0], options = arguments[1];
      var pr = objCreate(protoFrom(new.target, proto));
      var requested = canonicalizeLocaleList(locales);
      options = coerceOptionsToObject(options);
      getOption(options, 'localeMatcher', 'string', ['lookup', 'best fit'], 'best fit');
      var type = getOption(options, 'type', 'string', ['cardinal', 'ordinal'], 'cardinal');
      var notation = getOption(options, 'notation', 'string', ['standard', 'scientific', 'engineering', 'compact'], 'standard');
      var compactDisplay = getOption(options, 'compactDisplay', 'string', ['short', 'long'], 'short');
      var s = newSlots(pr, 'PluralRules');
      s.type = type;
      s.notation = notation;
      if (notation === 'compact') s.compactDisplay = compactDisplay;
      setNumberFormatDigitOptions(s, options, 0, 3, notation);
      var r = resolveLocale(pluralAvailable(), requested, objCreate(null), [], null);
      s.locale = r.locale;
      s.dataLocale = r.dataLocale;
      s.native = objCreate(null);
      s.native.type = type;
      s.nfNative = (function () {
        var t = objCreate(null);
        t.style = 'decimal'; t.notation = s.notation; t.signDisplay = 'auto'; t.useGrouping = 'false';
        if (s.notation === 'compact') t.compactDisplay = s.compactDisplay;
        t.type = s.type;
        t.numberingSystem = 'latn';
        t.minimumIntegerDigits = s.minimumIntegerDigits;
        if (s.roundingType !== 'significantDigits' && s.minimumFractionDigits !== undefined) {
          t.minimumFractionDigits = s.minimumFractionDigits;
          t.maximumFractionDigits = s.maximumFractionDigits;
        }
        if (s.roundingType !== 'fractionDigits' && s.minimumSignificantDigits !== undefined) {
          t.minimumSignificantDigits = s.minimumSignificantDigits;
          t.maximumSignificantDigits = s.maximumSignificantDigits;
        }
        t.roundingType = s.roundingType; t.roundingMode = s.roundingMode;
        t.roundingIncrement = s.roundingIncrement; t.trailingZeroDisplay = s.trailingZeroDisplay;
        return t;
      })();
      return pr;
    }
    defCtor('PluralRules', PluralRules, 0, proto);
    function resolvePlural(s, n) {
      if (!NumberIsFinite(n)) return 'other';
      // The native side rounds with the digit options and keeps trailing zeros (operands v, f)
      // and the compact or scientific exponent (operand e).
      return H.plural(s.dataLocale, s.nfNative, n);
    }
    defMethod(proto, 'select', function (value) {
      var s = requireSlots(this, 'PluralRules', 'select');
      return resolvePlural(s, toNum(value));
    }, 1);
    defMethod(proto, 'selectRange', function (start, end) {
      var s = requireSlots(this, 'PluralRules', 'selectRange');
      if (start === undefined || end === undefined) throw new TypeErr('start and end are required');
      var x = toNum(start), y = toNum(end);
      if (NumberIsNaN(x) || NumberIsNaN(y)) throw new RangeErr('Invalid range');
      if (!NumberIsFinite(x) || !NumberIsFinite(y)) return resolvePlural(s, y);
      return H.pluralRange(s.dataLocale, s.nfNative, x, y);
    }, 2);
    defMethod(proto, 'resolvedOptions', function () {
      var s = requireSlots(this, 'PluralRules', 'resolvedOptions');
      var o = {};
      cdp(o, 'locale', s.locale);
      cdp(o, 'type', s.type);
      cdp(o, 'notation', s.notation);
      if (s.notation === 'compact') cdp(o, 'compactDisplay', s.compactDisplay);
      cdp(o, 'minimumIntegerDigits', s.minimumIntegerDigits);
      if (s.minimumFractionDigits !== undefined) {
        cdp(o, 'minimumFractionDigits', s.minimumFractionDigits);
        cdp(o, 'maximumFractionDigits', s.maximumFractionDigits);
      }
      if (s.minimumSignificantDigits !== undefined) {
        cdp(o, 'minimumSignificantDigits', s.minimumSignificantDigits);
        cdp(o, 'maximumSignificantDigits', s.maximumSignificantDigits);
      }
      cdp(o, 'pluralCategories', arrayFrom(H.info('pluralCategories', s.dataLocale, s.type)));
      cdp(o, 'roundingIncrement', s.roundingIncrement);
      cdp(o, 'roundingMode', s.roundingMode);
      cdp(o, 'roundingPriority', s.roundingPriority);
      cdp(o, 'trailingZeroDisplay', s.trailingZeroDisplay);
      return o;
    }, 0);
    defTag(proto, 'Intl.PluralRules');
  }

  // ---- Intl.DateTimeFormat (ECMA-402 §11) ----------------------------------------------------

  var DATE_FIELDS = [
    ['weekday', ['narrow', 'short', 'long']],
    ['era', ['narrow', 'short', 'long']],
    ['year', ['2-digit', 'numeric']],
    ['month', ['2-digit', 'numeric', 'narrow', 'short', 'long']],
    ['day', ['2-digit', 'numeric']],
    ['dayPeriod', ['narrow', 'short', 'long']],
    ['hour', ['2-digit', 'numeric']],
    ['minute', ['2-digit', 'numeric']],
    ['second', ['2-digit', 'numeric']],
    ['fractionalSecondDigits', null],
    ['timeZoneName', ['short', 'long', 'shortOffset', 'longOffset', 'shortGeneric', 'longGeneric']]
  ];
  var DTF_STYLES = ['full', 'long', 'medium', 'short'];
  var dtfCtorRef = null;

  // `+05:30` style offset time zone: returns minutes, or undefined when not an offset.
  function parseOffsetTimeZone(tz) {
    var c0 = tz[0];
    // Only ASCII signs: an offset with U+2212 MINUS SIGN is not a valid time zone.
    if (c0 !== '+' && c0 !== '-') return undefined;
    var rest = strSlice(tz, 1), hh, mm = 0;
    if (rest.length === 2 && allChars(rest, isDigit)) hh = toNum(rest);
    else if (rest.length === 4 && allChars(rest, isDigit)) { hh = toNum(strSlice(rest, 0, 2)); mm = toNum(strSlice(rest, 2)); }
    else if (rest.length === 5 && rest[2] === ':' && allChars(strSlice(rest, 0, 2), isDigit) && allChars(strSlice(rest, 3), isDigit)) {
      hh = toNum(strSlice(rest, 0, 2)); mm = toNum(strSlice(rest, 3));
    } else return null;
    if (hh > 23 || mm > 59) return null;
    var total = hh * 60 + mm;
    return c0 === '+' ? total : -total;
  }
  function formatOffsetTimeZone(minutes) {
    var sign = minutes < 0 ? '-' : '+';
    var a = MathAbs(minutes), h = MathFloor(a / 60), m = a % 60;
    return sign + (h < 10 ? '0' : '') + h + ':' + (m < 10 ? '0' : '') + m;
  }
  // dtfData's calendar lists, by preferred calendar (never changed by their users).
  var CA_LISTS = objCreate(null);
  function dtfData(locale, key) {
    if (key === 'ca') {
      // CLDR calendarPreferenceData: the region's preferred calendar comes first.
      var region = regionOf(locale), pref = 'gregory';
      if (region === 'TH') pref = 'buddhist';
      else if (region === 'IR' || region === 'AF') pref = 'persian';
      if (CA_LISTS[pref] !== undefined) return CA_LISTS[pref];
      var list = [pref];
      for (var i = 0; i < CALENDARS.length; i++) if (CALENDARS[i] !== pref) lpush(list, CALENDARS[i]);
      return (CA_LISTS[pref] = list);
    }
    if (key === 'nu') return nuData(locale);
    return [null, 'h11', 'h12', 'h23', 'h24'];
  }
  function createDateTimeFormat(newTarget, locales, options, required, defaults, toLocaleStringTimeZone) {
    var dtf = objCreate(protoFrom(newTarget, dtfCtorRef.prototype));
    var requested = canonicalizeLocaleList(locales);
    options = coerceOptionsToObject(options);
    var opt = objCreate(null);
    getOption(options, 'localeMatcher', 'string', ['lookup', 'best fit'], 'best fit');
    var calendar = getOption(options, 'calendar', 'string', undefined, undefined);
    if (calendar !== undefined && !isUnicodeType(calendar)) throw new RangeErr('Invalid calendar : ' + calendar);
    if (calendar !== undefined) calendar = canonicalCalendar(asciiLower(calendar));
    opt.ca = calendar;
    var nu = getOption(options, 'numberingSystem', 'string', undefined, undefined);
    if (nu !== undefined && !isUnicodeType(nu)) throw new RangeErr('Invalid numberingSystem : ' + nu);
    opt.nu = nu;
    var hour12 = getOption(options, 'hour12', 'boolean', undefined, undefined);
    var hourCycle = getOption(options, 'hourCycle', 'string', HOUR_CYCLES, undefined);
    if (hour12 !== undefined) hourCycle = null;
    opt.hc = hourCycle;
    var r = resolveLocale(AVAILABLE, requested, opt, ['ca', 'hc', 'nu'], dtfData);
    var s = newSlots(dtf, 'DateTimeFormat');
    s.locale = r.locale;
    s.calendar = r.ca;
    s.numberingSystem = r.nu;
    s.dataLocale = r.dataLocale;
    var timeZone = options.timeZone;
    if (toLocaleStringTimeZone !== undefined) {
      // Temporal.ZonedDateTime.prototype.toLocaleString formats in the value's own zone.
      if (timeZone !== undefined) throw new TypeErr('ZonedDateTime.prototype.toLocaleString does not take a timeZone option');
      timeZone = toLocaleStringTimeZone;
    }
    if (timeZone === undefined) {
      timeZone = H.info('defaultTimeZone');
    } else {
      timeZone = toStr(timeZone);
      var off = parseOffsetTimeZone(timeZone);
      if (off === null) throw new RangeErr('Invalid time zone specified: ' + timeZone);
      if (off !== undefined) {
        timeZone = formatOffsetTimeZone(off);
      } else {
        var named = H.info('timeZoneName', timeZone);
        if (named === null) throw new RangeErr('Invalid time zone specified: ' + timeZone);
        timeZone = named;
      }
    }
    s.timeZone = timeZone;
    var fo = objCreate(null);
    var hasExplicit = false;
    for (var i = 0; i < DATE_FIELDS.length; i++) {
      var prop = DATE_FIELDS[i][0], value;
      if (prop === 'fractionalSecondDigits') value = getNumberOption(options, prop, 1, 3, undefined);
      else value = getOption(options, prop, 'string', DATE_FIELDS[i][1], undefined);
      fo[prop] = value;
      if (value !== undefined) hasExplicit = true;
    }
    // The component options as given: Temporal values pick their own formats from them.
    var given = objCreate(null);
    for (i = 0; i < DATE_FIELDS.length; i++) given[DATE_FIELDS[i][0]] = fo[DATE_FIELDS[i][0]];
    s.given = given;
    getOption(options, 'formatMatcher', 'string', ['basic', 'best fit'], 'best fit');
    var dateStyle = getOption(options, 'dateStyle', 'string', DTF_STYLES, undefined);
    var timeStyle = getOption(options, 'timeStyle', 'string', DTF_STYLES, undefined);
    s.dateStyle = dateStyle;
    s.timeStyle = timeStyle;
    if (dateStyle !== undefined || timeStyle !== undefined) {
      if (hasExplicit) throw new TypeErr("Can't set option " + 'dateStyle/timeStyle with explicit date-time fields');
      if (required === 'date' && timeStyle !== undefined) throw new TypeErr('Invalid option : timeStyle');
      if (required === 'time' && dateStyle !== undefined) throw new TypeErr('Invalid option : dateStyle');
    } else {
      var needDefaults = true;
      var dateProps = ['weekday', 'year', 'month', 'day'];
      var timeProps = ['dayPeriod', 'hour', 'minute', 'second', 'fractionalSecondDigits'];
      var j;
      if (required === 'date' || required === 'any') {
        for (j = 0; j < dateProps.length; j++) if (fo[dateProps[j]] !== undefined) needDefaults = false;
      }
      if (required === 'time' || required === 'any') {
        for (j = 0; j < timeProps.length; j++) if (fo[timeProps[j]] !== undefined) needDefaults = false;
      }
      if (needDefaults && (defaults === 'date' || defaults === 'all')) {
        fo.year = 'numeric'; fo.month = 'numeric'; fo.day = 'numeric';
      }
      if (needDefaults && (defaults === 'time' || defaults === 'all')) {
        fo.hour = 'numeric'; fo.minute = 'numeric'; fo.second = 'numeric';
      }
      if (needDefaults && toLocaleStringTimeZone !== undefined && fo.timeZoneName === undefined) fo.timeZoneName = 'short';
    }
    s.fields = fo;
    {
      var hcDefault = H.info('hourCycles', languageOf(r.dataLocale), regionOf(r.locale))[0];
      var hc;
      if (hour12 === true) hc = hcDefault === 'h11' || hcDefault === 'h23' ? 'h11' : 'h12';
      else if (hour12 === false) hc = hcDefault === 'h24' || hcDefault === 'h12' ? 'h23' : 'h23';
      else {
        hc = r.hc;
        if (hc === null || hc === undefined) hc = hcDefault;
      }
      if (hour12 === true && languageOf(r.dataLocale) !== 'ja') hc = 'h12';
      s.hourCycle = hc;
    }
    s.native = nativeDateOptions(s, s.fields, s.dateStyle, s.timeStyle, undefined, s.timeZone);
    var res = H.dtfResolve(s.dataLocale, s.native);
    var resolved = objCreate(null);
    for (var k = 0; k + 1 < res.length; k += 2) resolved[res[k]] = res[k + 1];
    s.resolved = resolved;
    s.showsHour = resolved.hourCycle !== undefined;
    s.temporal = objCreate(null);
    s.bound = undefined;
    return dtf;
  }
  function nativeDateOptions(s, fields, dateStyle, timeStyle, restrict, timeZone) {
    var o = objCreate(null);
    o.calendar = s.calendar;
    o.numberingSystem = s.numberingSystem;
    o.timeZone = timeZone;
    if (s.hourCycle !== undefined) o.hourCycle = s.hourCycle;
    if (dateStyle !== undefined) o.dateStyle = dateStyle;
    if (timeStyle !== undefined) o.timeStyle = timeStyle;
    if (restrict !== undefined) o.restrict = restrict;
    for (var i = 0; i < DATE_FIELDS.length; i++) {
      var p = DATE_FIELDS[i][0];
      if (fields[p] !== undefined) o[p] = fields[p];
    }
    return o;
  }
  // GetDateTimeFormat (Temporal): the options a kind of Temporal value formats with, or
  // null when none of the component options apply to it. Each entry: required, defaults,
  // and the fields of a date or time style pattern that the kind keeps.
  var TEMPORAL_KINDS = {
    PlainDate: ['date', 'date', 'date'],
    PlainYearMonth: ['year-month', 'year-month', 'year-month'],
    PlainMonthDay: ['month-day', 'month-day', 'month-day'],
    PlainTime: ['time', 'time', 'time'],
    PlainDateTime: ['any', 'all', 'datetime'],
    Instant: ['any', 'all', undefined]
  };
  function requiredFieldsOf(required) {
    if (required === 'date') return ['weekday', 'year', 'month', 'day'];
    if (required === 'time') return ['dayPeriod', 'hour', 'minute', 'second', 'fractionalSecondDigits'];
    if (required === 'year-month') return ['year', 'month'];
    if (required === 'month-day') return ['month', 'day'];
    return ['weekday', 'year', 'month', 'day', 'dayPeriod', 'hour', 'minute', 'second', 'fractionalSecondDigits'];
  }
  function defaultFieldsOf(defaults) {
    if (defaults === 'date') return ['year', 'month', 'day'];
    if (defaults === 'time') return ['hour', 'minute', 'second'];
    if (defaults === 'year-month') return ['year', 'month'];
    if (defaults === 'month-day') return ['month', 'day'];
    return ['year', 'month', 'day', 'hour', 'minute', 'second'];
  }
  function temporalNative(s, kind) {
    if (kind in s.temporal) return s.temporal[kind];
    var spec = TEMPORAL_KINDS[kind], out = null, i;
    var required = spec[0], defaults = spec[1], restrict = spec[2];
    var tz = kind === 'Instant' ? s.timeZone : 'UTC';
    if (s.dateStyle !== undefined || s.timeStyle !== undefined) {
      var ds = s.dateStyle, ts = s.timeStyle;
      if (restrict === 'date' || restrict === 'year-month' || restrict === 'month-day') ts = undefined;
      if (restrict === 'time') ds = undefined;
      if (ds !== undefined || ts !== undefined) out = nativeDateOptions(s, objCreate(null), ds, ts, restrict, tz);
    } else {
      var fields = objCreate(null), anyPresent = false, needDefaults = true;
      // Only the date and time fields count: era and timeZoneName apply to some kinds only.
      var dateTimeProps = requiredFieldsOf('any');
      for (i = 0; i < dateTimeProps.length; i++) if (s.given[dateTimeProps[i]] !== undefined) anyPresent = true;
      var req = requiredFieldsOf(required);
      if (kind === 'Instant') {
        for (i = 0; i < DATE_FIELDS.length; i++) fields[DATE_FIELDS[i][0]] = s.given[DATE_FIELDS[i][0]];
      } else {
        for (i = 0; i < req.length; i++) fields[req[i]] = s.given[req[i]];
        if (required === 'date' || required === 'year-month' || required === 'any') fields.era = s.given.era;
      }
      for (i = 0; i < req.length; i++) if (fields[req[i]] !== undefined) needDefaults = false;
      if (needDefaults) {
        if (anyPresent && kind !== 'Instant') return (s.temporal[kind] = null);
        var defs = defaultFieldsOf(defaults);
        for (i = 0; i < defs.length; i++) fields[defs[i]] = 'numeric';
      }
      out = nativeDateOptions(s, fields, undefined, undefined, undefined, tz);
    }
    return (s.temporal[kind] = out);
  }
  // HandleDateTimeValue: the options and the time value to format `x` (undefined, a
  // number or Date, or a Temporal object) with.
  function dateTimeValue(s, x) {
    var kind = x === undefined ? '' : H.temporalKind(x);
    if (kind === '' || kind === 'Duration') return [s.native, toDateValue(x)];
    if (kind === 'ZonedDateTime') throw new TypeErr('Temporal.ZonedDateTime is not supported by DateTimeFormat; use toLocaleString');
    if (H.temporalCalClash(x, s.calendar)) throw new RangeErr('the calendar of a Temporal value does not match the format\'s calendar');
    var n = temporalNative(s, kind);
    if (n === null) throw new TypeErr('the options of this DateTimeFormat do not apply to a Temporal.' + kind);
    return [n, H.temporalEpochMs(x)];
  }
  // The time value for format(): undefined means now; otherwise ToNumber, TimeClip.
  function toDateValue(date) {
    var x = date === undefined ? dateNow() : toNum(date);
    if (!NumberIsFinite(x) || MathAbs(x) > 8.64e15) throw new RangeErr('Invalid time value');
    x = x < 0 ? -MathFloor(-x) : MathFloor(x);
    return x + 0;
  }
  function unwrapDateTimeFormat(dtf, method) {
    if (!isObject(dtf)) throw new TypeErr('Intl.DateTimeFormat.prototype.' + method + ' called on incompatible receiver');
    if (slotsOf(dtf, 'DateTimeFormat') === null && dtfCtorRef !== null && ordinaryHasInstance(dtfCtorRef, dtf)) {
      var inner = dtf[FALLBACK_SYMBOL];
      if (slotsOf(inner, 'DateTimeFormat') !== null) return slotsOf(inner, 'DateTimeFormat');
    }
    return requireSlots(dtf, 'DateTimeFormat', method);
  }

  function makeDateTimeFormat(Intl, defCtor, defMethod, defGetter, defTag) {
    var proto = {};
    function DateTimeFormat() {
      var locales = arguments[0], options = arguments[1];
      var newTarget = new.target === undefined ? DateTimeFormat : new.target;
      var dtf = createDateTimeFormat(newTarget, locales, options, 'any', 'date');
      if (new.target === undefined && isObject(this) && ordinaryHasInstance(DateTimeFormat, this)) {
        defProp(this, FALLBACK_SYMBOL, { value: dtf, writable: false, enumerable: false, configurable: false });
        return this;
      }
      return dtf;
    }
    dtfCtorRef = DateTimeFormat;
    defCtor('DateTimeFormat', DateTimeFormat, 0, proto);
    // toLocaleString of the Temporal date and time classes (Temporal ECMA-402 §15.12):
    // CreateDateTimeFormat(locales, options, any, all), then FormatDateTime. A ZonedDateTime
    // formats its instant in its own zone, with the zone's name by default.
    INTERNAL.dateToLocale = function (t, locales, options, required, defaults) {
      var key = quickKey('dt-' + required + '-' + defaults, locales, options);
      var s = key === undefined ? undefined : QUICK[key];
      if (s === undefined) {
        s = quickSet(key, slotsOf(createDateTimeFormat(DateTimeFormat, locales, options, required, defaults), 'DateTimeFormat'));
      }
      return H.dtfFmt(s.dataLocale, s.native, t);
    };
    INTERNAL.temporalToLocale = function (x, locales, options) {
      var zone = H.zonedTimeZone(x), dtf, s;
      if (zone !== undefined) {
        dtf = createDateTimeFormat(DateTimeFormat, locales, options, 'any', 'all', zone);
        s = slotsOf(dtf, 'DateTimeFormat');
        if (H.temporalCalClash(x, s.calendar)) throw new RangeErr('the calendar of the ZonedDateTime does not match the locale\'s calendar');
        return H.dtfFmt(s.dataLocale, s.native, H.temporalEpochMs(x));
      }
      // Each kind reads its options as toLocaleDateString / toLocaleTimeString would.
      var kind = H.temporalKind(x), required = 'any', defaults = 'all';
      if (kind === 'PlainDate' || kind === 'PlainYearMonth' || kind === 'PlainMonthDay') required = defaults = 'date';
      else if (kind === 'PlainTime') required = defaults = 'time';
      dtf = createDateTimeFormat(DateTimeFormat, locales, options, required, defaults);
      s = slotsOf(dtf, 'DateTimeFormat');
      var v = dateTimeValue(s, x);
      return H.dtfFmt(s.dataLocale, v[0], v[1]);
    };
    defGetter(proto, 'format', function () {
      var s = unwrapDateTimeFormat(this, 'format');
      if (s.bound === undefined) {
        s.bound = setLength(setName(function (date) {
          var v = dateTimeValue(s, date);
          return H.dtfFmt(s.dataLocale, v[0], v[1]);
        }, ''), 1);
      }
      return s.bound;
    });
    defMethod(proto, 'formatToParts', function (date) {
      var s = requireSlots(this, 'DateTimeFormat', 'formatToParts');
      var v = dateTimeValue(s, date);
      return H.dtfParts(s.dataLocale, v[0], v[1]);
    }, 1);
    function rangeParts(s, startDate, endDate) {
      if (startDate === undefined || endDate === undefined) throw new TypeErr('startDate and endDate are required');
      // ToDateTimeFormattable: anything that is not a Temporal object becomes a number first.
      var kx = H.temporalKind(startDate), ky = H.temporalKind(endDate);
      if (kx === '') startDate = toNum(startDate);
      if (ky === '') endDate = toNum(endDate);
      if (kx !== ky) throw new TypeErr('formatRange needs two values of the same kind');
      var a = dateTimeValue(s, startDate), b = dateTimeValue(s, endDate);
      return H.dtfRange(s.dataLocale, a[0], a[1], b[1]);
    }
    defMethod(proto, 'formatRange', function (startDate, endDate) {
      var s = requireSlots(this, 'DateTimeFormat', 'formatRange');
      var parts = rangeParts(s, startDate, endDate), out = '';
      for (var i = 0; i < parts.length; i++) out += parts[i].value;
      return out;
    }, 2);
    defMethod(proto, 'formatRangeToParts', function (startDate, endDate) {
      var s = requireSlots(this, 'DateTimeFormat', 'formatRangeToParts');
      var parts = rangeParts(s, startDate, endDate), out = [];
      for (var i = 0; i < parts.length; i++) {
        var p = {};
        cdp(p, 'type', parts[i].type);
        cdp(p, 'value', parts[i].value);
        cdp(p, 'source', parts[i].source);
        lpush(out, p);
      }
      return out;
    }, 2);
    defMethod(proto, 'resolvedOptions', function () {
      var s = unwrapDateTimeFormat(this, 'resolvedOptions');
      var o = {};
      cdp(o, 'locale', s.locale);
      cdp(o, 'calendar', s.calendar);
      cdp(o, 'numberingSystem', s.numberingSystem);
      cdp(o, 'timeZone', s.timeZone);
      if (s.showsHour) {
        cdp(o, 'hourCycle', s.hourCycle);
        cdp(o, 'hour12', s.hourCycle === 'h11' || s.hourCycle === 'h12');
      }
      if (s.dateStyle === undefined && s.timeStyle === undefined) {
        for (var i = 0; i < DATE_FIELDS.length; i++) {
          var p = DATE_FIELDS[i][0];
          if (s.resolved[p] !== undefined) cdp(o, p, p === 'fractionalSecondDigits' ? toNum(s.resolved[p]) : s.resolved[p]);
        }
      }
      if (s.dateStyle !== undefined) cdp(o, 'dateStyle', s.dateStyle);
      if (s.timeStyle !== undefined) cdp(o, 'timeStyle', s.timeStyle);
      return o;
    }, 0);
    defTag(proto, 'Intl.DateTimeFormat');
  }

  // ---- Intl.RelativeTimeFormat (ECMA-402 §17) ------------------------------------------------

  var RTF_UNITS = ['second', 'minute', 'hour', 'day', 'week', 'month', 'quarter', 'year'];

  function makeRelativeTimeFormat(Intl, defCtor, defMethod, defGetter, defTag) {
    var proto = {};
    function RelativeTimeFormat() {
      if (new.target === undefined) throw new TypeErr("Constructor Intl.RelativeTimeFormat requires 'new'");
      var locales = arguments[0], options = arguments[1];
      var rtf = objCreate(protoFrom(new.target, proto));
      var requested = canonicalizeLocaleList(locales);
      options = coerceOptionsToObject(options);
      var opt = objCreate(null);
      getOption(options, 'localeMatcher', 'string', ['lookup', 'best fit'], 'best fit');
      var nu = getOption(options, 'numberingSystem', 'string', undefined, undefined);
      if (nu !== undefined && !isUnicodeType(nu)) throw new RangeErr('Invalid numberingSystem : ' + nu);
      opt.nu = nu;
      var r = resolveLocale(AVAILABLE, requested, opt, ['nu'], function (l) { return nuData(l); });
      var s = newSlots(rtf, 'RelativeTimeFormat');
      s.locale = r.locale;
      s.dataLocale = r.dataLocale;
      s.numberingSystem = r.nu;
      s.style = getOption(options, 'style', 'string', ['long', 'short', 'narrow'], 'long');
      s.numeric = getOption(options, 'numeric', 'string', ['always', 'auto'], 'always');
      s.native = objCreate(null);
      s.native.style = s.style;
      s.native.numeric = s.numeric;
      s.native.numberingSystem = s.numberingSystem;
      return rtf;
    }
    defCtor('RelativeTimeFormat', RelativeTimeFormat, 0, proto);
    function singularUnit(unit) {
      unit = toStr(unit);
      var u = unit;
      if (u.length > 1 && u[u.length - 1] === 's') u = strSlice(u, 0, u.length - 1);
      if (!lhas(RTF_UNITS, u)) throw new RangeErr('Invalid unit argument : ' + unit);
      return u;
    }
    function partition(s, value, unit) {
      value = toNum(value);
      unit = singularUnit(unit);
      if (!NumberIsFinite(value)) throw new RangeErr('Invalid value : ' + value);
      var nfOpts = objCreate(null);
      nfOpts.style = 'decimal'; nfOpts.numberingSystem = s.numberingSystem; nfOpts.notation = 'standard';
      nfOpts.signDisplay = 'auto'; nfOpts.useGrouping = 'auto'; nfOpts.minimumIntegerDigits = 1;
      nfOpts.minimumFractionDigits = 0; nfOpts.maximumFractionDigits = 3; nfOpts.roundingType = 'fractionDigits';
      var out = H.rtfParts(s.dataLocale, nfOpts, value, unit, s.style, s.numeric === 'auto');
      return out;
    }
    defMethod(proto, 'format', function (value, unit) {
      var s = requireSlots(this, 'RelativeTimeFormat', 'format');
      var parts = partition(s, value, unit), out = '';
      for (var i = 0; i < parts.length; i++) out += parts[i].value;
      return out;
    }, 2);
    defMethod(proto, 'formatToParts', function (value, unit) {
      var s = requireSlots(this, 'RelativeTimeFormat', 'formatToParts');
      var parts = partition(s, value, unit), out = [];
      for (var i = 0; i < parts.length; i++) {
        var p = {};
        cdp(p, 'type', parts[i].type);
        cdp(p, 'value', parts[i].value);
        if (parts[i].unit !== undefined) cdp(p, 'unit', parts[i].unit);
        lpush(out, p);
      }
      return out;
    }, 2);
    defMethod(proto, 'resolvedOptions', function () {
      var s = requireSlots(this, 'RelativeTimeFormat', 'resolvedOptions');
      var o = {};
      cdp(o, 'locale', s.locale);
      cdp(o, 'style', s.style);
      cdp(o, 'numeric', s.numeric);
      cdp(o, 'numberingSystem', s.numberingSystem);
      return o;
    }, 0);
    defTag(proto, 'Intl.RelativeTimeFormat');
  }

  // ---- Intl.ListFormat (ECMA-402 §13) -------------------------------------------------------

  function makeListFormat(Intl, defCtor, defMethod, defGetter, defTag) {
    var proto = {};
    function ListFormat() {
      if (new.target === undefined) throw new TypeErr("Constructor Intl.ListFormat requires 'new'");
      var locales = arguments[0], options = arguments[1];
      var lf = objCreate(protoFrom(new.target, proto));
      var requested = canonicalizeLocaleList(locales);
      options = getOptionsObject(options);
      getOption(options, 'localeMatcher', 'string', ['lookup', 'best fit'], 'best fit');
      var r = resolveLocale(AVAILABLE, requested, objCreate(null), [], null);
      var s = newSlots(lf, 'ListFormat');
      s.locale = r.locale;
      s.dataLocale = r.dataLocale;
      s.type = getOption(options, 'type', 'string', ['conjunction', 'disjunction', 'unit'], 'conjunction');
      s.style = getOption(options, 'style', 'string', ['long', 'short', 'narrow'], 'long');
      s.native = objCreate(null);
      s.native.type = s.type;
      s.native.style = s.style;
      return lf;
    }
    defCtor('ListFormat', ListFormat, 0, proto);
    // StringListFromIterable.
    function stringList(iterable) {
      var list = [];
      if (iterable === undefined) return list;
      var method = iterable[SymbolIterator];
      if (typeof method !== 'function') throw new TypeErr('Argument is not iterable');
      var it = reflectApply(method, iterable, []);
      if (!isObject(it)) throw new TypeErr('Result of the Symbol.iterator method is not an object');
      var next = it.next;
      for (;;) {
        var res = reflectApply(next, it, []);
        if (!isObject(res)) throw new TypeErr('Iterator result is not an object');
        if (res.done) return list;
        var v = res.value;
        if (typeof v !== 'string') {
          var ret = it['return'];
          if (ret !== undefined && ret !== null) reflectApply(ret, it, []);
          throw new TypeErr('Iterable yielded ' + (typeof v) + ' which is not a string');
        }
        lpush(list, v);
      }
    }
    defMethod(proto, 'format', function (list) {
      var s = requireSlots(this, 'ListFormat', 'format');
      var parts = H.list(s.dataLocale, s.native, stringList(list)), out = '';
      for (var i = 0; i < parts.length; i++) out += parts[i].value;
      return out;
    }, 1);
    defMethod(proto, 'formatToParts', function (list) {
      var s = requireSlots(this, 'ListFormat', 'formatToParts');
      return H.list(s.dataLocale, s.native, stringList(list));
    }, 1);
    defMethod(proto, 'resolvedOptions', function () {
      var s = requireSlots(this, 'ListFormat', 'resolvedOptions');
      var o = {};
      cdp(o, 'locale', s.locale);
      cdp(o, 'type', s.type);
      cdp(o, 'style', s.style);
      return o;
    }, 0);
    defTag(proto, 'Intl.ListFormat');
  }

  // ---- Intl.DurationFormat (ECMA-402 §15) ---------------------------------------------------

  var DF_UNITS = ['years', 'months', 'weeks', 'days', 'hours', 'minutes', 'seconds', 'milliseconds',
    'microseconds', 'nanoseconds'];
  var DF_DATE_STYLES = ['long', 'short', 'narrow'];
  var DF_TIME_STYLES = ['long', 'short', 'narrow', 'numeric', '2-digit'];
  var DF_SUBSECOND_STYLES = ['long', 'short', 'narrow', 'numeric'];

  function makeDurationFormat(Intl, defCtor, defMethod, defGetter, defTag) {
    var proto = {};
    // GetDurationUnitOptions: the style and display of unit `i`.
    function unitOptions(options, i, baseStyle, prevStyle, twoDigitHours) {
      var unit = DF_UNITS[i];
      var values = i < 4 ? DF_DATE_STYLES : (i < 7 ? DF_TIME_STYLES : DF_SUBSECOND_STYLES);
      var style = getOption(options, unit, 'string', values, undefined);
      var displayDefault = 'always';
      if (style === undefined) {
        if (baseStyle === 'digital') {
          if (unit !== 'hours' && unit !== 'minutes' && unit !== 'seconds') displayDefault = 'auto';
          style = i < 4 ? 'short' : 'numeric';
        } else if (prevStyle === 'fractional' || prevStyle === 'numeric' || prevStyle === '2-digit') {
          if (unit !== 'minutes' && unit !== 'seconds') displayDefault = 'auto';
          style = 'numeric';
        } else {
          displayDefault = 'auto';
          style = baseStyle;
        }
      }
      if (style === 'numeric' && i >= 7) {
        style = 'fractional';
        displayDefault = 'auto';
      }
      var display = getOption(options, unit + 'Display', 'string', ['auto', 'always'], displayDefault);
      if (display === 'always' && style === 'fractional') {
        throw new RangeErr(unit + 'Display cannot be "always" when ' + unit + ' is fractional');
      }
      if (prevStyle === 'fractional' && style !== 'fractional') {
        throw new RangeErr(unit + ' must be numeric after a fractional unit');
      }
      if (prevStyle === 'numeric' || prevStyle === '2-digit') {
        if (style !== 'fractional' && style !== 'numeric' && style !== '2-digit') {
          throw new RangeErr(unit + ' must be numeric after a numeric unit');
        }
        if (unit === 'minutes' || unit === 'seconds') style = '2-digit';
      }
      if (unit === 'hours' && twoDigitHours && style === 'numeric') style = '2-digit';
      return { style: style, display: display };
    }
    function DurationFormat() {
      if (new.target === undefined) throw new TypeErr("Constructor Intl.DurationFormat requires 'new'");
      var locales = arguments[0], options = arguments[1];
      var df = objCreate(protoFrom(new.target, proto));
      var requested = canonicalizeLocaleList(locales);
      options = getOptionsObject(options);
      var opt = objCreate(null);
      getOption(options, 'localeMatcher', 'string', ['lookup', 'best fit'], 'best fit');
      var nu = getOption(options, 'numberingSystem', 'string', undefined, undefined);
      if (nu !== undefined && !isUnicodeType(nu)) throw new RangeErr('Invalid numberingSystem : ' + nu);
      opt.nu = nu;
      var r = resolveLocale(AVAILABLE, requested, opt, ['nu'], function (l) { return nuData(l); });
      var s = newSlots(df, 'DurationFormat');
      s.locale = r.locale;
      s.dataLocale = r.dataLocale;
      s.numberingSystem = r.nu;
      s.style = getOption(options, 'style', 'string', ['long', 'short', 'narrow', 'digital'], 'short');
      var twoDigitHours = H.info('twoDigitHours', s.dataLocale) === true;
      var prevStyle = '', spec = '';
      s.units = [];
      for (var i = 0; i < DF_UNITS.length; i++) {
        var u = unitOptions(options, i, s.style, prevStyle, twoDigitHours);
        lpush(s.units, u);
        if (i >= 4 && i <= 8) prevStyle = u.style;
        spec += (i ? ',' : '') + u.style + (u.display === 'always' ? '!' : '');
      }
      s.fractionalDigits = getNumberOption(options, 'fractionalDigits', 0, 9, undefined);
      s.native = objCreate(null);
      s.native.style = s.style;
      s.native.numberingSystem = s.numberingSystem;
      s.native.units = spec;
      s.native.fractionalDigits = s.fractionalDigits;
      return df;
    }
    defCtor('DurationFormat', DurationFormat, 0, proto);
    defMethod(proto, 'format', function (duration) {
      var s = requireSlots(this, 'DurationFormat', 'format');
      var parts = H.duration(s.dataLocale, s.native, duration), out = '';
      for (var i = 0; i < parts.length; i++) out += parts[i].value;
      return out;
    }, 1);
    defMethod(proto, 'formatToParts', function (duration) {
      var s = requireSlots(this, 'DurationFormat', 'formatToParts');
      return H.duration(s.dataLocale, s.native, duration);
    }, 1);
    defMethod(proto, 'resolvedOptions', function () {
      var s = requireSlots(this, 'DurationFormat', 'resolvedOptions');
      var o = {};
      cdp(o, 'locale', s.locale);
      cdp(o, 'numberingSystem', s.numberingSystem);
      cdp(o, 'style', s.style);
      for (var i = 0; i < DF_UNITS.length; i++) {
        var u = s.units[i];
        cdp(o, DF_UNITS[i], u.style === 'fractional' ? 'numeric' : u.style);
        cdp(o, DF_UNITS[i] + 'Display', u.display);
      }
      if (s.fractionalDigits !== undefined) cdp(o, 'fractionalDigits', s.fractionalDigits);
      return o;
    }, 0);
    defTag(proto, 'Intl.DurationFormat');
    // Temporal.Duration.prototype.toLocaleString (Temporal §7.3.23 with ECMA-402).
    INTERNAL.durationToLocale = function (duration, locales, options) {
      var df = reflectConstruct(DurationFormat, [locales, options]);
      var s = requireSlots(df, 'DurationFormat', 'format');
      var parts = H.duration(s.dataLocale, s.native, duration);
      var out = '';
      for (var i = 0; i < parts.length; i++) out += parts[i].value;
      return out;
    };
  }

  // ---- Intl.DisplayNames (ECMA-402 §12) -----------------------------------------------------

  var DATE_TIME_FIELDS = ['era', 'year', 'quarter', 'month', 'weekOfYear', 'weekday', 'day', 'dayPeriod', 'hour',
    'minute', 'second', 'timeZoneName'];

  function makeDisplayNames(Intl, defCtor, defMethod, defGetter, defTag) {
    var proto = {};
    function DisplayNames(locales, options) {
      if (new.target === undefined) throw new TypeErr("Constructor Intl.DisplayNames requires 'new'");
      var dn = objCreate(protoFrom(new.target, proto));
      var requested = canonicalizeLocaleList(locales);
      if (options === undefined) throw new TypeErr('Options must be an object');
      options = getOptionsObject(options);
      getOption(options, 'localeMatcher', 'string', ['lookup', 'best fit'], 'best fit');
      var r = resolveLocale(AVAILABLE, requested, objCreate(null), [], null);
      var style = getOption(options, 'style', 'string', ['narrow', 'short', 'long'], 'long');
      var type = getOption(options, 'type', 'string', ['language', 'region', 'script', 'currency', 'calendar', 'dateTimeField'], undefined);
      if (type === undefined) throw new TypeErr('Required option "type" is missing');
      var fallback = getOption(options, 'fallback', 'string', ['code', 'none'], 'code');
      var languageDisplay = getOption(options, 'languageDisplay', 'string', ['dialect', 'standard'], 'dialect');
      var s = newSlots(dn, 'DisplayNames');
      s.locale = r.locale;
      s.dataLocale = r.dataLocale;
      s.style = style;
      s.type = type;
      s.fallback = fallback;
      if (type === 'language') s.languageDisplay = languageDisplay;
      s.native = objCreate(null);
      s.native.style = style;
      s.native.fallback = 'none';
      if (type === 'language') s.native.languageDisplay = languageDisplay;
      return dn;
    }
    defCtor('DisplayNames', DisplayNames, 2, proto);
    function canonicalCode(type, code) {
      if (type === 'language') {
        var c = H.canon(code);
        var subs = split(code, '-');
        if (c === null || !isLanguageSubtag(subs[0]) || baseNameOf(c) !== c) throw new RangeErr('invalid_argument');
        for (var q = 1; q < subs.length; q++) if (subs[q].length === 1) throw new RangeErr('invalid_argument');
        return c;
      }
      if (type === 'region') {
        if (!isRegionSubtag(code)) throw new RangeErr('invalid_argument');
        return asciiUpper(code);
      }
      if (type === 'script') {
        if (!isScriptSubtag(code)) throw new RangeErr('invalid_argument');
        return asciiUpper(code[0]) + asciiLower(strSlice(code, 1));
      }
      if (type === 'calendar') {
        if (!isUnicodeType(code)) throw new RangeErr('invalid_argument');
        if (strIndexOf(code, '_') >= 0) throw new RangeErr('invalid_argument');
        return H.info('uvalue', 'ca', asciiLower(code));
      }
      if (type === 'dateTimeField') {
        if (!lhas(DATE_TIME_FIELDS, code)) throw new RangeErr('invalid_argument');
        return code;
      }
      if (!isWellFormedCurrencyCode(code)) throw new RangeErr('invalid_argument');
      return asciiUpper(code);
    }
    defMethod(proto, 'of', function (code) {
      var s = requireSlots(this, 'DisplayNames', 'of');
      code = toStr(code);
      code = canonicalCode(s.type, code);
      var name = H.dn(s.dataLocale, s.type, code, s.native);
      if (name !== undefined && name !== null) return name;
      return s.fallback === 'code' ? code : undefined;
    }, 1);
    defMethod(proto, 'resolvedOptions', function () {
      var s = requireSlots(this, 'DisplayNames', 'resolvedOptions');
      var o = {};
      cdp(o, 'locale', s.locale);
      cdp(o, 'style', s.style);
      cdp(o, 'type', s.type);
      cdp(o, 'fallback', s.fallback);
      if (s.languageDisplay !== undefined) cdp(o, 'languageDisplay', s.languageDisplay);
      return o;
    }, 0);
    defTag(proto, 'Intl.DisplayNames');
  }

  // ---- Intl.Segmenter (ECMA-402 §18) ---------------------------------------------------------

  function makeSegmenter(Intl, defCtor, defMethod, defGetter, defTag) {
    var proto = {};
    var segmentsProto = {};
    var iterProto = objCreate(getProto(getProto([][SymbolIterator]())));
    function Segmenter() {
      if (new.target === undefined) throw new TypeErr("Constructor Intl.Segmenter requires 'new'");
      var locales = arguments[0], options = arguments[1];
      var sg = objCreate(protoFrom(new.target, proto));
      var requested = canonicalizeLocaleList(locales);
      options = getOptionsObject(options);
      getOption(options, 'localeMatcher', 'string', ['lookup', 'best fit'], 'best fit');
      var r = resolveLocale(AVAILABLE, requested, objCreate(null), [], null);
      var s = newSlots(sg, 'Segmenter');
      s.locale = r.locale;
      s.granularity = getOption(options, 'granularity', 'string', ['grapheme', 'word', 'sentence'], 'grapheme');
      return sg;
    }
    defCtor('Segmenter', Segmenter, 0, proto);
    // The segments of a string, computed once per Segments object.
    function boundaries(seg) {
      if (seg.list === undefined) seg.list = H.seg(seg.granularity, seg.string);
      return seg.list;
    }
    // Object literals define their properties (CreateDataProperty), like the spec's steps.
    function segmentData(seg, item) {
      if (seg.granularity === 'word') {
        return { segment: item.segment, index: item.index, input: seg.string, isWordLike: !!item.isWordLike };
      }
      return { segment: item.segment, index: item.index, input: seg.string };
    }
    defMethod(proto, 'segment', function (string) {
      var s = requireSlots(this, 'Segmenter', 'segment');
      var str = toStr(string);
      var segments = objCreate(segmentsProto);
      var ss = newSlots(segments, 'Segments');
      ss.string = str;
      ss.granularity = s.granularity;
      ss.list = undefined;
      return segments;
    }, 1);
    defMethod(segmentsProto, 'containing', function (index) {
      var ss = requireSlots(this, 'Segments', 'containing');
      var n = toNum(index);
      n = NumberIsNaN(n) ? 0 : (n < 0 ? -MathFloor(-n) : MathFloor(n));
      if (n < 0 || n >= ss.string.length) return undefined;
      var list = boundaries(ss);
      // Binary search for the last segment starting at or before n.
      var lo = 0, hi = list.length;
      while (lo < hi) {
        var mid = (lo + hi) >>> 1;
        if (list[mid].index <= n) lo = mid + 1;
        else hi = mid;
      }
      var it = list[lo - 1];
      if (it !== undefined && n < it.index + it.segment.length) return segmentData(ss, it);
      return undefined;
    }, 1);
    var iterFn = setName(function () {
      var ss = requireSlots(this, 'Segments', '[Symbol.iterator]');
      var it = objCreate(iterProto);
      var is = newSlots(it, 'SegmentIterator');
      is.segments = ss;
      is.position = 0;
      return it;
    }, '[Symbol.iterator]');
    setLength(iterFn, 0);
    hidden(segmentsProto, SymbolIterator, iterFn);
    defMethod(iterProto, 'next', function () {
      var is = requireSlots(this, 'SegmentIterator', 'next');
      var list = boundaries(is.segments);
      if (is.position >= list.length) return { value: undefined, done: true };
      var item = list[is.position++];
      return { value: segmentData(is.segments, item), done: false };
    }, 0);
    defTag(iterProto, 'Segmenter String Iterator');
    defMethod(proto, 'resolvedOptions', function () {
      var s = requireSlots(this, 'Segmenter', 'resolvedOptions');
      var o = {};
      cdp(o, 'locale', s.locale);
      cdp(o, 'granularity', s.granularity);
      return o;
    }, 0);
    defTag(proto, 'Intl.Segmenter');
  }

  return makeIntl;
})
