// WebIDL §2.8.1 DOMException, with the legacy `code` table and its constants. Installed
// with the other web APIs so that window and worker realms both have it, and
// `__nirvanaDomEx` lets native code build one (host::dom_exception).
(function () {
'use strict';
var g = globalThis;
if (typeof g.DOMException === 'undefined') {
  var domExCodes = [
    ['IndexSizeError', 'INDEX_SIZE_ERR', 1], [null, 'DOMSTRING_SIZE_ERR', 2],
    ['HierarchyRequestError', 'HIERARCHY_REQUEST_ERR', 3], ['WrongDocumentError', 'WRONG_DOCUMENT_ERR', 4],
    ['InvalidCharacterError', 'INVALID_CHARACTER_ERR', 5], [null, 'NO_DATA_ALLOWED_ERR', 6],
    ['NoModificationAllowedError', 'NO_MODIFICATION_ALLOWED_ERR', 7], ['NotFoundError', 'NOT_FOUND_ERR', 8],
    ['NotSupportedError', 'NOT_SUPPORTED_ERR', 9], ['InUseAttributeError', 'INUSE_ATTRIBUTE_ERR', 10],
    ['InvalidStateError', 'INVALID_STATE_ERR', 11], ['SyntaxError', 'SYNTAX_ERR', 12],
    ['InvalidModificationError', 'INVALID_MODIFICATION_ERR', 13], ['NamespaceError', 'NAMESPACE_ERR', 14],
    ['InvalidAccessError', 'INVALID_ACCESS_ERR', 15], [null, 'VALIDATION_ERR', 16],
    ['TypeMismatchError', 'TYPE_MISMATCH_ERR', 17], ['SecurityError', 'SECURITY_ERR', 18],
    ['NetworkError', 'NETWORK_ERR', 19], ['AbortError', 'ABORT_ERR', 20], ['URLMismatchError', 'URL_MISMATCH_ERR', 21],
    ['QuotaExceededError', 'QUOTA_EXCEEDED_ERR', 22], ['TimeoutError', 'TIMEOUT_ERR', 23],
    ['InvalidNodeTypeError', 'INVALID_NODE_TYPE_ERR', 24], ['DataCloneError', 'DATA_CLONE_ERR', 25]
  ];
  var domExCodeOf = {};
  domExCodes.forEach(function (e) { if (e[0]) domExCodeOf[e[0]] = e[2]; });
  var DOMExceptionImpl = function DOMException(message, name) {
    if (!new.target) throw new TypeError("Failed to construct 'DOMException': Please use the 'new' operator.");
    var self = Reflect.construct(Error, [], new.target);
    Object.defineProperty(self, '__dxName', { value: name === undefined ? 'Error' : String(name), writable: true });
    Object.defineProperty(self, '__dxMessage', { value: message === undefined ? '' : String(message), writable: true });
    return self;
  };
  DOMExceptionImpl.prototype = Object.create(Error.prototype, {
    constructor: { value: DOMExceptionImpl, writable: true, configurable: true },
    name: { get: function () { return this.__dxName !== undefined ? this.__dxName : 'Error'; }, configurable: true, enumerable: true },
    message: { get: function () { return this.__dxMessage !== undefined ? this.__dxMessage : ''; }, configurable: true, enumerable: true },
    code: { get: function () { return domExCodeOf[this.__dxName] || 0; }, configurable: true, enumerable: true },
    toString: { value: function () { return this.message ? this.name + ': ' + this.message : this.name; }, writable: true, configurable: true }
  });
  domExCodes.forEach(function (e) {
    Object.defineProperty(DOMExceptionImpl, e[1], { value: e[2], enumerable: true });
    Object.defineProperty(DOMExceptionImpl.prototype, e[1], { value: e[2], enumerable: true });
  });
  try { Object.setPrototypeOf(DOMExceptionImpl, Error); } catch (e) {}
  Object.defineProperty(g, 'DOMException', { value: DOMExceptionImpl, writable: true, configurable: true });
}
Object.defineProperty(g, '__nirvanaDomEx', { value: function (m, n) { return new g.DOMException(m, n); }, configurable: true });
})();
