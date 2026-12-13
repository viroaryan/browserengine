//! Sovereign zero-dependency RFC 8259 JSON parser, DOM, builder, pointer, merge-patch,
//! and compact/pretty serializer.
//!
//! Designed specifically for the Nirvana DevTools Protocol (JSON-RPC 2.0), HAR 1.2
//! network export, and WebSocket discovery endpoints with strict RFC 8259 compliance,
//! exact UTF-16 surrogate-pair decoding, bounded recursion depth, and line/column diagnostics.

use std::fmt;

/// Default maximum nesting depth for JSON arrays and objects during parsing.
pub const DEFAULT_MAX_DEPTH: usize = 128;

/// A JSON value conforming to RFC 8259.
///
/// Objects preserve insertion order using `Vec<(String, JsonValue)>`, which guarantees
/// deterministic serialization for DevTools protocol messages and HAR 1.2 archives.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    /// JSON `null`.
    Null,
    /// JSON `true` or `false`.
    Bool(bool),
    /// Exact signed 64-bit integer number.
    Int(i64),
    /// IEEE 754 64-bit floating-point number (finite values only in valid JSON).
    Float(f64),
    /// Owned UTF-8 JSON string.
    String(String),
    /// Ordered JSON array.
    Array(Vec<JsonValue>),
    /// Insertion-ordered JSON object.
    Object(Vec<(String, JsonValue)>),
}

/// Specific category of JSON parse or access failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonErrorKind {
    /// Unexpected end of input while parsing a value, string, number, or container.
    UnexpectedEof,
    /// Encountered a byte or character not permitted in the current grammar production.
    UnexpectedToken,
    /// Encountered non-whitespace tokens after a complete root JSON value.
    TrailingCharacters,
    /// Invalid escape sequence inside a JSON string literal.
    InvalidEscape,
    /// Unescaped ASCII control character (`0x00..=0x1F`) inside a string literal.
    ControlCharacterInString,
    /// Invalid `\uXXXX` hex digits or unpaired UTF-16 surrogate code unit.
    InvalidUnicodeEscape,
    /// Malformed number syntax (e.g. leading zero, missing exponent digits, lone minus).
    InvalidNumber,
    /// Container nesting exceeded `ParseOptions::max_depth`.
    MaxDepthExceeded,
    /// Expected a comma or closing delimiter in an array or object.
    ExpectedDelimiter,
    /// Expected a `:` separator between an object key and its value.
    ExpectedColon,
    /// Expected a string literal as an object key.
    ExpectedObjectKey,
    /// Invalid UTF-8 byte sequence in input slice.
    InvalidUtf8,
}

/// Detailed diagnostic error returned by the JSON parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError {
    /// Machine-readable error category.
    pub kind: JsonErrorKind,
    /// Human-readable error message.
    pub message: String,
    /// Zero-based byte offset in the source input.
    pub offset: usize,
    /// One-based line number in the source input.
    pub line: usize,
    /// One-based column number (in Unicode scalar values) in the source input.
    pub column: usize,
}

impl JsonError {
    /// Constructs a new diagnostic error at the given source position.
    pub fn new(
        kind: JsonErrorKind,
        message: impl Into<String>,
        offset: usize,
        line: usize,
        column: usize,
    ) -> Self {
        Self {
            kind,
            message: message.into(),
            offset,
            line,
            column,
        }
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "JSON error ({:?}) at line {}, column {} (byte {}): {}",
            self.kind, self.line, self.column, self.offset, self.message
        )
    }
}

impl std::error::Error for JsonError {}

/// Configuration options for the RFC 8259 JSON parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseOptions {
    /// Maximum allowed nesting depth for arrays and objects.
    pub max_depth: usize,
    /// When `true`, duplicate keys in an object keep the last value (RFC 8259 §4 recommendation);
    /// when `false`, duplicate keys are preserved in order.
    pub deduplicate_keys: bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
            deduplicate_keys: true,
        }
    }
}

/// Configuration options for serializing a [`JsonValue`] to text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerializeOptions {
    /// Whether to emit pretty-printed multi-line JSON.
    pub pretty: bool,
    /// Indentation unit used when `pretty` is `true` (default: two spaces).
    pub indent: String,
    /// When `true`, all non-ASCII characters (`> 0x7F`) are escaped as `\uXXXX` (or surrogate pairs).
    pub escape_non_ascii: bool,
    /// When `true`, object keys are emitted in lexicographical order.
    pub sort_keys: bool,
}

impl Default for SerializeOptions {
    fn default() -> Self {
        Self {
            pretty: false,
            indent: "  ".to_string(),
            escape_non_ascii: false,
            sort_keys: false,
        }
    }
}

impl SerializeOptions {
    /// Compact single-line serialization options.
    pub fn compact() -> Self {
        Self::default()
    }

    /// Pretty-printed multi-line serialization with 2-space indentation.
    pub fn pretty() -> Self {
        Self {
            pretty: true,
            indent: "  ".to_string(),
            escape_non_ascii: false,
            sort_keys: false,
        }
    }

    /// Pretty-printed multi-line serialization with custom indentation.
    pub fn pretty_with_indent(indent: impl Into<String>) -> Self {
        Self {
            pretty: true,
            indent: indent.into(),
            escape_non_ascii: false,
            sort_keys: false,
        }
    }
}

/// Parses a UTF-8 JSON string into a [`JsonValue`] using default strict RFC 8259 options.
pub fn parse_json(input: &str) -> Result<JsonValue, JsonError> {
    parse_json_with_options(input, ParseOptions::default())
}

/// Parses a byte slice as UTF-8 JSON into a [`JsonValue`].
pub fn parse_json_bytes(bytes: &[u8]) -> Result<JsonValue, JsonError> {
    let text = std::str::from_utf8(bytes).map_err(|err| {
        JsonError::new(
            JsonErrorKind::InvalidUtf8,
            format!("invalid UTF-8 at byte {}", err.valid_up_to()),
            err.valid_up_to(),
            1,
            err.valid_up_to() + 1,
        )
    })?;
    parse_json(text)
}

/// Parses a UTF-8 JSON string using custom [`ParseOptions`].
pub fn parse_json_with_options(input: &str, options: ParseOptions) -> Result<JsonValue, JsonError> {
    let mut parser = JsonParser::new(input, options);
    parser.skip_whitespace();
    if parser.is_eof() {
        return Err(parser.error(JsonErrorKind::UnexpectedEof, "empty JSON input"));
    }
    let value = parser.parse_value(0)?;
    parser.skip_whitespace();
    if !parser.is_eof() {
        return Err(parser.error(
            JsonErrorKind::TrailingCharacters,
            format!("unexpected trailing character '{}'", parser.peek_char().unwrap_or('?')),
        ));
    }
    Ok(value)
}

/// Parses newline-delimited JSON (NDJSON), skipping blank lines.
pub fn parse_ndjson(input: &str) -> Result<Vec<JsonValue>, JsonError> {
    let mut values = Vec::new();
    let mut byte_offset = 0usize;
    for (line_idx, raw_line) in input.split('\n').enumerate() {
        let trimmed = raw_line.trim();
        if !trimmed.is_empty() {
            match parse_json(trimmed) {
                Ok(val) => values.push(val),
                Err(mut err) => {
                    err.line = line_idx + 1;
                    err.offset += byte_offset;
                    return Err(err);
                }
            }
        }
        byte_offset += raw_line.len() + 1;
    }
    Ok(values)
}

/// Serializes a slice of [`JsonValue`]s as newline-delimited JSON (NDJSON).
pub fn to_ndjson(values: &[JsonValue]) -> String {
    let mut out = String::new();
    for (idx, val) in values.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&val.to_json_string());
    }
    out
}

impl JsonValue {
    /// Creates an empty JSON array.
    pub fn empty_array() -> Self {
        Self::Array(Vec::new())
    }

    /// Creates an empty JSON object.
    pub fn empty_object() -> Self {
        Self::Object(Vec::new())
    }

    /// Starts building a JSON object fluently.
    pub fn object_builder() -> JsonObjectBuilder {
        JsonObjectBuilder::new()
    }

    /// Starts building a JSON array fluently.
    pub fn array_builder() -> JsonArrayBuilder {
        JsonArrayBuilder::new()
    }

    /// Returns `true` if the value is `JsonValue::Null`.
    #[inline]
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Returns `true` if the value is `JsonValue::Bool`.
    #[inline]
    pub fn is_bool(&self) -> bool {
        matches!(self, Self::Bool(_))
    }

    /// Returns `true` if the value is `JsonValue::Int` or `JsonValue::Float`.
    #[inline]
    pub fn is_number(&self) -> bool {
        matches!(self, Self::Int(_) | Self::Float(_))
    }

    /// Returns `true` if the value is `JsonValue::String`.
    #[inline]
    pub fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }

    /// Returns `true` if the value is `JsonValue::Array`.
    #[inline]
    pub fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }

    /// Returns `true` if the value is `JsonValue::Object`.
    #[inline]
    pub fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }

    /// Returns the JSON type name as a static string (`"null"`, `"boolean"`, `"number"`,
    /// `"string"`, `"array"`, `"object"`).
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "boolean",
            Self::Int(_) | Self::Float(_) => "number",
            Self::String(_) => "string",
            Self::Array(_) => "array",
            Self::Object(_) => "object",
        }
    }

    /// Extracts a `bool` if this value is `JsonValue::Bool`.
    #[inline]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Extracts an `i64` if this value is `JsonValue::Int`, or an exact integral `Float`.
    #[inline]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::Float(f) if f.is_finite() && f.fract() == 0.0 => {
                if *f >= i64::MIN as f64 && *f <= i64::MAX as f64 {
                    Some(*f as i64)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Extracts a `u64` if this value is a non-negative integer.
    #[inline]
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Int(n) if *n >= 0 => Some(*n as u64),
            Self::Float(f) if f.is_finite() && f.fract() == 0.0 && *f >= 0.0 => {
                if *f <= u64::MAX as f64 {
                    Some(*f as u64)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Extracts a `usize` if this value is a non-negative integer within `usize` range.
    #[inline]
    pub fn as_usize(&self) -> Option<usize> {
        self.as_u64().and_then(|v| usize::try_from(v).ok())
    }

    /// Extracts an `f64` from either `JsonValue::Float` or `JsonValue::Int`.
    #[inline]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }

    /// Extracts a string slice if this value is `JsonValue::String`.
    #[inline]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Extracts a slice of array elements if this value is `JsonValue::Array`.
    #[inline]
    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    /// Extracts a mutable vector of array elements if this value is `JsonValue::Array`.
    #[inline]
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<JsonValue>> {
        match self {
            Self::Array(arr) => Some(arr),
            _ => None,
        }
    }

    /// Extracts object entries if this value is `JsonValue::Object`.
    #[inline]
    pub fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    /// Extracts mutable object entries if this value is `JsonValue::Object`.
    #[inline]
    pub fn as_object_mut(&mut self) -> Option<&mut Vec<(String, JsonValue)>> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    /// Looks up a field by key on a JSON object.
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            Self::Object(entries) => entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Looks up a mutable field by key on a JSON object.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut JsonValue> {
        match self {
            Self::Object(entries) => entries
                .iter_mut()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v),
            _ => None,
        }
    }

    /// Looks up an element by index on a JSON array.
    pub fn get_index(&self, index: usize) -> Option<&JsonValue> {
        match self {
            Self::Array(items) => items.get(index),
            _ => None,
        }
    }

    /// Looks up a mutable element by index on a JSON array.
    pub fn get_index_mut(&mut self, index: usize) -> Option<&mut JsonValue> {
        match self {
            Self::Array(items) => items.get_mut(index),
            _ => None,
        }
    }

    /// Convenience helper to read a string field from an object.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Self::as_str)
    }

    /// Convenience helper to read an `i64` field from an object.
    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(Self::as_i64)
    }

    /// Convenience helper to read a `u64` field from an object.
    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.get(key).and_then(Self::as_u64)
    }

    /// Convenience helper to read an `f64` field from an object.
    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Self::as_f64)
    }

    /// Convenience helper to read a `bool` field from an object.
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(Self::as_bool)
    }

    /// Convenience helper to read an array field from an object.
    pub fn get_array(&self, key: &str) -> Option<&[JsonValue]> {
        self.get(key).and_then(Self::as_array)
    }

    /// Convenience helper to read an object field from an object.
    pub fn get_object(&self, key: &str) -> Option<&[(String, JsonValue)]> {
        self.get(key).and_then(Self::as_object)
    }

    /// Inserts or replaces a key-value pair on a JSON object.
    ///
    /// Returns the previous value if the key already existed. Does nothing and returns
    /// `None` if `self` is not a `JsonValue::Object`.
    pub fn insert(&mut self, key: impl Into<String>, value: JsonValue) -> Option<JsonValue> {
        let key = key.into();
        if let Self::Object(entries) = self {
            if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| k == &key) {
                return Some(std::mem::replace(existing, value));
            }
            entries.push((key, value));
        }
        None
    }

    /// Removes a key from a JSON object, returning its value if present.
    pub fn remove(&mut self, key: &str) -> Option<JsonValue> {
        if let Self::Object(entries) = self
            && let Some(pos) = entries.iter().position(|(k, _)| k == key)
        {
            return Some(entries.remove(pos).1);
        }
        None
    }

    /// Appends an element to a JSON array. Returns `true` if `self` was an array.
    pub fn push(&mut self, value: JsonValue) -> bool {
        if let Self::Array(items) = self {
            items.push(value);
            true
        } else {
            false
        }
    }

    /// Returns the number of elements in an array or fields in an object, or `0` for scalars.
    pub fn len(&self) -> usize {
        match self {
            Self::Array(items) => items.len(),
            Self::Object(entries) => entries.len(),
            Self::String(s) => s.len(),
            _ => 0,
        }
    }

    /// Returns `true` if an array, object, or string is empty (or if scalar is `Null`).
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Null => true,
            Self::Array(items) => items.is_empty(),
            Self::Object(entries) => entries.is_empty(),
            Self::String(s) => s.is_empty(),
            _ => false,
        }
    }

    /// Resolves an RFC 6901 JSON Pointer (e.g. `"/params/nodeId"` or `"/items/0/name"`).
    ///
    /// An empty string `""` refers to the root value itself. Escape sequences `~1` (`/`)
    /// and `~0` (`~`) are decoded per RFC 6901 §4.
    pub fn pointer(&self, pointer: &str) -> Option<&JsonValue> {
        if pointer.is_empty() {
            return Some(self);
        }
        if !pointer.starts_with('/') {
            return None;
        }
        let mut current = self;
        for raw_token in pointer[1..].split('/') {
            let token = decode_json_pointer_token(raw_token)?;
            match current {
                Self::Object(_) => {
                    current = current.get(&token)?;
                }
                Self::Array(items) => {
                    let idx = parse_array_index(&token)?;
                    current = items.get(idx)?;
                }
                _ => return None,
            }
        }
        Some(current)
    }

    /// Mutable variant of [`JsonValue::pointer`].
    pub fn pointer_mut(&mut self, pointer: &str) -> Option<&mut JsonValue> {
        if pointer.is_empty() {
            return Some(self);
        }
        if !pointer.starts_with('/') {
            return None;
        }
        let mut current = self;
        for raw_token in pointer[1..].split('/') {
            let token = decode_json_pointer_token(raw_token)?;
            match current {
                Self::Object(_) => {
                    current = current.get_mut(&token)?;
                }
                Self::Array(items) => {
                    let idx = parse_array_index(&token)?;
                    current = items.get_mut(idx)?;
                }
                _ => return None,
            }
        }
        Some(current)
    }

    /// Serializes this value as compact RFC 8259 JSON.
    pub fn to_json_string(&self) -> String {
        self.to_json_with_options(&SerializeOptions::compact())
    }

    /// Serializes this value as pretty-printed RFC 8259 JSON (2-space indent).
    pub fn to_json_pretty(&self) -> String {
        self.to_json_with_options(&SerializeOptions::pretty())
    }

    /// Serializes this value with custom [`SerializeOptions`].
    pub fn to_json_with_options(&self, options: &SerializeOptions) -> String {
        let mut out = String::new();
        serialize_value(self, options, 0, &mut out);
        out
    }
}

/// Applies an RFC 7396 JSON Merge Patch to `target` in place.
///
/// If `patch` is not a JSON object, `target` is replaced entirely by `patch`.
/// If `patch` is an object, `target` becomes an object (if it was not already)
/// and each key in `patch` either deletes the key (if `Null`) or recursively merges it.
pub fn json_merge_patch(target: &mut JsonValue, patch: JsonValue) {
    match patch {
        JsonValue::Object(patch_entries) => {
            if !target.is_object() {
                *target = JsonValue::empty_object();
            }
            for (k, v) in patch_entries {
                if v.is_null() {
                    target.remove(&k);
                } else if let Some(existing) = target.get_mut(&k) {
                    json_merge_patch(existing, v);
                } else {
                    let mut fresh = JsonValue::empty_object();
                    json_merge_patch(&mut fresh, v);
                    target.insert(k, fresh);
                }
            }
        }
        other => {
            *target = other;
        }
    }
}

fn decode_json_pointer_token(token: &str) -> Option<String> {
    if !token.contains('~') {
        return Some(token.to_string());
    }
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' {
            match chars.next() {
                Some('0') => out.push('~'),
                Some('1') => out.push('/'),
                _ => return None,
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn parse_array_index(token: &str) -> Option<usize> {
    if token.is_empty() || (token.len() > 1 && token.starts_with('0')) {
        return None;
    }
    if !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse::<usize>().ok()
}

impl fmt::Display for JsonValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_json_string())
    }
}

impl From<bool> for JsonValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i32> for JsonValue {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<i64> for JsonValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<u32> for JsonValue {
    fn from(v: u32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<u64> for JsonValue {
    fn from(v: u64) -> Self {
        if let Ok(i) = i64::try_from(v) {
            Self::Int(i)
        } else {
            Self::Float(v as f64)
        }
    }
}

impl From<usize> for JsonValue {
    fn from(v: usize) -> Self {
        if let Ok(i) = i64::try_from(v) {
            Self::Int(i)
        } else {
            Self::Float(v as f64)
        }
    }
}

impl From<f32> for JsonValue {
    fn from(v: f32) -> Self {
        Self::Float(f64::from(v))
    }
}

impl From<f64> for JsonValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}

impl From<String> for JsonValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl From<&str> for JsonValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_string())
    }
}

impl<T: Into<JsonValue>> From<Vec<T>> for JsonValue {
    fn from(items: Vec<T>) -> Self {
        Self::Array(items.into_iter().map(Into::into).collect())
    }
}

impl<T: Into<JsonValue>> From<Option<T>> for JsonValue {
    fn from(opt: Option<T>) -> Self {
        match opt {
            Some(v) => v.into(),
            None => Self::Null,
        }
    }
}

/// Fluent builder for constructing [`JsonValue::Object`] instances without boilerplate.
#[derive(Debug, Clone, Default)]
pub struct JsonObjectBuilder {
    entries: Vec<(String, JsonValue)>,
}

impl JsonObjectBuilder {
    /// Creates an empty object builder.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Creates an object builder with pre-allocated entry capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
        }
    }

    /// Inserts or replaces a key-value pair.
    pub fn field(mut self, key: impl Into<String>, value: impl Into<JsonValue>) -> Self {
        let key = key.into();
        let val = value.into();
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == &key) {
            *existing = val;
        } else {
            self.entries.push((key, val));
        }
        self
    }

    /// Conditionally inserts a field only when `value` is `Some(_)`.
    pub fn opt_field<T: Into<JsonValue>>(
        mut self,
        key: impl Into<String>,
        value: Option<T>,
    ) -> Self {
        if let Some(v) = value {
            self = self.field(key, v);
        }
        self
    }

    /// Appends a key-value pair in place (non-consuming).
    pub fn push_field(&mut self, key: impl Into<String>, value: impl Into<JsonValue>) -> &mut Self {
        let key = key.into();
        let val = value.into();
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == &key) {
            *existing = val;
        } else {
            self.entries.push((key, val));
        }
        self
    }

    /// Finalizes the builder into a [`JsonValue::Object`].
    pub fn build(self) -> JsonValue {
        JsonValue::Object(self.entries)
    }
}

/// Fluent builder for constructing [`JsonValue::Array`] instances.
#[derive(Debug, Clone, Default)]
pub struct JsonArrayBuilder {
    items: Vec<JsonValue>,
}

impl JsonArrayBuilder {
    /// Creates an empty array builder.
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    /// Creates an array builder with pre-allocated capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            items: Vec::with_capacity(capacity),
        }
    }

    /// Appends an item to the array.
    pub fn item(mut self, value: impl Into<JsonValue>) -> Self {
        self.items.push(value.into());
        self
    }

    /// Appends an item in place (non-consuming).
    pub fn push_item(&mut self, value: impl Into<JsonValue>) -> &mut Self {
        self.items.push(value.into());
        self
    }

    /// Extends the array with an iterator of convertible values.
    pub fn extend_items<I, T>(mut self, iter: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<JsonValue>,
    {
        self.items.extend(iter.into_iter().map(Into::into));
        self
    }

    /// Finalizes the builder into a [`JsonValue::Array`].
    pub fn build(self) -> JsonValue {
        JsonValue::Array(self.items)
    }
}

/// Recursive-descent RFC 8259 JSON parser with exact line/column tracking.
struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    column: usize,
    options: ParseOptions,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str, options: ParseOptions) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            column: 1,
            options,
        }
    }

    #[inline]
    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    #[inline]
    fn peek_byte(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    #[inline]
    fn advance_ascii(&mut self) -> Option<u8> {
        let b = self.peek_byte()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(b)
    }

    fn advance_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn error(&self, kind: JsonErrorKind, message: impl Into<String>) -> JsonError {
        JsonError::new(kind, message, self.pos, self.line, self.column)
    }

    /// Skips RFC 8259 §2 whitespace (`0x20`, `0x09`, `0x0A`, `0x0D`).
    fn skip_whitespace(&mut self) {
        while let Some(b) = self.peek_byte() {
            match b {
                b' ' | b'\t' | b'\r' | b'\n' => {
                    self.advance_ascii();
                }
                _ => break,
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        self.skip_whitespace();
        let b = self
            .peek_byte()
            .ok_or_else(|| self.error(JsonErrorKind::UnexpectedEof, "expected JSON value"))?;

        match b {
            b'n' => self.parse_null(),
            b't' => self.parse_true(),
            b'f' => self.parse_false(),
            b'"' => self.parse_string().map(JsonValue::String),
            b'[' => self.parse_array(depth),
            b'{' => self.parse_object(depth),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(self.error(
                JsonErrorKind::UnexpectedToken,
                format!("unexpected character '{}' while parsing value", self.peek_char().unwrap_or('?')),
            )),
        }
    }

    fn parse_null(&mut self) -> Result<JsonValue, JsonError> {
        self.expect_literal("null")?;
        Ok(JsonValue::Null)
    }

    fn parse_true(&mut self) -> Result<JsonValue, JsonError> {
        self.expect_literal("true")?;
        Ok(JsonValue::Bool(true))
    }

    fn parse_false(&mut self) -> Result<JsonValue, JsonError> {
        self.expect_literal("false")?;
        Ok(JsonValue::Bool(false))
    }

    fn expect_literal(&mut self, lit: &str) -> Result<(), JsonError> {
        for expected in lit.bytes() {
            match self.peek_byte() {
                Some(actual) if actual == expected => {
                    self.advance_ascii();
                }
                Some(_) => {
                    return Err(self.error(
                        JsonErrorKind::UnexpectedToken,
                        format!("expected literal '{lit}'"),
                    ));
                }
                None => {
                    return Err(self.error(
                        JsonErrorKind::UnexpectedEof,
                        format!("unexpected EOF while parsing '{lit}'"),
                    ));
                }
            }
        }
        Ok(())
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        if depth >= self.options.max_depth {
            return Err(self.error(
                JsonErrorKind::MaxDepthExceeded,
                format!("maximum nesting depth {} exceeded", self.options.max_depth),
            ));
        }
        self.advance_ascii(); // consume '['
        self.skip_whitespace();

        let mut items = Vec::new();
        if self.peek_byte() == Some(b']') {
            self.advance_ascii();
            return Ok(JsonValue::Array(items));
        }

        loop {
            let item = self.parse_value(depth + 1)?;
            items.push(item);
            self.skip_whitespace();
            match self.peek_byte() {
                Some(b',') => {
                    self.advance_ascii();
                    self.skip_whitespace();
                    if self.peek_byte() == Some(b']') {
                        return Err(self.error(
                            JsonErrorKind::UnexpectedToken,
                            "trailing comma is not allowed in JSON array",
                        ));
                    }
                }
                Some(b']') => {
                    self.advance_ascii();
                    return Ok(JsonValue::Array(items));
                }
                Some(_) => {
                    return Err(self.error(
                        JsonErrorKind::ExpectedDelimiter,
                        "expected ',' or ']' in JSON array",
                    ));
                }
                None => {
                    return Err(self.error(
                        JsonErrorKind::UnexpectedEof,
                        "unterminated JSON array",
                    ));
                }
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        if depth >= self.options.max_depth {
            return Err(self.error(
                JsonErrorKind::MaxDepthExceeded,
                format!("maximum nesting depth {} exceeded", self.options.max_depth),
            ));
        }
        self.advance_ascii(); // consume '{'
        self.skip_whitespace();

        let mut entries: Vec<(String, JsonValue)> = Vec::new();
        if self.peek_byte() == Some(b'}') {
            self.advance_ascii();
            return Ok(JsonValue::Object(entries));
        }

        loop {
            self.skip_whitespace();
            if self.peek_byte() != Some(b'"') {
                return Err(self.error(
                    JsonErrorKind::ExpectedObjectKey,
                    "expected string key in JSON object",
                ));
            }
            let key = self.parse_string()?;
            self.skip_whitespace();

            match self.peek_byte() {
                Some(b':') => {
                    self.advance_ascii();
                }
                Some(_) => {
                    return Err(self.error(
                        JsonErrorKind::ExpectedColon,
                        "expected ':' after object key",
                    ));
                }
                None => {
                    return Err(self.error(
                        JsonErrorKind::UnexpectedEof,
                        "unexpected EOF after object key",
                    ));
                }
            }

            let val = self.parse_value(depth + 1)?;
            if self.options.deduplicate_keys {
                if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| k == &key) {
                    *existing = val;
                } else {
                    entries.push((key, val));
                }
            } else {
                entries.push((key, val));
            }

            self.skip_whitespace();
            match self.peek_byte() {
                Some(b',') => {
                    self.advance_ascii();
                    self.skip_whitespace();
                    if self.peek_byte() == Some(b'}') {
                        return Err(self.error(
                            JsonErrorKind::UnexpectedToken,
                            "trailing comma is not allowed in JSON object",
                        ));
                    }
                }
                Some(b'}') => {
                    self.advance_ascii();
                    return Ok(JsonValue::Object(entries));
                }
                Some(_) => {
                    return Err(self.error(
                        JsonErrorKind::ExpectedDelimiter,
                        "expected ',' or '}' in JSON object",
                    ));
                }
                None => {
                    return Err(self.error(
                        JsonErrorKind::UnexpectedEof,
                        "unterminated JSON object",
                    ));
                }
            }
        }
    }

    /// Parses an RFC 8259 §7 string literal including `\uXXXX` and UTF-16 surrogate pairs.
    fn parse_string(&mut self) -> Result<String, JsonError> {
        self.advance_ascii(); // consume opening '"'
        let mut out = String::new();

        loop {
            let b = self.peek_byte().ok_or_else(|| {
                self.error(JsonErrorKind::UnexpectedEof, "unterminated string literal")
            })?;

            if b == b'"' {
                self.advance_ascii();
                return Ok(out);
            }

            if b == b'\\' {
                self.advance_ascii();
                let esc = self.peek_byte().ok_or_else(|| {
                    self.error(JsonErrorKind::UnexpectedEof, "unterminated escape sequence")
                })?;
                self.advance_ascii();
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code_unit = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code_unit) {
                            // High surrogate: must be immediately followed by \uXXXX low surrogate.
                            if self.peek_byte() != Some(b'\\') {
                                return Err(self.error(
                                    JsonErrorKind::InvalidUnicodeEscape,
                                    "unpaired UTF-16 high surrogate in string",
                                ));
                            }
                            self.advance_ascii();
                            if self.peek_byte() != Some(b'u') {
                                return Err(self.error(
                                    JsonErrorKind::InvalidUnicodeEscape,
                                    "expected \\uXXXX low surrogate after high surrogate",
                                ));
                            }
                            self.advance_ascii();
                            let low_unit = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low_unit) {
                                return Err(self.error(
                                    JsonErrorKind::InvalidUnicodeEscape,
                                    format!("invalid UTF-16 low surrogate: \\u{low_unit:04X}"),
                                ));
                            }
                            let combined = 0x10000
                                + (((u32::from(code_unit) - 0xD800) << 10)
                                    | (u32::from(low_unit) - 0xDC00));
                            let ch = char::from_u32(combined).ok_or_else(|| {
                                self.error(
                                    JsonErrorKind::InvalidUnicodeEscape,
                                    "decoded surrogate pair is not a valid Unicode scalar",
                                )
                            })?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code_unit) {
                            return Err(self.error(
                                JsonErrorKind::InvalidUnicodeEscape,
                                "unpaired UTF-16 low surrogate in string",
                            ));
                        } else {
                            let ch = char::from_u32(u32::from(code_unit)).ok_or_else(|| {
                                self.error(
                                    JsonErrorKind::InvalidUnicodeEscape,
                                    "invalid Unicode code point",
                                )
                            })?;
                            out.push(ch);
                        }
                    }
                    _ => {
                        return Err(self.error(
                            JsonErrorKind::InvalidEscape,
                            format!("invalid escape sequence '\\{}'", esc as char),
                        ));
                    }
                }
                continue;
            }

            if b < 0x20 {
                return Err(self.error(
                    JsonErrorKind::ControlCharacterInString,
                    format!("unescaped control character 0x{b:02X} in string"),
                ));
            }

            if b < 0x80 {
                self.advance_ascii();
                out.push(b as char);
            } else {
                let ch = self.advance_char().ok_or_else(|| {
                    self.error(JsonErrorKind::UnexpectedEof, "unexpected EOF in UTF-8 string")
                })?;
                out.push(ch);
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonError> {
        let mut value: u16 = 0;
        for _ in 0..4 {
            let b = self.peek_byte().ok_or_else(|| {
                self.error(
                    JsonErrorKind::UnexpectedEof,
                    "unexpected EOF inside \\uXXXX escape",
                )
            })?;
            let digit = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'a'..=b'f' => u16::from(b - b'a' + 10),
                b'A'..=b'F' => u16::from(b - b'A' + 10),
                _ => {
                    return Err(self.error(
                        JsonErrorKind::InvalidUnicodeEscape,
                        format!("invalid hex digit '{}' in \\uXXXX escape", b as char),
                    ));
                }
            };
            self.advance_ascii();
            value = (value << 4) | digit;
        }
        Ok(value)
    }

    /// Parses an RFC 8259 §6 number into `JsonValue::Int` (when exact) or `JsonValue::Float`.
    fn parse_number(&mut self) -> Result<JsonValue, JsonError> {
        let start_pos = self.pos;
        let start_line = self.line;
        let start_col = self.column;
        let mut is_float = false;

        if self.peek_byte() == Some(b'-') {
            self.advance_ascii();
        }

        // Integer part
        match self.peek_byte() {
            Some(b'0') => {
                self.advance_ascii();
                if matches!(self.peek_byte(), Some(b'0'..=b'9')) {
                    return Err(self.error(
                        JsonErrorKind::InvalidNumber,
                        "leading zeros are not allowed in JSON numbers",
                    ));
                }
            }
            Some(b'1'..=b'9') => {
                self.advance_ascii();
                while matches!(self.peek_byte(), Some(b'0'..=b'9')) {
                    self.advance_ascii();
                }
            }
            _ => {
                return Err(self.error(
                    JsonErrorKind::InvalidNumber,
                    "expected digit in JSON number",
                ));
            }
        }

        // Optional fractional part
        if self.peek_byte() == Some(b'.') {
            is_float = true;
            self.advance_ascii();
            if !matches!(self.peek_byte(), Some(b'0'..=b'9')) {
                return Err(self.error(
                    JsonErrorKind::InvalidNumber,
                    "expected at least one digit after decimal point",
                ));
            }
            while matches!(self.peek_byte(), Some(b'0'..=b'9')) {
                self.advance_ascii();
            }
        }

        // Optional exponent part
        if matches!(self.peek_byte(), Some(b'e' | b'E')) {
            is_float = true;
            self.advance_ascii();
            if matches!(self.peek_byte(), Some(b'+' | b'-')) {
                self.advance_ascii();
            }
            if !matches!(self.peek_byte(), Some(b'0'..=b'9')) {
                return Err(self.error(
                    JsonErrorKind::InvalidNumber,
                    "expected at least one digit in number exponent",
                ));
            }
            while matches!(self.peek_byte(), Some(b'0'..=b'9')) {
                self.advance_ascii();
            }
        }

        let slice = &self.src[start_pos..self.pos];
        if !is_float {
            if slice == "-0" {
                return Ok(JsonValue::Float(-0.0));
            }
            if let Ok(int_val) = slice.parse::<i64>() {
                return Ok(JsonValue::Int(int_val));
            }
        }

        let float_val = slice.parse::<f64>().map_err(|_| {
            JsonError::new(
                JsonErrorKind::InvalidNumber,
                format!("failed to parse number '{slice}'"),
                start_pos,
                start_line,
                start_col,
            )
        })?;

        if !float_val.is_finite() {
            return Err(JsonError::new(
                JsonErrorKind::InvalidNumber,
                format!("number '{slice}' overflows finite IEEE-754 range"),
                start_pos,
                start_line,
                start_col,
            ));
        }

        Ok(JsonValue::Float(float_val))
    }
}

fn serialize_value(val: &JsonValue, options: &SerializeOptions, depth: usize, out: &mut String) {
    match val {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::Int(n) => {
            use fmt::Write as _;
            let _ = write!(out, "{n}");
        }
        JsonValue::Float(f) => {
            if !f.is_finite() {
                // RFC 8259 forbids NaN/Infinity; serialize as null per JSON.stringify convention.
                out.push_str("null");
            } else if *f == 0.0 {
                if f.is_sign_negative() {
                    out.push_str("-0.0");
                } else {
                    out.push('0');
                }
            } else {
                use fmt::Write as _;
                let _ = write!(out, "{f}");
            }
        }
        JsonValue::String(s) => write_escaped_string(s, options.escape_non_ascii, out),
        JsonValue::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if options.pretty {
                    out.push('\n');
                    write_indent(&options.indent, depth + 1, out);
                }
                serialize_value(item, options, depth + 1, out);
            }
            if options.pretty {
                out.push('\n');
                write_indent(&options.indent, depth, out);
            }
            out.push(']');
        }
        JsonValue::Object(entries) => {
            if entries.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            if options.sort_keys {
                let mut sorted: Vec<&(String, JsonValue)> = entries.iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(&b.0));
                for (idx, (k, v)) in sorted.into_iter().enumerate() {
                    write_object_entry(k, v, idx, options, depth, out);
                }
            } else {
                for (idx, (k, v)) in entries.iter().enumerate() {
                    write_object_entry(k, v, idx, options, depth, out);
                }
            }
            if options.pretty {
                out.push('\n');
                write_indent(&options.indent, depth, out);
            }
            out.push('}');
        }
    }
}

fn write_object_entry(
    key: &str,
    value: &JsonValue,
    idx: usize,
    options: &SerializeOptions,
    depth: usize,
    out: &mut String,
) {
    if idx > 0 {
        out.push(',');
    }
    if options.pretty {
        out.push('\n');
        write_indent(&options.indent, depth + 1, out);
    }
    write_escaped_string(key, options.escape_non_ascii, out);
    if options.pretty {
        out.push_str(": ");
    } else {
        out.push(':');
    }
    serialize_value(value, options, depth + 1, out);
}

fn write_indent(unit: &str, depth: usize, out: &mut String) {
    for _ in 0..depth {
        out.push_str(unit);
    }
}

/// Escapes a UTF-8 string as an RFC 8259 JSON string literal (including surrounding quotes).
pub fn write_escaped_string(s: &str, escape_non_ascii: bool, out: &mut String) {
    use fmt::Write as _;
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if escape_non_ascii && !c.is_ascii() => {
                let code = c as u32;
                if code <= 0xFFFF {
                    let _ = write!(out, "\\u{code:04x}");
                } else {
                    let adjusted = code - 0x10000;
                    let high = 0xD800 + ((adjusted >> 10) & 0x3FF);
                    let low = 0xDC00 + (adjusted & 0x3FF);
                    let _ = write!(out, "\\u{high:04x}\\u{low:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Convenience macro for constructing [`JsonValue`] trees cleanly inside `nirvana_devtools`.
#[macro_export]
macro_rules! json_obj {
    ( $( $key:expr => $val:expr ),* $(,)? ) => {{
        #[allow(unused_mut)]
        let mut builder = $crate::json::JsonObjectBuilder::new();
        $(
            builder.push_field($key, $val);
        )*
        builder.build()
    }};
}

/// Convenience macro for constructing [`JsonValue::Array`] instances.
#[macro_export]
macro_rules! json_arr {
    ( $( $val:expr ),* $(,)? ) => {{
        #[allow(unused_mut)]
        let mut builder = $crate::json::JsonArrayBuilder::new();
        $(
            builder.push_item($val);
        )*
        builder.build()
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_primitives_and_numbers() {
        assert_eq!(parse_json("null").unwrap(), JsonValue::Null);
        assert_eq!(parse_json("true").unwrap(), JsonValue::Bool(true));
        assert_eq!(parse_json("false").unwrap(), JsonValue::Bool(false));
        assert_eq!(parse_json("0").unwrap(), JsonValue::Int(0));
        assert_eq!(parse_json("-42").unwrap(), JsonValue::Int(-42));
        assert_eq!(
            parse_json("9223372036854775807").unwrap(),
            JsonValue::Int(i64::MAX)
        );
        assert_eq!(
            parse_json("-9223372036854775808").unwrap(),
            JsonValue::Int(i64::MIN)
        );
        assert_eq!(parse_json("3.125").unwrap(), JsonValue::Float(3.125));
        assert_eq!(parse_json("1.5e2").unwrap(), JsonValue::Float(150.0));
        assert_eq!(parse_json("-2.5E-2").unwrap(), JsonValue::Float(-0.025));
    }

    #[test]
    fn parses_unicode_escapes_and_surrogate_pairs() {
        let v = parse_json(r#""Hello \u0057orld \uD83D\uDE80 \u2603""#).unwrap();
        assert_eq!(v.as_str(), Some("Hello World \u{1F680} \u{2603}"));

        // ASCII-only round-trip re-encodes surrogate pairs cleanly.
        let opts = SerializeOptions {
            escape_non_ascii: true,
            ..SerializeOptions::compact()
        };
        let encoded = v.to_json_with_options(&opts);
        assert!(encoded.contains("\\ud83d\\ude80"));
        assert_eq!(parse_json(&encoded).unwrap(), v);
    }

    #[test]
    fn rejects_invalid_rfc8259_inputs_with_line_column() {
        // Leading zero
        let err = parse_json("01").unwrap_err();
        assert_eq!(err.kind, JsonErrorKind::InvalidNumber);

        // Trailing comma
        let err = parse_json("[1, 2,]").unwrap_err();
        assert_eq!(err.kind, JsonErrorKind::UnexpectedToken);

        // Unpaired high surrogate
        let err = parse_json(r#""\uD83D""#).unwrap_err();
        assert_eq!(err.kind, JsonErrorKind::InvalidUnicodeEscape);

        // Unpaired low surrogate
        let err = parse_json(r#""\uDE00""#).unwrap_err();
        assert_eq!(err.kind, JsonErrorKind::InvalidUnicodeEscape);

        // Unescaped control character
        let err = parse_json("\"line1\nline2\"").unwrap_err();
        assert_eq!(err.kind, JsonErrorKind::ControlCharacterInString);

        // Trailing token on line 2
        let err = parse_json("{\"a\": 1}\nextra").unwrap_err();
        assert_eq!(err.kind, JsonErrorKind::TrailingCharacters);
        assert_eq!(err.line, 2);
        assert_eq!(err.column, 1);

        // Max depth guard
        let deep = "[".repeat(16) + &"]".repeat(16);
        let err = parse_json_with_options(
            &deep,
            ParseOptions {
                max_depth: 8,
                deduplicate_keys: true,
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, JsonErrorKind::MaxDepthExceeded);
    }

    #[test]
    fn json_pointer_and_merge_patch() {
        let mut doc = parse_json(
            r#"{"a":{"b":[10,20,{"c/d":"slash","e~f":"tilde"}]},"remove_me":1}"#,
        )
        .unwrap();

        assert_eq!(doc.pointer("/a/b/1").and_then(JsonValue::as_i64), Some(20));
        assert_eq!(
            doc.pointer("/a/b/2/c~1d").and_then(JsonValue::as_str),
            Some("slash")
        );
        assert_eq!(
            doc.pointer("/a/b/2/e~0f").and_then(JsonValue::as_str),
            Some("tilde")
        );

        let patch = parse_json(r#"{"a":{"added":true},"remove_me":null}"#).unwrap();
        json_merge_patch(&mut doc, patch);
        assert_eq!(doc.pointer("/a/added").and_then(JsonValue::as_bool), Some(true));
        assert!(doc.get("remove_me").is_none());
    }

    #[test]
    fn pretty_and_sorted_serialization_roundtrip() {
        let obj = json_obj! {
            "z" => 1,
            "a" => json_arr!["hello\n\"world\"", true, JsonValue::Null],
            "m" => json_obj! { "nested" => 3.5 }
        };
        let opts = SerializeOptions {
            pretty: true,
            indent: "  ".to_string(),
            escape_non_ascii: false,
            sort_keys: true,
        };
        let text = obj.to_json_with_options(&opts);
        assert!(text.starts_with("{\n  \"a\": ["));
        let reparsed = parse_json(&text).unwrap();
        assert_eq!(reparsed.get_i64("z"), Some(1));
        assert_eq!(reparsed.pointer("/m/nested").and_then(JsonValue::as_f64), Some(3.5));
    }

    #[test]
    fn ndjson_roundtrip() {
        let items = vec![
            json_obj! { "id" => 1, "method" => "DOM.enable" },
            json_obj! { "id" => 2, "method" => "CSS.enable" },
        ];
        let encoded = to_ndjson(&items);
        let decoded = parse_ndjson(&encoded).unwrap();
        assert_eq!(decoded, items);
    }
}
