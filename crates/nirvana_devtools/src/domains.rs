//! Complete Nirvana DevTools Protocol (JSON-RPC 2.0) router and 6 production domains:
//!
//! 1. **DOM** — live inspection, CSS selector querying, outerHTML serialization, attribute
//!    mutation, box-model quads, node highlighting, and hit-testing directly on `nirvana_dom::DomTree`
//!    and `nirvana_layout::LayoutBox`.
//! 2. **CSS** — computed style inspection from `nirvana_style::StyleTree`, matched/inherited
//!    rule resolution, live `setStyleTexts` edits, and `getBackgroundColors` with WCAG contrast.
//! 3. **Runtime & Console** — pluggable JS evaluator callback, `RemoteObject` serialization
//!    with property inspection, and bounded `consoleAPICalled` ring buffer.
//! 4. **Network** — request/response/finish/failure lifecycle tracking, response body cache,
//!    waterfall timings, and full **HAR 1.2** JSON exporter.
//! 5. **Performance & Profiler** — engine metrics, frame-time histogram (p50/p95/p99/jank),
//!    sampling CPU profiler generating CDP call-trees + flamegraph spans, and heap summary.

use std::collections::{HashMap, VecDeque};

use nirvana_dom::{DomTree, NodeData, NodeId, NodeType};
use nirvana_layout::{BoxType, Dimensions, EdgeSizes, LayoutBox};
use nirvana_style::values::{
    BorderStyle, ClearMode, ComputedValues, Direction, Display, FloatMode, Length, MixBlendMode,
    Position, TextAlign, TextTransform, WhiteSpace,
};
use nirvana_style::StyleTree;

use crate::json::{
    JsonObjectBuilder, JsonValue, SerializeOptions, parse_json,
};
use crate::ws_server::base64_encode;

// ============================================================================
// JSON-RPC 2.0 Core Wire Types
// ============================================================================

/// Standard JSON-RPC 2.0 error codes.
pub const RPC_PARSE_ERROR: i64 = -32700;
pub const RPC_INVALID_REQUEST: i64 = -32600;
pub const RPC_METHOD_NOT_FOUND: i64 = -32601;
pub const RPC_INVALID_PARAMS: i64 = -32602;
pub const RPC_INTERNAL_ERROR: i64 = -32603;
pub const RPC_SERVER_ERROR: i64 = -32000;

/// Incoming DevTools Protocol JSON-RPC 2.0 request.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcRequest {
    /// Request correlation ID (integer or string).
    pub id: JsonValue,
    /// Protocol method in `"Domain.command"` format (e.g. `"DOM.getDocument"`).
    pub method: String,
    /// Method parameters object (defaults to empty object if omitted).
    pub params: JsonValue,
    /// Optional CDP session ID for multi-target multiplexing.
    pub session_id: Option<String>,
}

impl RpcRequest {
    /// Parses a JSON-RPC 2.0 request from a [`JsonValue`].
    pub fn from_json(value: &JsonValue) -> Result<Self, RpcError> {
        let Some(_) = value.as_object() else {
            return Err(RpcError::new(
                RPC_INVALID_REQUEST,
                "JSON-RPC request must be a JSON object",
            ));
        };
        let id = value.get("id").cloned().unwrap_or(JsonValue::Null);
        let method = value
            .get_str("method")
            .ok_or_else(|| {
                RpcError::new(RPC_INVALID_REQUEST, "missing or non-string 'method' field")
            })?
            .to_string();
        let params = value
            .get("params")
            .cloned()
            .unwrap_or_else(JsonValue::empty_object);
        let session_id = value.get_str("sessionId").map(str::to_string);
        Ok(Self {
            id,
            method,
            params,
            session_id,
        })
    }
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    /// Standard or domain-specific numeric error code.
    pub code: i64,
    /// Short human-readable error description.
    pub message: String,
    /// Optional structured error details.
    pub data: Option<JsonValue>,
}

impl RpcError {
    /// Constructs a new JSON-RPC error.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Attaches structured error metadata.
    pub fn with_data(mut self, data: JsonValue) -> Self {
        self.data = Some(data);
        self
    }

    /// Serializes this error into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("code", self.code)
            .field("message", self.message.as_str())
            .opt_field("data", self.data.clone())
            .build()
    }
}

/// Outgoing JSON-RPC 2.0 response.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcResponse {
    /// Correlating request ID.
    pub id: JsonValue,
    /// Successful result payload (mutually exclusive with `error`).
    pub result: Option<JsonValue>,
    /// Error payload (mutually exclusive with `result`).
    pub error: Option<RpcError>,
    /// Optional session ID echoed from the request.
    pub session_id: Option<String>,
}

impl RpcResponse {
    /// Builds a successful JSON-RPC response.
    pub fn ok(id: JsonValue, result: JsonValue, session_id: Option<String>) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
            session_id,
        }
    }

    /// Builds an error JSON-RPC response.
    pub fn err(id: JsonValue, error: RpcError, session_id: Option<String>) -> Self {
        Self {
            id,
            result: None,
            error: Some(error),
            session_id,
        }
    }

    /// Serializes this response to a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        let mut b = JsonObjectBuilder::with_capacity(4).field("id", self.id.clone());
        if let Some(ref res) = self.result {
            b.push_field("result", res.clone());
        } else if let Some(ref err) = self.error {
            b.push_field("error", err.to_json());
        }
        if let Some(ref sid) = self.session_id {
            b.push_field("sessionId", sid.as_str());
        }
        b.build()
    }
}

/// Server-initiated DevTools Protocol event notification (no `id` field).
#[derive(Debug, Clone, PartialEq)]
pub struct RpcEvent {
    /// Event method name (e.g. `"Runtime.consoleAPICalled"` or `"DOM.attributeModified"`).
    pub method: String,
    /// Event parameter object.
    pub params: JsonValue,
}

impl RpcEvent {
    /// Creates a new protocol event.
    pub fn new(method: impl Into<String>, params: JsonValue) -> Self {
        Self {
            method: method.into(),
            params,
        }
    }

    /// Serializes this event to a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("method", self.method.as_str())
            .field("params", self.params.clone())
            .build()
    }
}

// ============================================================================
// Highlight Overlay State (DOM.highlightNode / DOM.hideHighlight)
// ============================================================================

/// RGBA color used in DevTools highlight configurations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HighlightRgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: f32,
}

impl HighlightRgba {
    /// Creates a new RGBA highlight color.
    pub const fn new(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self { r, g, b, a }
    }

    fn from_json(val: &JsonValue) -> Option<Self> {
        let r = val.get_u64("r")?.min(255) as u8;
        let g = val.get_u64("g")?.min(255) as u8;
        let b = val.get_u64("b")?.min(255) as u8;
        let a = val.get_f64("a").unwrap_or(1.0).clamp(0.0, 1.0) as f32;
        Some(Self { r, g, b, a })
    }

    /// Serializes this color to a CDP RGBA JSON object.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("r", u32::from(self.r))
            .field("g", u32::from(self.g))
            .field("b", u32::from(self.b))
            .field("a", f64::from(self.a))
            .build()
    }
}

/// Configuration for painting a DOM node highlight overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct HighlightConfig {
    /// Whether to display the floating dimension/selector info tooltip.
    pub show_info: bool,
    /// Whether to display dashed ruler extension lines.
    pub show_rulers: bool,
    /// Fill color for the content box.
    pub content_color: HighlightRgba,
    /// Fill color for the padding region.
    pub padding_color: HighlightRgba,
    /// Fill color for the border region.
    pub border_color: HighlightRgba,
    /// Fill color for the margin region.
    pub margin_color: HighlightRgba,
}

impl Default for HighlightConfig {
    fn default() -> Self {
        Self {
            show_info: true,
            show_rulers: false,
            content_color: HighlightRgba::new(111, 168, 220, 0.66),
            padding_color: HighlightRgba::new(147, 196, 125, 0.55),
            border_color: HighlightRgba::new(255, 229, 153, 0.66),
            margin_color: HighlightRgba::new(246, 178, 107, 0.66),
        }
    }
}

impl HighlightConfig {
    /// Parses a [`HighlightConfig`] from a CDP `highlightConfig` object.
    pub fn from_json(val: &JsonValue) -> Self {
        let mut cfg = Self::default();
        if let Some(b) = val.get_bool("showInfo") {
            cfg.show_info = b;
        }
        if let Some(b) = val.get_bool("showRulers") {
            cfg.show_rulers = b;
        }
        if let Some(c) = val.get("contentColor").and_then(HighlightRgba::from_json) {
            cfg.content_color = c;
        }
        if let Some(c) = val.get("paddingColor").and_then(HighlightRgba::from_json) {
            cfg.padding_color = c;
        }
        if let Some(c) = val.get("borderColor").and_then(HighlightRgba::from_json) {
            cfg.border_color = c;
        }
        if let Some(c) = val.get("marginColor").and_then(HighlightRgba::from_json) {
            cfg.margin_color = c;
        }
        cfg
    }
}

/// Active highlight state stored in [`DevToolsSession`].
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveHighlight {
    /// Highlighted DOM node ID.
    pub node_id: NodeId,
    /// Visual highlight configuration.
    pub config: HighlightConfig,
}

// ============================================================================
// CSS Stylesheet Tracking (CSS.getMatchedStylesForNode / CSS.setStyleTexts)
// ============================================================================

/// A single CSS declaration (`property: value [!important]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedDeclaration {
    pub name: String,
    pub value: String,
    pub important: bool,
    pub disabled: bool,
}

impl TrackedDeclaration {
    /// Creates a new enabled CSS declaration.
    pub fn new(name: impl Into<String>, value: impl Into<String>, important: bool) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            important,
            disabled: false,
        }
    }

    /// Formats this declaration as `"name: value"` (plus `" !important"` if set).
    pub fn to_css_text(&self) -> String {
        if self.important {
            format!("{}: {} !important", self.name, self.value)
        } else {
            format!("{}: {}", self.name, self.value)
        }
    }

    /// Serializes to CDP `CSSProperty` JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("name", self.name.as_str())
            .field("value", self.value.as_str())
            .field("important", self.important)
            .field("disabled", self.disabled)
            .field("text", format!("{};", self.to_css_text()))
            .build()
    }
}

/// A tracked stylesheet rule exposed by `CSS.getMatchedStylesForNode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedCssRule {
    /// Rule stylesheet ID (e.g. `"sheet-1"`).
    pub style_sheet_id: String,
    /// Selector text (e.g. `"div.card > h2"`).
    pub selector_text: String,
    /// Origin (`"regular"`, `"user-agent"`, `"injected"`).
    pub origin: String,
    /// Declarations inside the rule block.
    pub declarations: Vec<TrackedDeclaration>,
}

impl TrackedCssRule {
    /// Creates a new author (`"regular"`) CSS rule.
    pub fn new(
        style_sheet_id: impl Into<String>,
        selector_text: impl Into<String>,
        declarations: Vec<TrackedDeclaration>,
    ) -> Self {
        Self {
            style_sheet_id: style_sheet_id.into(),
            selector_text: selector_text.into(),
            origin: "regular".to_string(),
            declarations,
        }
    }

    /// Serializes all declarations into a `cssText` string.
    pub fn css_text(&self) -> String {
        self.declarations
            .iter()
            .filter(|d| !d.disabled)
            .map(|d| format!("{};", d.to_css_text()))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Serializes to CDP `RuleMatch` JSON.
    pub fn to_rule_match_json(&self) -> JsonValue {
        let props: Vec<JsonValue> = self.declarations.iter().map(TrackedDeclaration::to_json).collect();
        let style_obj = JsonObjectBuilder::new()
            .field("styleSheetId", self.style_sheet_id.as_str())
            .field("cssProperties", JsonValue::Array(props))
            .field("cssText", self.css_text())
            .build();
        let selector_list = JsonObjectBuilder::new()
            .field("text", self.selector_text.as_str())
            .field(
                "selectors",
                JsonValue::Array(
                    self.selector_text
                        .split(',')
                        .map(|s| {
                            JsonObjectBuilder::new()
                                .field("text", s.trim())
                                .build()
                        })
                        .collect(),
                ),
            )
            .build();
        let rule_obj = JsonObjectBuilder::new()
            .field("styleSheetId", self.style_sheet_id.as_str())
            .field("selectorList", selector_list)
            .field("origin", self.origin.as_str())
            .field("style", style_obj)
            .build();
        JsonObjectBuilder::new()
            .field("rule", rule_obj)
            .field("matchingSelectors", JsonValue::Array(vec![JsonValue::Int(0)]))
            .build()
    }
}

/// Parses an inline CSS declaration block (e.g. `"color: red; font-size: 16px !important"`).
pub fn parse_css_declarations(css_text: &str) -> Vec<TrackedDeclaration> {
    let mut out = Vec::new();
    for raw_decl in css_text.split(';') {
        let trimmed = raw_decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((name_raw, val_raw)) = trimmed.split_once(':') else {
            continue;
        };
        let name = name_raw.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let val_trimmed = val_raw.trim();
        let (value, important) = if let Some(stripped) = val_trimmed
            .strip_suffix("!important")
            .or_else(|| val_trimmed.strip_suffix("!IMPORTANT"))
        {
            (stripped.trim().to_string(), true)
        } else {
            (val_trimmed.to_string(), false)
        };
        out.push(TrackedDeclaration::new(name, value, important));
    }
    out
}

/// Formats a slice of [`TrackedDeclaration`]s into a normalized inline `style` attribute value.
pub fn format_css_declarations(decls: &[TrackedDeclaration]) -> String {
    decls
        .iter()
        .filter(|d| !d.disabled)
        .map(|d| format!("{};", d.to_css_text()))
        .collect::<Vec<_>>()
        .join(" ")
}

// ============================================================================
// Runtime & Console Domain Types
// ============================================================================

/// Severity/type of a console API message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsoleLevel {
    Log,
    Warn,
    Error,
    Info,
    Debug,
    Table,
    Trace,
    Dir,
    Assert,
}

impl ConsoleLevel {
    /// Returns the CDP `Runtime.consoleAPICalled` type string.
    pub fn as_cdp_str(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Warn => "warning",
            Self::Error => "error",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Table => "table",
            Self::Trace => "trace",
            Self::Dir => "dir",
            Self::Assert => "assert",
        }
    }

    /// Parses a console level string case-insensitively.
    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "warn" | "warning" => Self::Warn,
            "error" => Self::Error,
            "info" => Self::Info,
            "debug" => Self::Debug,
            "table" => Self::Table,
            "trace" => Self::Trace,
            "dir" => Self::Dir,
            "assert" => Self::Assert,
            _ => Self::Log,
        }
    }
}

/// A single JavaScript stack frame used in Console traces and CPU profiles.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CallFrame {
    pub function_name: String,
    pub script_id: String,
    pub url: String,
    pub line_number: u32,
    pub column_number: u32,
}

impl CallFrame {
    /// Creates a new call frame descriptor.
    pub fn new(
        function_name: impl Into<String>,
        url: impl Into<String>,
        line_number: u32,
        column_number: u32,
    ) -> Self {
        Self {
            function_name: function_name.into(),
            script_id: "1".to_string(),
            url: url.into(),
            line_number,
            column_number,
        }
    }

    /// Serializes to CDP `Runtime.CallFrame` JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("functionName", self.function_name.as_str())
            .field("scriptId", self.script_id.as_str())
            .field("url", self.url.as_str())
            .field("lineNumber", self.line_number)
            .field("columnNumber", self.column_number)
            .build()
    }
}

/// CDP `Runtime.RemoteObject` representation of a JS value.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteObject {
    /// Object type (`"object"`, `"function"`, `"undefined"`, `"string"`, `"number"`, `"boolean"`, `"symbol"`, `"bigint"`).
    pub object_type: String,
    /// Optional subtype (`"array"`, `"null"`, `"node"`, `"regexp"`, `"date"`, `"map"`, `"set"`, `"error"`).
    pub subtype: Option<String>,
    /// Optional class name (e.g. `"Object"`, `"Array"`, `"TypeError"`).
    pub class_name: Option<String>,
    /// Primitive value (if serializable).
    pub value: Option<JsonValue>,
    /// Unserializable value representation (e.g. `"NaN"`, `"Infinity"`, `"-0"`).
    pub unserializable_value: Option<String>,
    /// Human-readable string description.
    pub description: Option<String>,
    /// Opaque handle ID for object inspection via `Runtime.getProperties`.
    pub object_id: Option<String>,
}

impl RemoteObject {
    /// Constructs an `undefined` remote object.
    pub fn undefined() -> Self {
        Self {
            object_type: "undefined".to_string(),
            subtype: None,
            class_name: None,
            value: None,
            unserializable_value: None,
            description: Some("undefined".to_string()),
            object_id: None,
        }
    }

    /// Constructs a `null` remote object.
    pub fn null() -> Self {
        Self {
            object_type: "object".to_string(),
            subtype: Some("null".to_string()),
            class_name: None,
            value: Some(JsonValue::Null),
            unserializable_value: None,
            description: Some("null".to_string()),
            object_id: None,
        }
    }

    /// Constructs a string remote object.
    pub fn string(s: impl Into<String>) -> Self {
        let s = s.into();
        Self {
            object_type: "string".to_string(),
            subtype: None,
            class_name: None,
            description: Some(s.clone()),
            value: Some(JsonValue::String(s)),
            unserializable_value: None,
            object_id: None,
        }
    }

    /// Constructs a boolean remote object.
    pub fn boolean(b: bool) -> Self {
        Self {
            object_type: "boolean".to_string(),
            subtype: None,
            class_name: None,
            value: Some(JsonValue::Bool(b)),
            unserializable_value: None,
            description: Some(if b { "true" } else { "false" }.to_string()),
            object_id: None,
        }
    }

    /// Constructs a number remote object (handling `NaN`, `Infinity`, `-Infinity`, `-0`).
    pub fn number(n: f64) -> Self {
        if n.is_nan() {
            return Self {
                object_type: "number".to_string(),
                subtype: None,
                class_name: None,
                value: None,
                unserializable_value: Some("NaN".to_string()),
                description: Some("NaN".to_string()),
                object_id: None,
            };
        }
        if n.is_infinite() {
            let s = if n.is_sign_positive() {
                "Infinity"
            } else {
                "-Infinity"
            };
            return Self {
                object_type: "number".to_string(),
                subtype: None,
                class_name: None,
                value: None,
                unserializable_value: Some(s.to_string()),
                description: Some(s.to_string()),
                object_id: None,
            };
        }
        let val = if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
            JsonValue::Int(n as i64)
        } else {
            JsonValue::Float(n)
        };
        Self {
            object_type: "number".to_string(),
            subtype: None,
            class_name: None,
            description: Some(val.to_json_string()),
            value: Some(val),
            unserializable_value: None,
            object_id: None,
        }
    }

    /// Converts an arbitrary [`JsonValue`] into a [`RemoteObject`].
    pub fn from_json_value(val: JsonValue) -> Self {
        match val {
            JsonValue::Null => Self::null(),
            JsonValue::Bool(b) => Self::boolean(b),
            JsonValue::Int(i) => Self {
                object_type: "number".to_string(),
                subtype: None,
                class_name: None,
                description: Some(i.to_string()),
                value: Some(JsonValue::Int(i)),
                unserializable_value: None,
                object_id: None,
            },
            JsonValue::Float(f) => Self::number(f),
            JsonValue::String(s) => Self::string(s),
            JsonValue::Array(items) => {
                let desc = format!("Array({})", items.len());
                Self {
                    object_type: "object".to_string(),
                    subtype: Some("array".to_string()),
                    class_name: Some("Array".to_string()),
                    value: Some(JsonValue::Array(items)),
                    unserializable_value: None,
                    description: Some(desc),
                    object_id: None,
                }
            }
            JsonValue::Object(entries) => {
                let desc = format!("Object({} keys)", entries.len());
                Self {
                    object_type: "object".to_string(),
                    subtype: None,
                    class_name: Some("Object".to_string()),
                    value: Some(JsonValue::Object(entries)),
                    unserializable_value: None,
                    description: Some(desc),
                    object_id: None,
                }
            }
        }
    }

    /// Serializes this [`RemoteObject`] to CDP JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("type", self.object_type.as_str())
            .opt_field("subtype", self.subtype.as_deref())
            .opt_field("className", self.class_name.as_deref())
            .opt_field("value", self.value.clone())
            .opt_field("unserializableValue", self.unserializable_value.as_deref())
            .opt_field("description", self.description.as_deref())
            .opt_field("objectId", self.object_id.as_deref())
            .build()
    }
}

/// Evaluation result returned by a pluggable JS evaluator callback.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalResult {
    /// Resulting remote object.
    pub result: RemoteObject,
    /// Optional exception message if evaluation threw.
    pub exception: Option<String>,
    /// Optional properties map if the result should be inspectable by `objectId`.
    pub properties: Vec<(String, RemoteObject)>,
}

impl EvalResult {
    /// Creates a successful evaluation result.
    pub fn ok(result: RemoteObject) -> Self {
        Self {
            result,
            exception: None,
            properties: Vec::new(),
        }
    }

    /// Creates a thrown-exception evaluation result.
    pub fn exception(message: impl Into<String>) -> Self {
        let msg = message.into();
        Self {
            result: RemoteObject {
                object_type: "object".to_string(),
                subtype: Some("error".to_string()),
                class_name: Some("Error".to_string()),
                value: None,
                unserializable_value: None,
                description: Some(msg.clone()),
                object_id: None,
            },
            exception: Some(msg),
            properties: Vec::new(),
        }
    }
}

/// A single recorded console API entry.
#[derive(Debug, Clone, PartialEq)]
pub struct ConsoleMessage {
    /// Monotonic sequence number.
    pub id: u64,
    /// Severity/type (`log`, `warn`, `error`, `info`, `table`, `trace`, ...).
    pub level: ConsoleLevel,
    /// Formatted text summary of arguments.
    pub text: String,
    /// Structured remote-object arguments.
    pub args: Vec<RemoteObject>,
    /// Timestamp in milliseconds since epoch (or session start).
    pub timestamp_ms: f64,
    /// Optional source URL.
    pub url: Option<String>,
    /// Optional source line number.
    pub line_number: Option<u32>,
    /// Optional stack trace frames.
    pub stack_trace: Vec<CallFrame>,
}

impl ConsoleMessage {
    /// Serializes to CDP `Runtime.consoleAPICalled` event params.
    pub fn to_cdp_event_params(&self) -> JsonValue {
        let args_json: Vec<JsonValue> = self.args.iter().map(RemoteObject::to_json).collect();
        let mut b = JsonObjectBuilder::new()
            .field("type", self.level.as_cdp_str())
            .field("args", JsonValue::Array(args_json))
            .field("executionContextId", 1)
            .field("timestamp", self.timestamp_ms);
        if !self.stack_trace.is_empty() {
            let frames: Vec<JsonValue> = self.stack_trace.iter().map(CallFrame::to_json).collect();
            b.push_field(
                "stackTrace",
                JsonObjectBuilder::new()
                    .field("callFrames", JsonValue::Array(frames))
                    .build(),
            );
        }
        b.build()
    }
}

/// Bounded ring buffer storing console messages (`max_messages`, default 1,000).
#[derive(Debug, Clone)]
pub struct ConsoleStore {
    max_messages: usize,
    next_id: u64,
    messages: VecDeque<ConsoleMessage>,
}

impl Default for ConsoleStore {
    fn default() -> Self {
        Self::new(1000)
    }
}

impl ConsoleStore {
    /// Creates a new console ring buffer with capacity `max_messages`.
    pub fn new(max_messages: usize) -> Self {
        let cap = max_messages.max(1);
        Self {
            max_messages: cap,
            next_id: 1,
            messages: VecDeque::with_capacity(cap.min(256)),
        }
    }

    /// Appends a console message, evicting the oldest entry if full.
    pub fn push(
        &mut self,
        level: ConsoleLevel,
        args: Vec<RemoteObject>,
        timestamp_ms: f64,
        stack_trace: Vec<CallFrame>,
    ) -> ConsoleMessage {
        let text = args
            .iter()
            .map(|a| {
                a.description
                    .clone()
                    .or_else(|| a.value.as_ref().map(JsonValue::to_json_string))
                    .unwrap_or_else(|| a.object_type.clone())
            })
            .collect::<Vec<_>>()
            .join(" ");
        let url = stack_trace.first().map(|f| f.url.clone());
        let line_number = stack_trace.first().map(|f| f.line_number);
        let msg = ConsoleMessage {
            id: self.next_id,
            level,
            text,
            args,
            timestamp_ms,
            url,
            line_number,
            stack_trace,
        };
        self.next_id += 1;
        if self.messages.len() >= self.max_messages {
            self.messages.pop_front();
        }
        self.messages.push_back(msg.clone());
        msg
    }

    /// Returns all currently retained console messages in chronological order.
    pub fn messages(&self) -> &VecDeque<ConsoleMessage> {
        &self.messages
    }

    /// Clears all retained console messages.
    pub fn clear(&mut self) {
        self.messages.clear();
    }

    /// Returns the number of retained messages.
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// Returns `true` if no messages are stored.
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

// ============================================================================
// Network Domain & HAR 1.2 Exporter
// ============================================================================

/// Detailed waterfall timing phases in milliseconds (compatible with HAR 1.2 `timings`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResourceTiming {
    pub blocked_ms: f64,
    pub dns_ms: f64,
    pub connect_ms: f64,
    pub ssl_ms: f64,
    pub send_ms: f64,
    pub wait_ms: f64,
    pub receive_ms: f64,
}

impl Default for ResourceTiming {
    fn default() -> Self {
        Self {
            blocked_ms: 0.0,
            dns_ms: -1.0,
            connect_ms: -1.0,
            ssl_ms: -1.0,
            send_ms: 0.5,
            wait_ms: 1.0,
            receive_ms: 0.5,
        }
    }
}

impl ResourceTiming {
    /// Computes the total non-negative elapsed time in milliseconds.
    pub fn total_ms(&self) -> f64 {
        let pos = |v: f64| if v > 0.0 { v } else { 0.0 };
        pos(self.blocked_ms)
            + pos(self.dns_ms)
            + pos(self.connect_ms)
            + pos(self.send_ms)
            + pos(self.wait_ms)
            + pos(self.receive_ms)
    }

    /// Serializes to HAR 1.2 `timings` object.
    pub fn to_har_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("blocked", self.blocked_ms)
            .field("dns", self.dns_ms)
            .field("connect", self.connect_ms)
            .field("send", self.send_ms)
            .field("wait", self.wait_ms)
            .field("receive", self.receive_ms)
            .field("ssl", self.ssl_ms)
            .build()
    }
}

/// Lifecycle status of a tracked network request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkEntryStatus {
    Pending,
    Receiving,
    Finished,
    Failed,
}

/// Complete record of an HTTP/HTTPS network transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkEntry {
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub resource_type: String,
    pub started_timestamp_ms: f64,
    pub started_iso8601: String,
    pub request_headers: Vec<(String, String)>,
    pub post_data: Option<String>,
    pub status_code: Option<u16>,
    pub status_text: String,
    pub protocol: String,
    pub mime_type: String,
    pub response_headers: Vec<(String, String)>,
    pub response_body: Option<Vec<u8>>,
    pub encoded_data_length: usize,
    pub decoded_body_size: usize,
    pub timing: ResourceTiming,
    pub status: NetworkEntryStatus,
    pub error_text: Option<String>,
    pub from_cache: bool,
    pub server_ip: Option<String>,
}

impl NetworkEntry {
    /// Serializes this entry into a HAR 1.2 `entry` JSON object.
    pub fn to_har_entry(&self) -> JsonValue {
        let req_headers_json: Vec<JsonValue> = self
            .request_headers
            .iter()
            .map(|(k, v)| {
                JsonObjectBuilder::new()
                    .field("name", k.as_str())
                    .field("value", v.as_str())
                    .build()
            })
            .collect();
        let resp_headers_json: Vec<JsonValue> = self
            .response_headers
            .iter()
            .map(|(k, v)| {
                JsonObjectBuilder::new()
                    .field("name", k.as_str())
                    .field("value", v.as_str())
                    .build()
            })
            .collect();

        let query_string = parse_url_query_params(&self.url);

        let mut req_builder = JsonObjectBuilder::new()
            .field("method", self.method.as_str())
            .field("url", self.url.as_str())
            .field("httpVersion", self.protocol.as_str())
            .field("cookies", JsonValue::empty_array())
            .field("headers", JsonValue::Array(req_headers_json))
            .field("queryString", JsonValue::Array(query_string))
            .field("headersSize", -1)
            .field(
                "bodySize",
                self.post_data.as_ref().map_or(0usize, String::len),
            );
        if let Some(ref post) = self.post_data {
            let mime = self
                .request_headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("text/plain");
            req_builder.push_field(
                "postData",
                JsonObjectBuilder::new()
                    .field("mimeType", mime)
                    .field("text", post.as_str())
                    .build(),
            );
        }

        let (content_text, content_encoding) = match &self.response_body {
            Some(bytes) => match std::str::from_utf8(bytes) {
                Ok(s) => (Some(s.to_string()), None),
                Err(_) => (Some(base64_encode(bytes)), Some("base64")),
            },
            None => (None, None),
        };

        let content_obj = JsonObjectBuilder::new()
            .field("size", self.decoded_body_size)
            .field("mimeType", self.mime_type.as_str())
            .opt_field("text", content_text)
            .opt_field("encoding", content_encoding)
            .build();

        let redirect_url = self
            .response_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");

        let resp_obj = JsonObjectBuilder::new()
            .field("status", u32::from(self.status_code.unwrap_or(0)))
            .field("statusText", self.status_text.as_str())
            .field("httpVersion", self.protocol.as_str())
            .field("cookies", JsonValue::empty_array())
            .field("headers", JsonValue::Array(resp_headers_json))
            .field("content", content_obj)
            .field("redirectURL", redirect_url)
            .field("headersSize", -1)
            .field("bodySize", self.encoded_data_length)
            .build();

        JsonObjectBuilder::new()
            .field("pageref", "page_1")
            .field("startedDateTime", self.started_iso8601.as_str())
            .field("time", self.timing.total_ms())
            .field("request", req_builder.build())
            .field("response", resp_obj)
            .field("cache", JsonValue::empty_object())
            .field("timings", self.timing.to_har_json())
            .opt_field("serverIPAddress", self.server_ip.as_deref())
            .build()
    }
}

fn parse_url_query_params(url: &str) -> Vec<JsonValue> {
    let Some((_, query)) = url.split_once('?') else {
        return Vec::new();
    };
    let query = query.split('#').next().unwrap_or(query);
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            JsonObjectBuilder::new()
                .field("name", k)
                .field("value", v)
                .build()
        })
        .collect()
}

/// Network tracker storing all captured requests/responses and exporting HAR 1.2 JSON.
#[derive(Debug, Clone)]
pub struct NetworkStore {
    max_entries: usize,
    entries: Vec<NetworkEntry>,
    index_by_id: HashMap<String, usize>,
    page_title: String,
    page_started_iso: String,
}

impl Default for NetworkStore {
    fn default() -> Self {
        Self::new(500)
    }
}

impl NetworkStore {
    /// Creates a new network store with maximum retained entry count.
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            entries: Vec::new(),
            index_by_id: HashMap::new(),
            page_title: "Nirvana Page".to_string(),
            page_started_iso: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    /// Sets the page title and ISO-8601 start timestamp used in HAR 1.2 export.
    pub fn set_page_info(&mut self, title: impl Into<String>, started_iso: impl Into<String>) {
        self.page_title = title.into();
        self.page_started_iso = started_iso.into();
    }

    /// Records the start of an outgoing request (`Network.requestWillBeSent`).
    #[allow(clippy::too_many_arguments)]
    pub fn record_request(
        &mut self,
        request_id: impl Into<String>,
        url: impl Into<String>,
        method: impl Into<String>,
        resource_type: impl Into<String>,
        headers: Vec<(String, String)>,
        post_data: Option<String>,
        timestamp_ms: f64,
    ) -> &NetworkEntry {
        let req_id = request_id.into();
        if self.entries.len() >= self.max_entries && !self.index_by_id.contains_key(&req_id) {
            self.entries.remove(0);
            self.rebuild_index();
        }
        let entry = NetworkEntry {
            request_id: req_id.clone(),
            url: url.into(),
            method: method.into().to_ascii_uppercase(),
            resource_type: resource_type.into(),
            started_timestamp_ms: timestamp_ms,
            started_iso8601: format_ms_iso8601(timestamp_ms),
            request_headers: headers,
            post_data,
            status_code: None,
            status_text: String::new(),
            protocol: "HTTP/1.1".to_string(),
            mime_type: String::new(),
            response_headers: Vec::new(),
            response_body: None,
            encoded_data_length: 0,
            decoded_body_size: 0,
            timing: ResourceTiming::default(),
            status: NetworkEntryStatus::Pending,
            error_text: None,
            from_cache: false,
            server_ip: None,
        };
        if let Some(&idx) = self.index_by_id.get(&req_id) {
            self.entries[idx] = entry;
            &self.entries[idx]
        } else {
            let idx = self.entries.len();
            self.entries.push(entry);
            self.index_by_id.insert(req_id, idx);
            &self.entries[idx]
        }
    }

    /// Records HTTP response headers and status (`Network.responseReceived`).
    pub fn record_response(
        &mut self,
        request_id: &str,
        status_code: u16,
        status_text: impl Into<String>,
        mime_type: impl Into<String>,
        headers: Vec<(String, String)>,
        timing: ResourceTiming,
    ) -> Option<&NetworkEntry> {
        let &idx = self.index_by_id.get(request_id)?;
        let entry = &mut self.entries[idx];
        entry.status_code = Some(status_code);
        entry.status_text = status_text.into();
        entry.mime_type = mime_type.into();
        entry.response_headers = headers;
        entry.timing = timing;
        entry.status = NetworkEntryStatus::Receiving;
        Some(&self.entries[idx])
    }

    /// Marks a request as finished and attaches its response body (`Network.loadingFinished`).
    pub fn record_finish(
        &mut self,
        request_id: &str,
        body: Vec<u8>,
        encoded_data_length: usize,
    ) -> Option<&NetworkEntry> {
        let &idx = self.index_by_id.get(request_id)?;
        let entry = &mut self.entries[idx];
        entry.decoded_body_size = body.len();
        entry.encoded_data_length = encoded_data_length;
        entry.response_body = Some(body);
        entry.status = NetworkEntryStatus::Finished;
        Some(&self.entries[idx])
    }

    /// Marks a request as failed (`Network.loadingFailed`).
    pub fn record_failure(
        &mut self,
        request_id: &str,
        error_text: impl Into<String>,
    ) -> Option<&NetworkEntry> {
        let &idx = self.index_by_id.get(request_id)?;
        let entry = &mut self.entries[idx];
        entry.error_text = Some(error_text.into());
        entry.status = NetworkEntryStatus::Failed;
        Some(&self.entries[idx])
    }

    /// Looks up a network entry by `request_id`.
    pub fn get(&self, request_id: &str) -> Option<&NetworkEntry> {
        self.index_by_id
            .get(request_id)
            .and_then(|&idx| self.entries.get(idx))
    }

    /// Returns all captured network entries in arrival order.
    pub fn entries(&self) -> &[NetworkEntry] {
        &self.entries
    }

    /// Clears all captured network entries.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.index_by_id.clear();
    }

    /// Exports all captured traffic as a compliant **HAR 1.2** [`JsonValue`].
    pub fn export_har(&self) -> JsonValue {
        let har_entries: Vec<JsonValue> = self.entries.iter().map(NetworkEntry::to_har_entry).collect();
        let page = JsonObjectBuilder::new()
            .field("startedDateTime", self.page_started_iso.as_str())
            .field("id", "page_1")
            .field("title", self.page_title.as_str())
            .field(
                "pageTimings",
                JsonObjectBuilder::new()
                    .field("onContentLoad", -1)
                    .field("onLoad", -1)
                    .build(),
            )
            .build();

        let log = JsonObjectBuilder::new()
            .field("version", "1.2")
            .field(
                "creator",
                JsonObjectBuilder::new()
                    .field("name", "Nirvana DevTools")
                    .field("version", "1.0.0")
                    .build(),
            )
            .field(
                "browser",
                JsonObjectBuilder::new()
                    .field("name", "Nirvana Browser Engine")
                    .field("version", "1.0.0")
                    .build(),
            )
            .field("pages", JsonValue::Array(vec![page]))
            .field("entries", JsonValue::Array(har_entries))
            .build();

        JsonObjectBuilder::new().field("log", log).build()
    }

    /// Exports all captured traffic as a HAR 1.2 JSON string.
    pub fn export_har_string(&self, pretty: bool) -> String {
        let har = self.export_har();
        let opts = if pretty {
            SerializeOptions::pretty()
        } else {
            SerializeOptions::compact()
        };
        har.to_json_with_options(&opts)
    }

    fn rebuild_index(&mut self) {
        self.index_by_id.clear();
        for (idx, e) in self.entries.iter().enumerate() {
            self.index_by_id.insert(e.request_id.clone(), idx);
        }
    }
}

fn format_ms_iso8601(ms: f64) -> String {
    let clamped = if ms.is_finite() && ms >= 0.0 {
        ms as u64
    } else {
        0
    };
    let total_secs = clamped / 1000;
    let millis = clamped % 1000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = (total_secs / 3600) % 24;
    format!("2026-01-01T{hours:02}:{mins:02}:{secs:02}.{millis:03}Z")
}

// ============================================================================
// Performance Metrics, Frame-Time Histogram, Heap Summary & CPU Profiler
// ============================================================================

/// Bucketed frame-time histogram with percentile and jank statistics.
#[derive(Debug, Clone)]
pub struct FrameTimeHistogram {
    samples_ms: Vec<f64>,
    max_samples: usize,
    /// Bucket upper bounds in milliseconds: `[4, 8, 12, 16.67, 25, 33.33, 50, 100, +inf]`.
    bucket_bounds: [f64; 8],
    bucket_counts: [u64; 9],
}

impl Default for FrameTimeHistogram {
    fn default() -> Self {
        Self::new(600)
    }
}

impl FrameTimeHistogram {
    /// Creates a new frame-time histogram retaining up to `max_samples` recent frames.
    pub fn new(max_samples: usize) -> Self {
        Self {
            samples_ms: Vec::with_capacity(max_samples.min(600)),
            max_samples: max_samples.max(1),
            bucket_bounds: [4.0, 8.0, 12.0, 16.67, 25.0, 33.33, 50.0, 100.0],
            bucket_counts: [0; 9],
        }
    }

    /// Records a single rendered frame duration in milliseconds.
    pub fn record_frame_ms(&mut self, duration_ms: f64) {
        if !duration_ms.is_finite() || duration_ms < 0.0 {
            return;
        }
        if self.samples_ms.len() >= self.max_samples {
            self.samples_ms.remove(0);
        }
        self.samples_ms.push(duration_ms);

        let mut placed = false;
        for (idx, &bound) in self.bucket_bounds.iter().enumerate() {
            if duration_ms <= bound {
                self.bucket_counts[idx] += 1;
                placed = true;
                break;
            }
        }
        if !placed {
            self.bucket_counts[8] += 1;
        }
    }

    /// Total recorded frames in the histogram buckets.
    pub fn total_frames(&self) -> u64 {
        self.bucket_counts.iter().sum()
    }

    /// Number of retained samples exceeding 16.67 ms (missed 60fps budget).
    pub fn jank_frames(&self) -> usize {
        self.samples_ms.iter().filter(|&&ms| ms > 16.67).count()
    }

    /// Number of retained samples exceeding 33.33 ms (dropped 30fps budget).
    pub fn dropped_frames(&self) -> usize {
        self.samples_ms.iter().filter(|&&ms| ms > 33.33).count()
    }

    /// Average frame time across retained samples in milliseconds.
    pub fn average_ms(&self) -> f64 {
        if self.samples_ms.is_empty() {
            return 0.0;
        }
        let sum: f64 = self.samples_ms.iter().sum();
        sum / self.samples_ms.len() as f64
    }

    /// Estimated FPS derived from average frame time.
    pub fn estimated_fps(&self) -> f64 {
        let avg = self.average_ms();
        if avg <= 0.001 {
            0.0
        } else {
            1000.0 / avg
        }
    }

    /// Computes percentile `p` in `0.0..=100.0` (e.g. `50.0`, `95.0`, `99.0`).
    pub fn percentile(&self, p: f64) -> f64 {
        if self.samples_ms.is_empty() {
            return 0.0;
        }
        let mut sorted = self.samples_ms.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let rank = ((p.clamp(0.0, 100.0) / 100.0) * (sorted.len() - 1) as f64).round() as usize;
        sorted[rank.min(sorted.len() - 1)]
    }

    /// Returns histogram bucket labels and counts for UI rendering.
    pub fn buckets(&self) -> Vec<(String, u64)> {
        let labels = [
            "<=4ms", "<=8ms", "<=12ms", "<=16.7ms", "<=25ms", "<=33.3ms", "<=50ms", "<=100ms",
            ">100ms",
        ];
        labels
            .iter()
            .zip(self.bucket_counts.iter())
            .map(|(&lbl, &cnt)| (lbl.to_string(), cnt))
            .collect()
    }

    /// Serializes histogram summary to JSON.
    pub fn to_json(&self) -> JsonValue {
        let buckets_json: Vec<JsonValue> = self
            .buckets()
            .into_iter()
            .map(|(label, count)| {
                JsonObjectBuilder::new()
                    .field("bucket", label)
                    .field("count", count)
                    .build()
            })
            .collect();
        JsonObjectBuilder::new()
            .field("totalFrames", self.total_frames())
            .field("avgMs", self.average_ms())
            .field("fps", self.estimated_fps())
            .field("p50Ms", self.percentile(50.0))
            .field("p95Ms", self.percentile(95.0))
            .field("p99Ms", self.percentile(99.0))
            .field("jankFrames", self.jank_frames())
            .field("droppedFrames", self.dropped_frames())
            .field("buckets", JsonValue::Array(buckets_json))
            .build()
    }
}

/// Engine heap and memory usage summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeapSummary {
    pub js_heap_used_bytes: u64,
    pub js_heap_total_bytes: u64,
    pub js_heap_limit_bytes: u64,
    pub dom_nodes_bytes: u64,
    pub style_cache_bytes: u64,
    pub network_cache_bytes: u64,
    pub gc_collections: u64,
}

impl HeapSummary {
    /// Serializes this heap summary to JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("jsHeapUsedSize", self.js_heap_used_bytes)
            .field("jsHeapTotalSize", self.js_heap_total_bytes)
            .field("jsHeapSizeLimit", self.js_heap_limit_bytes)
            .field("domNodesBytes", self.dom_nodes_bytes)
            .field("styleCacheBytes", self.style_cache_bytes)
            .field("networkCacheBytes", self.network_cache_bytes)
            .field("gcCollections", self.gc_collections)
            .build()
    }
}

/// Aggregate engine performance counters exposed by `Performance.getMetrics`.
#[derive(Debug, Clone, Default)]
pub struct PerformanceMetrics {
    pub timestamp_sec: f64,
    pub documents: u64,
    pub frames: u64,
    pub layout_count: u64,
    pub recalc_style_count: u64,
    pub layout_duration_sec: f64,
    pub script_duration_sec: f64,
    pub paint_duration_sec: f64,
    pub composite_duration_sec: f64,
    pub task_duration_sec: f64,
    pub heap: HeapSummary,
    pub frame_histogram: FrameTimeHistogram,
}

impl PerformanceMetrics {
    /// Serializes metrics into CDP `Performance.getMetrics` `{ metrics: [{ name, value }, ...] }`.
    pub fn to_cdp_metrics(&self, dom_node_count: usize) -> JsonValue {
        let pairs: [(&str, f64); 15] = [
            ("Timestamp", self.timestamp_sec),
            ("Documents", self.documents.max(1) as f64),
            ("Frames", self.frames.max(1) as f64),
            ("Nodes", dom_node_count as f64),
            ("LayoutCount", self.layout_count as f64),
            ("RecalcStyleCount", self.recalc_style_count as f64),
            ("LayoutDuration", self.layout_duration_sec),
            ("ScriptDuration", self.script_duration_sec),
            ("PaintDuration", self.paint_duration_sec),
            ("CompositeDuration", self.composite_duration_sec),
            ("TaskDuration", self.task_duration_sec),
            ("JSHeapUsedSize", self.heap.js_heap_used_bytes as f64),
            ("JSHeapTotalSize", self.heap.js_heap_total_bytes as f64),
            ("FrameRateFps", self.frame_histogram.estimated_fps()),
            ("FrameTimeP95Ms", self.frame_histogram.percentile(95.0)),
        ];
        let arr: Vec<JsonValue> = pairs
            .iter()
            .map(|(name, value)| {
                JsonObjectBuilder::new()
                    .field("name", *name)
                    .field("value", *value)
                    .build()
            })
            .collect();
        JsonObjectBuilder::new()
            .field("metrics", JsonValue::Array(arr))
            .build()
    }
}

/// A single node in a sampling CPU profile call-tree (CDP `Profiler.ProfileNode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileNode {
    pub id: u32,
    pub call_frame: CallFrame,
    pub hit_count: u32,
    pub self_time_us: u64,
    pub children: Vec<u32>,
}

impl ProfileNode {
    /// Serializes to CDP `Profiler.ProfileNode` JSON.
    pub fn to_json(&self) -> JsonValue {
        let kids: Vec<JsonValue> = self.children.iter().map(|&c| JsonValue::from(c)).collect();
        JsonObjectBuilder::new()
            .field("id", self.id)
            .field("callFrame", self.call_frame.to_json())
            .field("hitCount", self.hit_count)
            .field("children", JsonValue::Array(kids))
            .build()
    }
}

/// A single horizontal bar in a flamegraph built from a [`CpuProfile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlamegraphSpan {
    pub node_id: u32,
    pub label: String,
    pub url: String,
    pub depth: u32,
    pub start_us: u64,
    pub duration_us: u64,
    pub self_time_us: u64,
}

impl FlamegraphSpan {
    /// Serializes this flamegraph span to JSON.
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("nodeId", self.node_id)
            .field("label", self.label.as_str())
            .field("url", self.url.as_str())
            .field("depth", self.depth)
            .field("startUs", self.start_us)
            .field("durationUs", self.duration_us)
            .field("selfTimeUs", self.self_time_us)
            .build()
    }
}

/// Completed CPU profile returned by `Profiler.stop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuProfile {
    pub nodes: Vec<ProfileNode>,
    pub start_time_us: u64,
    pub end_time_us: u64,
    pub samples: Vec<u32>,
    pub time_deltas_us: Vec<u64>,
}

impl CpuProfile {
    /// Serializes into CDP `Profiler.Profile` JSON.
    pub fn to_cdp_json(&self) -> JsonValue {
        let nodes_json: Vec<JsonValue> = self.nodes.iter().map(ProfileNode::to_json).collect();
        let samples_json: Vec<JsonValue> = self.samples.iter().map(|&s| JsonValue::from(s)).collect();
        let deltas_json: Vec<JsonValue> = self
            .time_deltas_us
            .iter()
            .map(|&d| JsonValue::from(d))
            .collect();
        JsonObjectBuilder::new()
            .field("nodes", JsonValue::Array(nodes_json))
            .field("startTime", self.start_time_us)
            .field("endTime", self.end_time_us)
            .field("samples", JsonValue::Array(samples_json))
            .field("timeDeltas", JsonValue::Array(deltas_json))
            .build()
    }

    /// Generates a flat list of flamegraph spans by folding the call-tree bottom-up.
    pub fn to_flamegraph_spans(&self) -> Vec<FlamegraphSpan> {
        let node_map: HashMap<u32, &ProfileNode> =
            self.nodes.iter().map(|n| (n.id, n)).collect();
        let mut total_map: HashMap<u32, u64> = HashMap::new();

        fn compute_total(
            id: u32,
            node_map: &HashMap<u32, &ProfileNode>,
            total_map: &mut HashMap<u32, u64>,
        ) -> u64 {
            if let Some(&cached) = total_map.get(&id) {
                return cached;
            }
            let Some(node) = node_map.get(&id) else {
                return 0;
            };
            let mut total = node.self_time_us;
            for &child in &node.children {
                total = total.saturating_add(compute_total(child, node_map, total_map));
            }
            total_map.insert(id, total);
            total
        }

        fn emit_spans(
            id: u32,
            depth: u32,
            start_us: u64,
            node_map: &HashMap<u32, &ProfileNode>,
            total_map: &HashMap<u32, u64>,
            out: &mut Vec<FlamegraphSpan>,
        ) {
            let Some(node) = node_map.get(&id) else {
                return;
            };
            let total = total_map.get(&id).copied().unwrap_or(node.self_time_us);
            out.push(FlamegraphSpan {
                node_id: node.id,
                label: if node.call_frame.function_name.is_empty() {
                    "(anonymous)".to_string()
                } else {
                    node.call_frame.function_name.clone()
                },
                url: node.call_frame.url.clone(),
                depth,
                start_us,
                duration_us: total,
                self_time_us: node.self_time_us,
            });
            let mut cursor = start_us;
            for &child in &node.children {
                let child_total = total_map.get(&child).copied().unwrap_or(0);
                emit_spans(child, depth + 1, cursor, node_map, total_map, out);
                cursor = cursor.saturating_add(child_total);
            }
        }

        if self.nodes.is_empty() {
            return Vec::new();
        }
        let root_id = self.nodes[0].id;
        compute_total(root_id, &node_map, &mut total_map);
        let mut spans = Vec::new();
        emit_spans(root_id, 0, 0, &node_map, &total_map, &mut spans);
        spans
    }
}

/// Sampling CPU profiler that builds a prefix call-tree from stack samples.
#[derive(Debug, Clone)]
pub struct CpuProfiler {
    running: bool,
    sampling_interval_us: u64,
    start_time_us: u64,
    current_time_us: u64,
    nodes: Vec<ProfileNode>,
    child_lookup: HashMap<(u32, CallFrame), u32>,
    samples: Vec<u32>,
    time_deltas_us: Vec<u64>,
    last_profile: Option<CpuProfile>,
}

impl Default for CpuProfiler {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuProfiler {
    /// Creates a new idle CPU profiler (default sampling interval: 1000 µs).
    pub fn new() -> Self {
        Self {
            running: false,
            sampling_interval_us: 1000,
            start_time_us: 0,
            current_time_us: 0,
            nodes: Vec::new(),
            child_lookup: HashMap::new(),
            samples: Vec::new(),
            time_deltas_us: Vec::new(),
            last_profile: None,
        }
    }

    /// Returns `true` if profiling is currently active.
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Sets the sampling interval in microseconds.
    pub fn set_sampling_interval_us(&mut self, interval_us: u64) {
        self.sampling_interval_us = interval_us.max(50);
    }

    /// Starts a new sampling CPU profile session.
    pub fn start(&mut self, start_time_us: u64) {
        self.running = true;
        self.start_time_us = start_time_us;
        self.current_time_us = start_time_us;
        self.nodes.clear();
        self.child_lookup.clear();
        self.samples.clear();
        self.time_deltas_us.clear();
        // Root node (id = 1)
        self.nodes.push(ProfileNode {
            id: 1,
            call_frame: CallFrame::new("(root)", "", 0, 0),
            hit_count: 0,
            self_time_us: 0,
            children: Vec::new(),
        });
    }

    /// Records a single call-stack sample from outermost caller to innermost leaf frame.
    pub fn record_sample(&mut self, stack: &[CallFrame], delta_us: u64) {
        if !self.running {
            return;
        }
        let mut parent_id = 1u32;
        for frame in stack {
            let key = (parent_id, frame.clone());
            let next_id = if let Some(&existing) = self.child_lookup.get(&key) {
                existing
            } else {
                let new_id = (self.nodes.len() + 1) as u32;
                self.nodes.push(ProfileNode {
                    id: new_id,
                    call_frame: frame.clone(),
                    hit_count: 0,
                    self_time_us: 0,
                    children: Vec::new(),
                });
                if let Some(parent_node) = self.nodes.get_mut((parent_id - 1) as usize) {
                    parent_node.children.push(new_id);
                }
                self.child_lookup.insert(key, new_id);
                new_id
            };
            parent_id = next_id;
        }
        if let Some(leaf) = self.nodes.get_mut((parent_id - 1) as usize) {
            leaf.hit_count = leaf.hit_count.saturating_add(1);
            leaf.self_time_us = leaf.self_time_us.saturating_add(delta_us);
        }
        self.current_time_us = self.current_time_us.saturating_add(delta_us);
        self.samples.push(parent_id);
        self.time_deltas_us.push(delta_us);
    }

    /// Stops profiling and returns the completed [`CpuProfile`].
    pub fn stop(&mut self) -> Option<CpuProfile> {
        if !self.running {
            return None;
        }
        self.running = false;
        let profile = CpuProfile {
            nodes: self.nodes.clone(),
            start_time_us: self.start_time_us,
            end_time_us: self.current_time_us,
            samples: self.samples.clone(),
            time_deltas_us: self.time_deltas_us.clone(),
        };
        self.last_profile = Some(profile.clone());
        Some(profile)
    }

    /// Returns the most recently completed profile, if any.
    pub fn last_profile(&self) -> Option<&CpuProfile> {
        self.last_profile.as_ref()
    }
}

// ============================================================================
// DevToolsSession — Complete JSON-RPC 2.0 Protocol Router
// ============================================================================

/// Pluggable JavaScript evaluator callback used by `Runtime.evaluate`.
pub type JsEvaluatorCallback = Box<dyn FnMut(&str) -> EvalResult + Send>;

/// Stateful DevTools Protocol session routing JSON-RPC 2.0 commands across all 6 domains.
pub struct DevToolsSession {
    dom_enabled: bool,
    css_enabled: bool,
    runtime_enabled: bool,
    console_enabled: bool,
    network_enabled: bool,
    performance_enabled: bool,
    profiler_enabled: bool,

    active_highlight: Option<ActiveHighlight>,
    tracked_rules: Vec<TrackedCssRule>,
    console: ConsoleStore,
    network: NetworkStore,
    performance: PerformanceMetrics,
    profiler: CpuProfiler,

    evaluator: Option<JsEvaluatorCallback>,
    object_store: HashMap<String, Vec<(String, RemoteObject)>>,
    next_object_id: u64,
    event_queue: VecDeque<RpcEvent>,
    clock_ms: f64,
}

impl Default for DevToolsSession {
    fn default() -> Self {
        Self::new()
    }
}

impl DevToolsSession {
    /// Creates a new DevTools protocol session with all domains initialized.
    pub fn new() -> Self {
        Self {
            dom_enabled: false,
            css_enabled: false,
            runtime_enabled: false,
            console_enabled: false,
            network_enabled: false,
            performance_enabled: false,
            profiler_enabled: false,
            active_highlight: None,
            tracked_rules: Vec::new(),
            console: ConsoleStore::default(),
            network: NetworkStore::default(),
            performance: PerformanceMetrics::default(),
            profiler: CpuProfiler::new(),
            evaluator: None,
            object_store: HashMap::new(),
            next_object_id: 1,
            event_queue: VecDeque::new(),
            clock_ms: 1_700_000_000_000.0,
        }
    }

    /// Attaches a pluggable JS evaluator callback for `Runtime.evaluate`.
    pub fn set_evaluator<F>(&mut self, callback: F)
    where
        F: FnMut(&str) -> EvalResult + Send + 'static,
    {
        self.evaluator = Some(Box::new(callback));
    }

    /// Registers a stylesheet rule for `CSS.getMatchedStylesForNode` and `CSS.setStyleTexts`.
    pub fn add_tracked_css_rule(&mut self, rule: TrackedCssRule) {
        self.tracked_rules.push(rule);
    }

    /// Returns currently tracked stylesheet rules.
    pub fn tracked_css_rules(&self) -> &[TrackedCssRule] {
        &self.tracked_rules
    }

    /// Returns the currently highlighted node & config, if `DOM.highlightNode` is active.
    pub fn active_highlight(&self) -> Option<&ActiveHighlight> {
        self.active_highlight.as_ref()
    }

    /// Returns a reference to the console ring buffer.
    pub fn console(&self) -> &ConsoleStore {
        &self.console
    }

    /// Returns a mutable reference to the console ring buffer.
    pub fn console_mut(&mut self) -> &mut ConsoleStore {
        &mut self.console
    }

    /// Returns a reference to the network store.
    pub fn network(&self) -> &NetworkStore {
        &self.network
    }

    /// Returns a mutable reference to the network store.
    pub fn network_mut(&mut self) -> &mut NetworkStore {
        &mut self.network
    }

    /// Returns a reference to performance metrics & frame-time histogram.
    pub fn performance(&self) -> &PerformanceMetrics {
        &self.performance
    }

    /// Returns a mutable reference to performance metrics & frame-time histogram.
    pub fn performance_mut(&mut self) -> &mut PerformanceMetrics {
        &mut self.performance
    }

    /// Returns a reference to the CPU profiler.
    pub fn profiler(&self) -> &CpuProfiler {
        &self.profiler
    }

    /// Returns a mutable reference to the CPU profiler.
    pub fn profiler_mut(&mut self) -> &mut CpuProfiler {
        &mut self.profiler
    }

    /// Advances the internal session timestamp clock (in milliseconds).
    pub fn set_clock_ms(&mut self, ms: f64) {
        self.clock_ms = ms;
    }

    /// Records a console API call and emits `Runtime.consoleAPICalled` when enabled.
    pub fn log_console(
        &mut self,
        level: ConsoleLevel,
        args: Vec<RemoteObject>,
        stack_trace: Vec<CallFrame>,
    ) -> ConsoleMessage {
        let ts = self.clock_ms;
        self.clock_ms += 1.0;
        let msg = self.console.push(level, args, ts, stack_trace);
        if self.runtime_enabled || self.console_enabled {
            self.push_event(RpcEvent::new(
                "Runtime.consoleAPICalled",
                msg.to_cdp_event_params(),
            ));
        }
        msg
    }

    /// Records a network request and emits `Network.requestWillBeSent` when enabled.
    pub fn record_network_request(
        &mut self,
        request_id: impl Into<String>,
        url: impl Into<String>,
        method: impl Into<String>,
        resource_type: impl Into<String>,
        headers: Vec<(String, String)>,
        post_data: Option<String>,
    ) {
        let ts = self.clock_ms;
        self.clock_ms += 1.0;
        let entry = self.network.record_request(
            request_id,
            url,
            method,
            resource_type,
            headers,
            post_data,
            ts,
        );
        if self.network_enabled {
            let params = JsonObjectBuilder::new()
                .field("requestId", entry.request_id.as_str())
                .field("timestamp", ts / 1000.0)
                .field("type", entry.resource_type.as_str())
                .field(
                    "request",
                    JsonObjectBuilder::new()
                        .field("url", entry.url.as_str())
                        .field("method", entry.method.as_str())
                        .build(),
                )
                .build();
            self.push_event(RpcEvent::new("Network.requestWillBeSent", params));
        }
    }

    /// Records a network response and emits `Network.responseReceived` when enabled.
    pub fn record_network_response(
        &mut self,
        request_id: &str,
        status_code: u16,
        status_text: impl Into<String>,
        mime_type: impl Into<String>,
        headers: Vec<(String, String)>,
        timing: ResourceTiming,
    ) {
        let ts = self.clock_ms;
        self.clock_ms += 1.0;
        let event_params = self
            .network
            .record_response(request_id, status_code, status_text, mime_type, headers, timing)
            .map(|entry| {
                JsonObjectBuilder::new()
                    .field("requestId", entry.request_id.as_str())
                    .field("timestamp", ts / 1000.0)
                    .field("type", entry.resource_type.as_str())
                    .field(
                        "response",
                        JsonObjectBuilder::new()
                            .field("url", entry.url.as_str())
                            .field("status", u32::from(status_code))
                            .field("statusText", entry.status_text.as_str())
                            .field("mimeType", entry.mime_type.as_str())
                            .build(),
                    )
                    .build()
            });
        if self.network_enabled
            && let Some(params) = event_params
        {
            self.push_event(RpcEvent::new("Network.responseReceived", params));
        }
    }

    /// Records completion of a network request and emits `Network.loadingFinished` when enabled.
    pub fn record_network_finish(
        &mut self,
        request_id: &str,
        body: Vec<u8>,
        encoded_data_length: usize,
    ) {
        let ts = self.clock_ms;
        self.clock_ms += 1.0;
        let ok = self
            .network
            .record_finish(request_id, body, encoded_data_length)
            .is_some();
        if self.network_enabled && ok {
            let params = JsonObjectBuilder::new()
                .field("requestId", request_id)
                .field("timestamp", ts / 1000.0)
                .field("encodedDataLength", encoded_data_length)
                .build();
            self.push_event(RpcEvent::new("Network.loadingFinished", params));
        }
    }

    /// Records failure of a network request and emits `Network.loadingFailed` when enabled.
    pub fn record_network_failure(&mut self, request_id: &str, error_text: impl Into<String>) {
        let ts = self.clock_ms;
        self.clock_ms += 1.0;
        let err_str = error_text.into();
        let ok = self
            .network
            .record_failure(request_id, err_str.clone())
            .is_some();
        if self.network_enabled && ok {
            let params = JsonObjectBuilder::new()
                .field("requestId", request_id)
                .field("timestamp", ts / 1000.0)
                .field("errorText", err_str)
                .build();
            self.push_event(RpcEvent::new("Network.loadingFailed", params));
        }
    }

    /// Exports all captured network entries as a HAR 1.2 [`JsonValue`].
    pub fn export_har(&self) -> JsonValue {
        self.network.export_har()
    }

    /// Drains all queued protocol events in FIFO order.
    pub fn drain_events(&mut self) -> Vec<RpcEvent> {
        self.event_queue.drain(..).collect()
    }

    /// Returns the number of queued protocol events waiting to be drained.
    pub fn pending_event_count(&self) -> usize {
        self.event_queue.len()
    }

    fn push_event(&mut self, event: RpcEvent) {
        if self.event_queue.len() >= 2048 {
            self.event_queue.pop_front();
        }
        self.event_queue.push_back(event);
    }

    /// Parses a raw JSON-RPC 2.0 text frame, routes it to the target domain, and returns
    /// the serialized JSON-RPC 2.0 response string.
    pub fn handle_json_message(
        &mut self,
        raw: &str,
        dom: &mut DomTree,
        styles: Option<&StyleTree>,
        layout: Option<&LayoutBox>,
    ) -> String {
        let parsed = match parse_json(raw) {
            Ok(v) => v,
            Err(err) => {
                let resp = RpcResponse::err(
                    JsonValue::Null,
                    RpcError::new(RPC_PARSE_ERROR, format!("parse error: {err}")),
                    None,
                );
                return resp.to_json().to_json_string();
            }
        };

        let req = match RpcRequest::from_json(&parsed) {
            Ok(r) => r,
            Err(err) => {
                let id = parsed.get("id").cloned().unwrap_or(JsonValue::Null);
                let resp = RpcResponse::err(id, err, None);
                return resp.to_json().to_json_string();
            }
        };

        let resp = self.dispatch(&req, dom, styles, layout);
        resp.to_json().to_json_string()
    }

    /// Dispatches a parsed [`RpcRequest`] to the appropriate DevTools domain handler.
    pub fn dispatch(
        &mut self,
        req: &RpcRequest,
        dom: &mut DomTree,
        styles: Option<&StyleTree>,
        layout: Option<&LayoutBox>,
    ) -> RpcResponse {
        let result = match req.method.as_str() {
            // ---------------- DOM Domain ----------------
            "DOM.enable" => {
                self.dom_enabled = true;
                Ok(JsonValue::empty_object())
            }
            "DOM.disable" => {
                self.dom_enabled = false;
                Ok(JsonValue::empty_object())
            }
            "DOM.getDocument" => self.dom_get_document(&req.params, dom),
            "DOM.describeNode" => self.dom_describe_node(&req.params, dom),
            "DOM.querySelector" => self.dom_query_selector(&req.params, dom),
            "DOM.querySelectorAll" => self.dom_query_selector_all(&req.params, dom),
            "DOM.getOuterHTML" => self.dom_get_outer_html(&req.params, dom),
            "DOM.setAttributeValue" => self.dom_set_attribute_value(&req.params, dom),
            "DOM.removeAttribute" => self.dom_remove_attribute(&req.params, dom),
            "DOM.setAttributesAsText" => self.dom_set_attributes_as_text(&req.params, dom),
            "DOM.setNodeValue" => self.dom_set_node_value(&req.params, dom),
            "DOM.removeNode" => self.dom_remove_node(&req.params, dom),
            "DOM.getBoxModel" => self.dom_get_box_model(&req.params, dom, styles, layout),
            "DOM.highlightNode" | "Overlay.highlightNode" => {
                self.dom_highlight_node(&req.params, dom)
            }
            "DOM.hideHighlight" | "Overlay.hideHighlight" => {
                self.active_highlight = None;
                Ok(JsonValue::empty_object())
            }
            "DOM.getNodeForLocation" => self.dom_get_node_for_location(&req.params, layout),

            // ---------------- CSS Domain ----------------
            "CSS.enable" => {
                self.css_enabled = true;
                Ok(JsonValue::empty_object())
            }
            "CSS.disable" => {
                self.css_enabled = false;
                Ok(JsonValue::empty_object())
            }
            "CSS.getComputedStyleForNode" => {
                self.css_get_computed_style(&req.params, dom, styles)
            }
            "CSS.getMatchedStylesForNode" => self.css_get_matched_styles(&req.params, dom),
            "CSS.setStyleTexts" => self.css_set_style_texts(&req.params, dom),
            "CSS.getBackgroundColors" => self.css_get_background_colors(&req.params, dom, styles),

            // ---------------- Runtime & Console Domains ----------------
            "Runtime.enable" => {
                self.runtime_enabled = true;
                Ok(JsonValue::empty_object())
            }
            "Runtime.disable" => {
                self.runtime_enabled = false;
                Ok(JsonValue::empty_object())
            }
            "Runtime.evaluate" => self.runtime_evaluate(&req.params, dom),
            "Runtime.getProperties" => self.runtime_get_properties(&req.params),
            "Runtime.releaseObject" => {
                if let Some(oid) = req.params.get_str("objectId") {
                    self.object_store.remove(oid);
                }
                Ok(JsonValue::empty_object())
            }
            "Runtime.discardConsoleEntries" | "Console.clearMessages" => {
                self.console.clear();
                Ok(JsonValue::empty_object())
            }
            "Console.enable" => {
                self.console_enabled = true;
                Ok(JsonValue::empty_object())
            }
            "Console.disable" => {
                self.console_enabled = false;
                Ok(JsonValue::empty_object())
            }

            // ---------------- Network Domain ----------------
            "Network.enable" => {
                self.network_enabled = true;
                Ok(JsonValue::empty_object())
            }
            "Network.disable" => {
                self.network_enabled = false;
                Ok(JsonValue::empty_object())
            }
            "Network.clear" => {
                self.network.clear();
                Ok(JsonValue::empty_object())
            }
            "Network.getResponseBody" => self.network_get_response_body(&req.params),
            "Network.getRequestPostData" => self.network_get_request_post_data(&req.params),
            "Network.getEntries" => self.network_get_entries(),
            "Network.exportHar" => Ok(self.network.export_har()),

            // ---------------- Performance & Profiler Domains ----------------
            "Performance.enable" => {
                self.performance_enabled = true;
                Ok(JsonValue::empty_object())
            }
            "Performance.disable" => {
                self.performance_enabled = false;
                Ok(JsonValue::empty_object())
            }
            "Performance.getMetrics" => Ok(self.performance.to_cdp_metrics(dom.node_count())),
            "Performance.getFrameHistogram" => Ok(self.performance.frame_histogram.to_json()),
            "Performance.getHeapSummary" | "Memory.getHeapSummary" => {
                Ok(self.performance.heap.to_json())
            }
            "Profiler.enable" => {
                self.profiler_enabled = true;
                Ok(JsonValue::empty_object())
            }
            "Profiler.disable" => {
                self.profiler_enabled = false;
                Ok(JsonValue::empty_object())
            }
            "Profiler.setSamplingInterval" => match req.params.get_u64("interval") {
                Some(interval) => {
                    self.profiler.set_sampling_interval_us(interval);
                    Ok(JsonValue::empty_object())
                }
                None => Err(RpcError::new(
                    RPC_INVALID_PARAMS,
                    "missing integer 'interval'",
                )),
            },
            "Profiler.start" => {
                let now_us = (self.clock_ms * 1000.0) as u64;
                self.profiler.start(now_us);
                Ok(JsonValue::empty_object())
            }
            "Profiler.stop" => match self.profiler.stop() {
                Some(profile) => {
                    let spans: Vec<JsonValue> = profile
                        .to_flamegraph_spans()
                        .iter()
                        .map(FlamegraphSpan::to_json)
                        .collect();
                    Ok(JsonObjectBuilder::new()
                        .field("profile", profile.to_cdp_json())
                        .field("flamegraph", JsonValue::Array(spans))
                        .build())
                }
                None => Err(RpcError::new(
                    RPC_SERVER_ERROR,
                    "CPU profiler is not currently running",
                )),
            },

            other => Err(RpcError::new(
                RPC_METHOD_NOT_FOUND,
                format!("method '{other}' not found"),
            )),
        };

        match result {
            Ok(val) => RpcResponse::ok(req.id.clone(), val, req.session_id.clone()),
            Err(err) => RpcResponse::err(req.id.clone(), err, req.session_id.clone()),
        }
    }

    // ------------------------------------------------------------------------
    // DOM Domain Handlers
    // ------------------------------------------------------------------------

    fn dom_get_document(
        &self,
        params: &JsonValue,
        dom: &DomTree,
    ) -> Result<JsonValue, RpcError> {
        let depth = params.get_i64("depth").unwrap_or(-1);
        let root_json = serialize_dom_node(dom, dom.root_id(), depth);
        Ok(JsonObjectBuilder::new().field("root", root_json).build())
    }

    fn dom_describe_node(
        &self,
        params: &JsonValue,
        dom: &DomTree,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        if dom.get_node(node_id).is_none() {
            return Err(RpcError::new(RPC_SERVER_ERROR, "node not found"));
        }
        let depth = params.get_i64("depth").unwrap_or(1);
        Ok(JsonObjectBuilder::new()
            .field("node", serialize_dom_node(dom, node_id, depth))
            .build())
    }

    fn dom_query_selector(
        &self,
        params: &JsonValue,
        dom: &DomTree,
    ) -> Result<JsonValue, RpcError> {
        let root = parse_node_id_param(params, "nodeId").unwrap_or_else(|_| dom.root_id());
        let selector = params
            .get_str("selector")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'selector'"))?;
        let matches = query_selector_all_dom(dom, root, selector)
            .map_err(|msg| RpcError::new(RPC_INVALID_PARAMS, msg))?;
        let node_id_val = matches
            .first()
            .map(|id| i64::from(node_id_to_cdp(*id)))
            .unwrap_or(0);
        Ok(JsonObjectBuilder::new()
            .field("nodeId", node_id_val)
            .build())
    }

    fn dom_query_selector_all(
        &self,
        params: &JsonValue,
        dom: &DomTree,
    ) -> Result<JsonValue, RpcError> {
        let root = parse_node_id_param(params, "nodeId").unwrap_or_else(|_| dom.root_id());
        let selector = params
            .get_str("selector")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'selector'"))?;
        let matches = query_selector_all_dom(dom, root, selector)
            .map_err(|msg| RpcError::new(RPC_INVALID_PARAMS, msg))?;
        let ids: Vec<JsonValue> = matches
            .into_iter()
            .map(|id| JsonValue::from(node_id_to_cdp(id)))
            .collect();
        Ok(JsonObjectBuilder::new()
            .field("nodeIds", JsonValue::Array(ids))
            .build())
    }

    fn dom_get_outer_html(
        &self,
        params: &JsonValue,
        dom: &DomTree,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        if dom.get_node(node_id).is_none() {
            return Err(RpcError::new(RPC_SERVER_ERROR, "node not found"));
        }
        let html = serialize_outer_html(dom, node_id);
        Ok(JsonObjectBuilder::new().field("outerHTML", html).build())
    }

    fn dom_set_attribute_value(
        &mut self,
        params: &JsonValue,
        dom: &mut DomTree,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        let name = params
            .get_str("name")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'name'"))?;
        let value = params
            .get_str("value")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'value'"))?;
        dom.set_attribute(node_id, name, value)
            .map_err(|e| RpcError::new(RPC_SERVER_ERROR, e.to_string()))?;
        if self.dom_enabled {
            self.push_event(RpcEvent::new(
                "DOM.attributeModified",
                JsonObjectBuilder::new()
                    .field("nodeId", node_id_to_cdp(node_id))
                    .field("name", name)
                    .field("value", value)
                    .build(),
            ));
        }
        Ok(JsonValue::empty_object())
    }

    fn dom_remove_attribute(
        &mut self,
        params: &JsonValue,
        dom: &mut DomTree,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        let name = params
            .get_str("name")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'name'"))?;
        dom.remove_attribute(node_id, name)
            .map_err(|e| RpcError::new(RPC_SERVER_ERROR, e.to_string()))?;
        if self.dom_enabled {
            self.push_event(RpcEvent::new(
                "DOM.attributeRemoved",
                JsonObjectBuilder::new()
                    .field("nodeId", node_id_to_cdp(node_id))
                    .field("name", name)
                    .build(),
            ));
        }
        Ok(JsonValue::empty_object())
    }

    fn dom_set_attributes_as_text(
        &mut self,
        params: &JsonValue,
        dom: &mut DomTree,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        let text = params
            .get_str("text")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'text'"))?;
        if let Some(old_name) = params.get_str("name")
            && !old_name.is_empty()
        {
            let _ = dom.remove_attribute(node_id, old_name);
        }
        for (k, v) in parse_html_attribute_list(text) {
            dom.set_attribute(node_id, &k, &v)
                .map_err(|e| RpcError::new(RPC_SERVER_ERROR, e.to_string()))?;
        }
        Ok(JsonValue::empty_object())
    }

    fn dom_set_node_value(
        &mut self,
        params: &JsonValue,
        dom: &mut DomTree,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        let value = params
            .get_str("value")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'value'"))?;
        let node = dom
            .get_node_mut(node_id)
            .ok_or_else(|| RpcError::new(RPC_SERVER_ERROR, "node not found"))?;
        match &mut node.data {
            NodeData::Text(t) | NodeData::Comment(t) => *t = value.to_string(),
            _ => {
                return Err(RpcError::new(
                    RPC_SERVER_ERROR,
                    "cannot set nodeValue on Document or Element node",
                ));
            }
        }
        if self.dom_enabled {
            self.push_event(RpcEvent::new(
                "DOM.characterDataModified",
                JsonObjectBuilder::new()
                    .field("nodeId", node_id_to_cdp(node_id))
                    .field("characterData", value)
                    .build(),
            ));
        }
        Ok(JsonValue::empty_object())
    }

    fn dom_remove_node(
        &mut self,
        params: &JsonValue,
        dom: &mut DomTree,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        let parent = dom
            .parent(node_id)
            .ok_or_else(|| RpcError::new(RPC_SERVER_ERROR, "cannot remove root or detached node"))?;
        dom.remove_child(parent, node_id)
            .map_err(|e| RpcError::new(RPC_SERVER_ERROR, e.to_string()))?;
        if self.dom_enabled {
            self.push_event(RpcEvent::new(
                "DOM.childNodeRemoved",
                JsonObjectBuilder::new()
                    .field("parentNodeId", node_id_to_cdp(parent))
                    .field("nodeId", node_id_to_cdp(node_id))
                    .build(),
            ));
        }
        Ok(JsonValue::empty_object())
    }

    fn dom_get_box_model(
        &self,
        params: &JsonValue,
        dom: &DomTree,
        styles: Option<&StyleTree>,
        layout: Option<&LayoutBox>,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        if dom.get_node(node_id).is_none() {
            return Err(RpcError::new(RPC_SERVER_ERROR, "node not found"));
        }

        let dims = layout
            .and_then(|root| find_layout_box_for_node(root, node_id))
            .map(|b| b.dimensions)
            .unwrap_or_else(|| fallback_dimensions_from_style(styles, node_id));

        Ok(JsonObjectBuilder::new()
            .field("model", dimensions_to_box_model_json(&dims))
            .build())
    }

    fn dom_highlight_node(
        &mut self,
        params: &JsonValue,
        dom: &DomTree,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        if dom.get_node(node_id).is_none() {
            return Err(RpcError::new(RPC_SERVER_ERROR, "node not found"));
        }
        let config = params
            .get("highlightConfig")
            .map(HighlightConfig::from_json)
            .unwrap_or_default();
        self.active_highlight = Some(ActiveHighlight { node_id, config });
        Ok(JsonValue::empty_object())
    }

    fn dom_get_node_for_location(
        &self,
        params: &JsonValue,
        layout: Option<&LayoutBox>,
    ) -> Result<JsonValue, RpcError> {
        let x = params
            .get_f64("x")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing numeric 'x'"))?
            as f32;
        let y = params
            .get_f64("y")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing numeric 'y'"))?
            as f32;
        let hit = layout.and_then(|root| hit_test_layout_box(root, x, y));
        let node_id_val = hit.map(node_id_to_cdp).unwrap_or(0);
        Ok(JsonObjectBuilder::new()
            .field("backendNodeId", node_id_val)
            .field("nodeId", node_id_val)
            .build())
    }

    // ------------------------------------------------------------------------
    // CSS Domain Handlers
    // ------------------------------------------------------------------------

    fn css_get_computed_style(
        &self,
        params: &JsonValue,
        dom: &DomTree,
        styles: Option<&StyleTree>,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        if dom.get_node(node_id).is_none() {
            return Err(RpcError::new(RPC_SERVER_ERROR, "node not found"));
        }
        let computed = styles.and_then(|st| st.get_style(node_id));
        let props = match computed {
            Some(cv) => computed_values_to_cdp_properties(cv),
            None => Vec::new(),
        };
        Ok(JsonObjectBuilder::new()
            .field("computedStyle", JsonValue::Array(props))
            .build())
    }

    fn css_get_matched_styles(
        &self,
        params: &JsonValue,
        dom: &DomTree,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        if dom.get_node(node_id).is_none() {
            return Err(RpcError::new(RPC_SERVER_ERROR, "node not found"));
        }

        // 1. Inline style attribute
        let inline_css = dom.get_attribute(node_id, "style").unwrap_or("");
        let inline_decls = parse_css_declarations(inline_css);
        let inline_style = JsonObjectBuilder::new()
            .field("styleSheetId", format!("inline:{}", node_id_to_cdp(node_id)))
            .field(
                "cssProperties",
                JsonValue::Array(
                    inline_decls
                        .iter()
                        .map(TrackedDeclaration::to_json)
                        .collect(),
                ),
            )
            .field("cssText", format_css_declarations(&inline_decls))
            .build();

        // 2. Matched stylesheet rules
        let mut matched_rules = Vec::new();
        for rule in &self.tracked_rules {
            if element_matches_selector_list(dom, node_id, &rule.selector_text) {
                matched_rules.push(rule.to_rule_match_json());
            }
        }

        // 3. Inherited styles from ancestor chain
        let mut inherited = Vec::new();
        let mut cur = dom.parent(node_id);
        let mut guard = 0usize;
        while let Some(anc) = cur {
            guard += 1;
            if guard > 256 {
                break;
            }
            if dom.node_type(anc) == Some(NodeType::Element) {
                let anc_inline = dom.get_attribute(anc, "style").unwrap_or("");
                let anc_decls = parse_css_declarations(anc_inline);
                let mut anc_matched = Vec::new();
                for rule in &self.tracked_rules {
                    if element_matches_selector_list(dom, anc, &rule.selector_text) {
                        anc_matched.push(rule.to_rule_match_json());
                    }
                }
                if !anc_decls.is_empty() || !anc_matched.is_empty() {
                    let anc_inline_obj = JsonObjectBuilder::new()
                        .field("styleSheetId", format!("inline:{}", node_id_to_cdp(anc)))
                        .field(
                            "cssProperties",
                            JsonValue::Array(
                                anc_decls.iter().map(TrackedDeclaration::to_json).collect(),
                            ),
                        )
                        .field("cssText", format_css_declarations(&anc_decls))
                        .build();
                    inherited.push(
                        JsonObjectBuilder::new()
                            .field("inlineStyle", anc_inline_obj)
                            .field("matchedCSSRules", JsonValue::Array(anc_matched))
                            .build(),
                    );
                }
            }
            cur = dom.parent(anc);
        }

        Ok(JsonObjectBuilder::new()
            .field("inlineStyle", inline_style)
            .field("matchedCSSRules", JsonValue::Array(matched_rules))
            .field("inherited", JsonValue::Array(inherited))
            .build())
    }

    fn css_set_style_texts(
        &mut self,
        params: &JsonValue,
        dom: &mut DomTree,
    ) -> Result<JsonValue, RpcError> {
        let edits = params
            .get_array("edits")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing array 'edits'"))?;

        let mut updated_styles = Vec::with_capacity(edits.len());
        for edit in edits {
            let sheet_id = edit
                .get_str("styleSheetId")
                .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "edit missing 'styleSheetId'"))?;
            let text = edit
                .get_str("text")
                .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "edit missing 'text'"))?;
            let decls = parse_css_declarations(text);
            let normalized = format_css_declarations(&decls);

            if let Some(raw_id) = sheet_id.strip_prefix("inline:") {
                let cdp_id: u32 = raw_id.parse().map_err(|_| {
                    RpcError::new(RPC_INVALID_PARAMS, "invalid inline styleSheetId")
                })?;
                let node_id = cdp_to_node_id(cdp_id)?;
                dom.set_attribute(node_id, "style", &normalized)
                    .map_err(|e| RpcError::new(RPC_SERVER_ERROR, e.to_string()))?;
            } else if let Some(rule) = self
                .tracked_rules
                .iter_mut()
                .find(|r| r.style_sheet_id == sheet_id)
            {
                rule.declarations = decls.clone();
            } else {
                return Err(RpcError::new(
                    RPC_SERVER_ERROR,
                    format!("unknown styleSheetId '{sheet_id}'"),
                ));
            }

            updated_styles.push(
                JsonObjectBuilder::new()
                    .field("styleSheetId", sheet_id)
                    .field(
                        "cssProperties",
                        JsonValue::Array(decls.iter().map(TrackedDeclaration::to_json).collect()),
                    )
                    .field("cssText", normalized)
                    .build(),
            );
        }

        Ok(JsonObjectBuilder::new()
            .field("styles", JsonValue::Array(updated_styles))
            .build())
    }

    fn css_get_background_colors(
        &self,
        params: &JsonValue,
        dom: &DomTree,
        styles: Option<&StyleTree>,
    ) -> Result<JsonValue, RpcError> {
        let node_id = parse_node_id_param(params, "nodeId")?;
        if dom.get_node(node_id).is_none() {
            return Err(RpcError::new(RPC_SERVER_ERROR, "node not found"));
        }

        let mut bg_colors = Vec::new();
        let mut effective_bg: Option<(u8, u8, u8)> = None;
        let mut fg_color: Option<(u8, u8, u8)> = None;
        let mut computed_font_size = String::new();
        let mut computed_font_weight = String::new();

        if let Some(st) = styles {
            if let Some(cv) = st.get_style(node_id) {
                fg_color = Some((cv.color.r, cv.color.g, cv.color.b));
                computed_font_size = format!("{}px", cv.font_size);
                computed_font_weight = cv.font_weight.to_string();
            }
            let mut cur = Some(node_id);
            let mut guard = 0usize;
            while let Some(id) = cur {
                guard += 1;
                if guard > 256 {
                    break;
                }
                if let Some(cv) = st.get_style(id)
                    && cv.background_color.a > 0
                {
                    let c = cv.background_color;
                    bg_colors.push(JsonValue::String(format_rgba(c.r, c.g, c.b, c.a)));
                    if effective_bg.is_none() {
                        effective_bg = Some((c.r, c.g, c.b));
                    }
                    if c.a == 255 {
                        break;
                    }
                }
                cur = dom.parent(id);
            }
        }

        if bg_colors.is_empty() {
            bg_colors.push(JsonValue::String("rgb(255, 255, 255)".to_string()));
            effective_bg = Some((255, 255, 255));
        }

        let contrast_ratio = match (fg_color, effective_bg) {
            (Some(fg), Some(bg)) => Some(wcag_contrast_ratio(fg, bg)),
            _ => None,
        };

        Ok(JsonObjectBuilder::new()
            .field("backgroundColors", JsonValue::Array(bg_colors))
            .field("computedFontSize", computed_font_size)
            .field("computedFontWeight", computed_font_weight)
            .opt_field("contrastRatio", contrast_ratio)
            .build())
    }

    // ------------------------------------------------------------------------
    // Runtime & Console Domain Handlers
    // ------------------------------------------------------------------------

    fn runtime_evaluate(
        &mut self,
        params: &JsonValue,
        dom: &DomTree,
    ) -> Result<JsonValue, RpcError> {
        let expression = params
            .get_str("expression")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'expression'"))?;

        let mut eval_res = if let Some(ref mut cb) = self.evaluator {
            cb(expression)
        } else {
            builtin_fallback_evaluate(expression, dom)
        };

        if !eval_res.properties.is_empty() {
            let oid = format!("nirvana-obj-{}", self.next_object_id);
            self.next_object_id += 1;
            eval_res.result.object_id = Some(oid.clone());
            self.object_store.insert(oid, eval_res.properties);
        }

        let mut out = JsonObjectBuilder::new().field("result", eval_res.result.to_json());
        if let Some(exc) = eval_res.exception {
            out.push_field(
                "exceptionDetails",
                JsonObjectBuilder::new()
                    .field("exceptionId", 1)
                    .field("text", exc.as_str())
                    .field("lineNumber", 0)
                    .field("columnNumber", 0)
                    .build(),
            );
        }
        Ok(out.build())
    }

    fn runtime_get_properties(&self, params: &JsonValue) -> Result<JsonValue, RpcError> {
        let object_id = params
            .get_str("objectId")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'objectId'"))?;
        let props = self
            .object_store
            .get(object_id)
            .ok_or_else(|| RpcError::new(RPC_SERVER_ERROR, "unknown objectId"))?;
        let arr: Vec<JsonValue> = props
            .iter()
            .map(|(name, val)| {
                JsonObjectBuilder::new()
                    .field("name", name.as_str())
                    .field("value", val.to_json())
                    .field("writable", true)
                    .field("configurable", true)
                    .field("enumerable", true)
                    .field("isOwn", true)
                    .build()
            })
            .collect();
        Ok(JsonObjectBuilder::new()
            .field("result", JsonValue::Array(arr))
            .build())
    }

    // ------------------------------------------------------------------------
    // Network Domain Handlers
    // ------------------------------------------------------------------------

    fn network_get_response_body(&self, params: &JsonValue) -> Result<JsonValue, RpcError> {
        let request_id = params
            .get_str("requestId")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'requestId'"))?;
        let entry = self
            .network
            .get(request_id)
            .ok_or_else(|| RpcError::new(RPC_SERVER_ERROR, "no resource with given requestId"))?;
        let bytes = entry
            .response_body
            .as_deref()
            .ok_or_else(|| RpcError::new(RPC_SERVER_ERROR, "response body not yet available"))?;
        match std::str::from_utf8(bytes) {
            Ok(text) => Ok(JsonObjectBuilder::new()
                .field("body", text)
                .field("base64Encoded", false)
                .build()),
            Err(_) => Ok(JsonObjectBuilder::new()
                .field("body", base64_encode(bytes))
                .field("base64Encoded", true)
                .build()),
        }
    }

    fn network_get_request_post_data(&self, params: &JsonValue) -> Result<JsonValue, RpcError> {
        let request_id = params
            .get_str("requestId")
            .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, "missing string 'requestId'"))?;
        let entry = self
            .network
            .get(request_id)
            .ok_or_else(|| RpcError::new(RPC_SERVER_ERROR, "no resource with given requestId"))?;
        let post_data = entry
            .post_data
            .as_deref()
            .ok_or_else(|| RpcError::new(RPC_SERVER_ERROR, "no post data for request"))?;
        Ok(JsonObjectBuilder::new()
            .field("postData", post_data)
            .build())
    }

    fn network_get_entries(&self) -> Result<JsonValue, RpcError> {
        let items: Vec<JsonValue> = self
            .network
            .entries()
            .iter()
            .map(|e| {
                JsonObjectBuilder::new()
                    .field("requestId", e.request_id.as_str())
                    .field("url", e.url.as_str())
                    .field("method", e.method.as_str())
                    .field("resourceType", e.resource_type.as_str())
                    .field("status", u32::from(e.status_code.unwrap_or(0)))
                    .field("mimeType", e.mime_type.as_str())
                    .field("encodedDataLength", e.encoded_data_length)
                    .field("durationMs", e.timing.total_ms())
                    .build()
            })
            .collect();
        Ok(JsonObjectBuilder::new()
            .field("entries", JsonValue::Array(items))
            .build())
    }
}

// ============================================================================
// DOM Serialization, HTML Serialization, Box Model & Selector Engine Helpers
// ============================================================================

/// Converts an arena [`NodeId`] to a 1-based CDP integer nodeId (0 is reserved for "none").
#[inline]
pub fn node_id_to_cdp(id: NodeId) -> u32 {
    id.raw().saturating_add(1)
}

/// Converts a 1-based CDP integer nodeId back into an arena [`NodeId`].
pub fn cdp_to_node_id(cdp_id: u32) -> Result<NodeId, RpcError> {
    if cdp_id == 0 {
        return Err(RpcError::new(RPC_INVALID_PARAMS, "nodeId must be >= 1"));
    }
    Ok(NodeId::from_raw(cdp_id - 1))
}

fn parse_node_id_param(params: &JsonValue, key: &str) -> Result<NodeId, RpcError> {
    let raw = params
        .get_u64(key)
        .ok_or_else(|| RpcError::new(RPC_INVALID_PARAMS, format!("missing integer '{key}'")))?;
    let cdp_id = u32::try_from(raw)
        .map_err(|_| RpcError::new(RPC_INVALID_PARAMS, format!("'{key}' out of u32 range")))?;
    cdp_to_node_id(cdp_id)
}

/// Serializes a DOM subtree starting at `id` to CDP `DOM.Node` JSON.
///
/// `depth < 0` serializes the entire subtree; `depth == 0` omits `children`.
pub fn serialize_dom_node(dom: &DomTree, id: NodeId, depth: i64) -> JsonValue {
    let Some(node) = dom.get_node(id) else {
        return JsonValue::Null;
    };
    let cdp_id = node_id_to_cdp(id);
    let children = dom.children(id);
    let mut b = JsonObjectBuilder::with_capacity(10)
        .field("nodeId", cdp_id)
        .field("backendNodeId", cdp_id);

    match &node.data {
        NodeData::Document => {
            b.push_field("nodeType", 9);
            b.push_field("nodeName", "#document");
            b.push_field("localName", "");
            b.push_field("nodeValue", "");
            b.push_field("childNodeCount", children.len());
        }
        NodeData::Element(el) => {
            b.push_field("nodeType", 1);
            b.push_field("nodeName", el.tag_name.to_ascii_uppercase());
            b.push_field("localName", el.tag_name.as_str());
            b.push_field("nodeValue", "");
            b.push_field("childNodeCount", children.len());
            let mut flat_attrs = Vec::with_capacity(el.attributes.len() * 2);
            for (k, v) in &el.attributes {
                flat_attrs.push(JsonValue::String(k.clone()));
                flat_attrs.push(JsonValue::String(v.clone()));
            }
            b.push_field("attributes", JsonValue::Array(flat_attrs));
        }
        NodeData::Text(text) => {
            b.push_field("nodeType", 3);
            b.push_field("nodeName", "#text");
            b.push_field("localName", "");
            b.push_field("nodeValue", text.as_str());
        }
        NodeData::Comment(comment) => {
            b.push_field("nodeType", 8);
            b.push_field("nodeName", "#comment");
            b.push_field("localName", "");
            b.push_field("nodeValue", comment.as_str());
        }
    }

    if !children.is_empty() && depth != 0 {
        let next_depth = if depth < 0 { -1 } else { depth - 1 };
        let kids: Vec<JsonValue> = children
            .into_iter()
            .map(|c| serialize_dom_node(dom, c, next_depth))
            .collect();
        b.push_field("children", JsonValue::Array(kids));
    }

    b.build()
}

/// Serializes a DOM node (and its descendants) as HTML markup (`DOM.getOuterHTML`).
pub fn serialize_outer_html(dom: &DomTree, id: NodeId) -> String {
    let mut out = String::new();
    write_outer_html(dom, id, &mut out);
    out
}

fn write_outer_html(dom: &DomTree, id: NodeId, out: &mut String) {
    let Some(node) = dom.get_node(id) else {
        return;
    };
    match &node.data {
        NodeData::Document => {
            for child in dom.children(id) {
                write_outer_html(dom, child, out);
            }
        }
        NodeData::Text(text) => {
            escape_html_text(text, out);
        }
        NodeData::Comment(comment) => {
            out.push_str("<!--");
            out.push_str(comment);
            out.push_str("-->");
        }
        NodeData::Element(el) => {
            out.push('<');
            out.push_str(&el.tag_name);
            for (k, v) in &el.attributes {
                out.push(' ');
                out.push_str(k);
                out.push_str("=\"");
                escape_html_attr(v, out);
                out.push('"');
            }
            out.push('>');
            if !is_void_html_tag(&el.tag_name) {
                for child in dom.children(id) {
                    write_outer_html(dom, child, out);
                }
                out.push_str("</");
                out.push_str(&el.tag_name);
                out.push('>');
            }
        }
    }
}

fn is_void_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn escape_html_text(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

fn escape_html_attr(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

fn parse_html_attribute_list(input: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = input[name_start..i].trim().to_string();
        if name.is_empty() {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                value = input[val_start..i].to_string();
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = input[val_start..i].to_string();
            }
        }
        attrs.push((name, value));
    }
    attrs
}

/// Finds the first [`LayoutBox`] associated with `node_id` in the layout tree.
pub fn find_layout_box_for_node(root: &LayoutBox, node_id: NodeId) -> Option<&LayoutBox> {
    match root.box_type {
        BoxType::BlockNode(id) | BoxType::InlineNode(id) if id == node_id => return Some(root),
        _ => {}
    }
    for child in &root.children {
        if let Some(found) = find_layout_box_for_node(child, node_id) {
            return Some(found);
        }
    }
    None
}

/// Hit-tests `(x, y)` against the layout tree, returning the deepest matching DOM [`NodeId`].
pub fn hit_test_layout_box(root: &LayoutBox, x: f32, y: f32) -> Option<NodeId> {
    // Check children in reverse paint order first (later siblings paint on top).
    for child in root.children.iter().rev() {
        if let Some(hit) = hit_test_layout_box(child, x, y) {
            return Some(hit);
        }
    }
    let bbox = root.dimensions.border_box();
    let in_x = x >= bbox.x() && x <= bbox.x() + bbox.width();
    let in_y = y >= bbox.y() && y <= bbox.y() + bbox.height();
    if in_x && in_y {
        match root.box_type {
            BoxType::BlockNode(id) | BoxType::InlineNode(id) => return Some(id),
            _ => {}
        }
    }
    None
}

fn fallback_dimensions_from_style(styles: Option<&StyleTree>, node_id: NodeId) -> Dimensions {
    let mut dims = Dimensions::default();
    if let Some(cv) = styles.and_then(|st| st.get_style(node_id)) {
        if let Length::Px(w) = cv.width {
            dims.content.size.width = w;
        }
        if let Length::Px(h) = cv.height {
            dims.content.size.height = h;
        }
        dims.padding = EdgeSizes::new(
            length_px(cv.padding_top),
            length_px(cv.padding_right),
            length_px(cv.padding_bottom),
            length_px(cv.padding_left),
        );
        dims.border = EdgeSizes::new(
            cv.border_top_width,
            cv.border_right_width,
            cv.border_bottom_width,
            cv.border_left_width,
        );
        dims.margin = EdgeSizes::new(
            length_px(cv.margin_top),
            length_px(cv.margin_right),
            length_px(cv.margin_bottom),
            length_px(cv.margin_left),
        );
    }
    dims
}

fn length_px(l: Length) -> f32 {
    match l {
        Length::Px(v) => v,
        _ => 0.0,
    }
}

fn rect_to_quad_json(x: f32, y: f32, w: f32, h: f32) -> JsonValue {
    JsonValue::Array(vec![
        JsonValue::from(x),
        JsonValue::from(y),
        JsonValue::from(x + w),
        JsonValue::from(y),
        JsonValue::from(x + w),
        JsonValue::from(y + h),
        JsonValue::from(x),
        JsonValue::from(y + h),
    ])
}

/// Converts [`Dimensions`] to CDP `DOM.BoxModel` JSON.
pub fn dimensions_to_box_model_json(dims: &Dimensions) -> JsonValue {
    let c = dims.content;
    let p = dims.padding_box();
    let b = dims.border_box();
    let m = dims.margin_box();

    JsonObjectBuilder::new()
        .field("content", rect_to_quad_json(c.x(), c.y(), c.width(), c.height()))
        .field("padding", rect_to_quad_json(p.x(), p.y(), p.width(), p.height()))
        .field("border", rect_to_quad_json(b.x(), b.y(), b.width(), b.height()))
        .field("margin", rect_to_quad_json(m.x(), m.y(), m.width(), m.height()))
        .field("width", b.width().round() as i64)
        .field("height", b.height().round() as i64)
        .build()
}

// ============================================================================
// ComputedValues -> CDP CSSComputedStyleProperty Serialization
// ============================================================================

fn computed_values_to_cdp_properties(cv: &ComputedValues) -> Vec<JsonValue> {
    let mut props: Vec<(&str, String)> = Vec::with_capacity(48);
    props.push(("display", format_display(cv.display).to_string()));
    props.push(("position", format_position(cv.position).to_string()));
    props.push(("color", format_rgba(cv.color.r, cv.color.g, cv.color.b, cv.color.a)));
    props.push((
        "background-color",
        format_rgba(
            cv.background_color.r,
            cv.background_color.g,
            cv.background_color.b,
            cv.background_color.a,
        ),
    ));
    props.push(("width", format_length(cv.width)));
    props.push(("height", format_length(cv.height)));
    props.push(("min-width", format_length(cv.min_width)));
    props.push(("max-width", format_length(cv.max_width)));
    props.push(("min-height", format_length(cv.min_height)));
    props.push(("max-height", format_length(cv.max_height)));
    props.push(("margin-top", format_length(cv.margin_top)));
    props.push(("margin-right", format_length(cv.margin_right)));
    props.push(("margin-bottom", format_length(cv.margin_bottom)));
    props.push(("margin-left", format_length(cv.margin_left)));
    props.push(("padding-top", format_length(cv.padding_top)));
    props.push(("padding-right", format_length(cv.padding_right)));
    props.push(("padding-bottom", format_length(cv.padding_bottom)));
    props.push(("padding-left", format_length(cv.padding_left)));
    props.push(("border-top-width", format!("{}px", cv.border_top_width)));
    props.push(("border-right-width", format!("{}px", cv.border_right_width)));
    props.push(("border-bottom-width", format!("{}px", cv.border_bottom_width)));
    props.push(("border-left-width", format!("{}px", cv.border_left_width)));
    props.push(("border-top-style", format_border_style(cv.border_styles[0]).to_string()));
    props.push(("border-right-style", format_border_style(cv.border_styles[1]).to_string()));
    props.push(("border-bottom-style", format_border_style(cv.border_styles[2]).to_string()));
    props.push(("border-left-style", format_border_style(cv.border_styles[3]).to_string()));
    props.push(("border-radius", format!("{}px", cv.border_radius)));
    props.push(("font-size", format!("{}px", cv.font_size)));
    props.push(("font-weight", cv.font_weight.to_string()));
    props.push((
        "font-style",
        if cv.font_style_italic { "italic" } else { "normal" }.to_string(),
    ));
    props.push((
        "font-family",
        if cv.font_family.is_empty() {
            "sans-serif".to_string()
        } else {
            cv.font_family.join(", ")
        },
    ));
    props.push((
        "line-height",
        if cv.line_height <= 0.0 {
            "normal".to_string()
        } else {
            format!("{}px", cv.line_height)
        },
    ));
    props.push(("letter-spacing", format!("{}px", cv.letter_spacing)));
    props.push(("word-spacing", format!("{}px", cv.word_spacing)));
    props.push(("text-align", format_text_align(cv.text_align).to_string()));
    props.push(("text-transform", format_text_transform(cv.text_transform).to_string()));
    props.push(("white-space", format_white_space(cv.white_space).to_string()));
    props.push(("opacity", format!("{}", cv.opacity)));
    props.push((
        "z-index",
        cv.z_index.map_or_else(|| "auto".to_string(), |z| z.to_string()),
    ));
    props.push((
        "visibility",
        if cv.visibility_hidden { "hidden" } else { "visible" }.to_string(),
    ));
    props.push((
        "box-sizing",
        if cv.box_sizing_border_box {
            "border-box"
        } else {
            "content-box"
        }
        .to_string(),
    ));
    props.push((
        "flex-direction",
        match (cv.flex_direction_column, cv.flex_reverse) {
            (false, false) => "row",
            (false, true) => "row-reverse",
            (true, false) => "column",
            (true, true) => "column-reverse",
        }
        .to_string(),
    ));
    props.push((
        "flex-wrap",
        if !cv.flex_wrap {
            "nowrap"
        } else if cv.flex_wrap_reverse {
            "wrap-reverse"
        } else {
            "wrap"
        }
        .to_string(),
    ));
    props.push(("flex-grow", format!("{}", cv.flex_grow)));
    props.push(("flex-shrink", format!("{}", cv.flex_shrink)));
    props.push(("flex-basis", format_length(cv.flex_basis)));
    props.push(("row-gap", format!("{}px", cv.row_gap)));
    props.push(("column-gap", format!("{}px", cv.column_gap)));
    props.push(("float", format_float(cv.float_mode).to_string()));
    props.push(("clear", format_clear(cv.clear).to_string()));
    props.push(("direction", format_direction(cv.direction).to_string()));
    props.push(("mix-blend-mode", format_blend(cv.mix_blend_mode).to_string()));
    props.push((
        "pointer-events",
        if cv.pointer_events_none { "none" } else { "auto" }.to_string(),
    ));

    props
        .into_iter()
        .map(|(name, value)| {
            JsonObjectBuilder::new()
                .field("name", name)
                .field("value", value)
                .build()
        })
        .collect()
}

fn format_display(d: Display) -> &'static str {
    match d {
        Display::Inline => "inline",
        Display::Block => "block",
        Display::InlineBlock => "inline-block",
        Display::Flex => "flex",
        Display::InlineFlex => "inline-flex",
        Display::Grid => "grid",
        Display::InlineGrid => "inline-grid",
        Display::Table => "table",
        Display::TableRowGroup => "table-row-group",
        Display::TableRow => "table-row",
        Display::TableCell => "table-cell",
        Display::ListItem => "list-item",
        Display::Contents => "contents",
        Display::None => "none",
    }
}

fn format_position(p: Position) -> &'static str {
    match p {
        Position::Static => "static",
        Position::Relative => "relative",
        Position::Absolute => "absolute",
        Position::Fixed => "fixed",
        Position::Sticky => "sticky",
    }
}

fn format_border_style(s: BorderStyle) -> &'static str {
    match s {
        BorderStyle::None => "none",
        BorderStyle::Hidden => "hidden",
        BorderStyle::Solid => "solid",
        BorderStyle::Dashed => "dashed",
        BorderStyle::Dotted => "dotted",
        BorderStyle::Double => "double",
        BorderStyle::Groove => "groove",
        BorderStyle::Ridge => "ridge",
        BorderStyle::Inset => "inset",
        BorderStyle::Outset => "outset",
    }
}

fn format_text_align(a: TextAlign) -> &'static str {
    match a {
        TextAlign::Left => "left",
        TextAlign::Center => "center",
        TextAlign::Right => "right",
    }
}

fn format_text_transform(t: TextTransform) -> &'static str {
    match t {
        TextTransform::None => "none",
        TextTransform::Uppercase => "uppercase",
        TextTransform::Lowercase => "lowercase",
        TextTransform::Capitalize => "capitalize",
    }
}

fn format_white_space(w: WhiteSpace) -> &'static str {
    match w {
        WhiteSpace::Normal => "normal",
        WhiteSpace::Nowrap => "nowrap",
        WhiteSpace::Pre => "pre",
        WhiteSpace::PreWrap => "pre-wrap",
        WhiteSpace::PreLine => "pre-line",
    }
}

fn format_float(f: FloatMode) -> &'static str {
    match f {
        FloatMode::None => "none",
        FloatMode::Left => "left",
        FloatMode::Right => "right",
    }
}

fn format_clear(c: ClearMode) -> &'static str {
    match c {
        ClearMode::None => "none",
        ClearMode::Left => "left",
        ClearMode::Right => "right",
        ClearMode::Both => "both",
    }
}

fn format_direction(d: Direction) -> &'static str {
    match d {
        Direction::Ltr => "ltr",
        Direction::Rtl => "rtl",
    }
}

fn format_blend(m: MixBlendMode) -> &'static str {
    match m {
        MixBlendMode::Normal => "normal",
        MixBlendMode::Multiply => "multiply",
        MixBlendMode::Screen => "screen",
        MixBlendMode::Overlay => "overlay",
        MixBlendMode::Darken => "darken",
        MixBlendMode::Lighten => "lighten",
        MixBlendMode::Difference => "difference",
        MixBlendMode::Exclusion => "exclusion",
        MixBlendMode::ColorDodge => "color-dodge",
        MixBlendMode::ColorBurn => "color-burn",
        MixBlendMode::HardLight => "hard-light",
        MixBlendMode::SoftLight => "soft-light",
        MixBlendMode::Hue => "hue",
        MixBlendMode::Saturation => "saturation",
        MixBlendMode::Color => "color",
        MixBlendMode::Luminosity => "luminosity",
        MixBlendMode::PlusLighter => "plus-lighter",
    }
}

fn format_length(l: Length) -> String {
    match l {
        Length::Auto => "auto".to_string(),
        Length::Px(px) => format!("{px}px"),
        Length::Percent(pct) => format!("{pct}%"),
        Length::Calc(c) => format!("calc({}px + {}%)", c.args[0].0, c.args[0].1),
    }
}

fn format_rgba(r: u8, g: u8, b: u8, a: u8) -> String {
    if a == 255 {
        format!("rgb({r}, {g}, {b})")
    } else {
        let alpha = (f64::from(a) / 255.0 * 1000.0).round() / 1000.0;
        format!("rgba({r}, {g}, {b}, {alpha})")
    }
}

/// Computes the WCAG 2.1 contrast ratio (`1.0..=21.0`) between two sRGB colors.
pub fn wcag_contrast_ratio(fg: (u8, u8, u8), bg: (u8, u8, u8)) -> f64 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    ((hi + 0.05) / (lo + 0.05) * 100.0).round() / 100.0
}

fn relative_luminance((r, g, b): (u8, u8, u8)) -> f64 {
    let chan = |v: u8| {
        let s = f64::from(v) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * chan(r) + 0.7152 * chan(g) + 0.0722 * chan(b)
}

// ============================================================================
// Built-in CSS Selector Engine (for DOM.querySelector / querySelectorAll / CSS)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum AttrMatchOp {
    Exists,
    Exact,
    Includes,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttrSelector {
    name: String,
    op: AttrMatchOp,
    value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PseudoSelector {
    FirstChild,
    LastChild,
    Empty,
    NthChild(usize),
    Not(Box<CompoundSelector>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CompoundSelector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<AttrSelector>,
    pseudos: Vec<PseudoSelector>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectorCombinator {
    Descendant,
    Child,
    AdjacentSibling,
    GeneralSibling,
}

#[derive(Debug, Clone)]
struct ComplexSelector {
    head: CompoundSelector,
    /// Pairs of `(combinator, next_compound)` from left to right.
    steps: Vec<(SelectorCombinator, CompoundSelector)>,
}

/// Evaluates a comma-separated CSS selector list against descendants of `root` in document order.
pub fn query_selector_all_dom(
    dom: &DomTree,
    root: NodeId,
    selector_list: &str,
) -> Result<Vec<NodeId>, String> {
    let parsed = parse_selector_list(selector_list)?;
    let mut results = Vec::new();
    let mut stack: Vec<NodeId> = dom.children(root).into_iter().rev().collect();
    while let Some(node_id) = stack.pop() {
        if dom.node_type(node_id) == Some(NodeType::Element)
            && parsed
                .iter()
                .any(|sel| matches_complex_selector(dom, node_id, sel))
        {
            results.push(node_id);
        }
        for child in dom.children(node_id).into_iter().rev() {
            stack.push(child);
        }
    }
    Ok(results)
}

/// Returns `true` if `node_id` matches any selector in a comma-separated CSS selector list.
pub fn element_matches_selector_list(dom: &DomTree, node_id: NodeId, selector_list: &str) -> bool {
    let Ok(parsed) = parse_selector_list(selector_list) else {
        return false;
    };
    parsed
        .iter()
        .any(|sel| matches_complex_selector(dom, node_id, sel))
}

fn parse_selector_list(input: &str) -> Result<Vec<ComplexSelector>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty CSS selector".to_string());
    }
    let mut selectors = Vec::new();
    for part in split_top_level(trimmed, ',') {
        let part = part.trim();
        if part.is_empty() {
            return Err("empty selector in comma-separated list".to_string());
        }
        selectors.push(parse_complex_selector(part)?);
    }
    Ok(selectors)
}

fn split_top_level(input: &str, delim: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut start = 0usize;
    for (idx, ch) in input.char_indices() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            c if c == delim && bracket_depth == 0 && paren_depth == 0 => {
                out.push(&input[start..idx]);
                start = idx + ch.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&input[start..]);
    out
}

fn parse_complex_selector(input: &str) -> Result<ComplexSelector, String> {
    let bytes = input.as_bytes();
    let mut i = 0usize;

    let skip_ws = |idx: &mut usize| {
        while *idx < bytes.len() && bytes[*idx].is_ascii_whitespace() {
            *idx += 1;
        }
    };

    skip_ws(&mut i);
    let head = parse_compound_at(input, &mut i)?;
    let mut steps = Vec::new();

    loop {
        let had_ws = i < bytes.len() && bytes[i].is_ascii_whitespace();
        skip_ws(&mut i);
        if i >= bytes.len() {
            break;
        }
        let combinator = match bytes[i] {
            b'>' => {
                i += 1;
                skip_ws(&mut i);
                SelectorCombinator::Child
            }
            b'+' => {
                i += 1;
                skip_ws(&mut i);
                SelectorCombinator::AdjacentSibling
            }
            b'~' => {
                i += 1;
                skip_ws(&mut i);
                SelectorCombinator::GeneralSibling
            }
            _ if had_ws => SelectorCombinator::Descendant,
            other => {
                return Err(format!(
                    "unexpected character '{}' in selector '{input}'",
                    other as char
                ));
            }
        };
        let next = parse_compound_at(input, &mut i)?;
        steps.push((combinator, next));
    }

    Ok(ComplexSelector { head, steps })
}

fn parse_compound_at(input: &str, i: &mut usize) -> Result<CompoundSelector, String> {
    let bytes = input.as_bytes();
    let mut compound = CompoundSelector::default();
    let mut matched_any = false;

    if *i < bytes.len() && bytes[*i] == b'*' {
        *i += 1;
        matched_any = true;
    } else if *i < bytes.len() && (bytes[*i].is_ascii_alphabetic() || bytes[*i] == b'_') {
        let ident = read_ident(input, i);
        compound.tag = Some(ident.to_ascii_lowercase());
        matched_any = true;
    }

    while *i < bytes.len() {
        match bytes[*i] {
            b'#' => {
                *i += 1;
                let id = read_ident(input, i);
                if id.is_empty() {
                    return Err("expected identifier after '#'".to_string());
                }
                compound.id = Some(id);
                matched_any = true;
            }
            b'.' => {
                *i += 1;
                let cls = read_ident(input, i);
                if cls.is_empty() {
                    return Err("expected identifier after '.'".to_string());
                }
                compound.classes.push(cls);
                matched_any = true;
            }
            b'[' => {
                *i += 1;
                let attr = parse_attr_selector(input, i)?;
                compound.attrs.push(attr);
                matched_any = true;
            }
            b':' => {
                *i += 1;
                if *i < bytes.len() && bytes[*i] == b':' {
                    *i += 1;
                }
                let pseudo = read_ident(input, i).to_ascii_lowercase();
                if *i < bytes.len() && bytes[*i] == b'(' {
                    *i += 1;
                    let arg_start = *i;
                    let mut depth = 1usize;
                    while *i < bytes.len() && depth > 0 {
                        if bytes[*i] == b'(' {
                            depth += 1;
                        } else if bytes[*i] == b')' {
                            depth -= 1;
                        }
                        if depth > 0 {
                            *i += 1;
                        }
                    }
                    let arg = input[arg_start..*i].trim();
                    if *i < bytes.len() && bytes[*i] == b')' {
                        *i += 1;
                    }
                    match pseudo.as_str() {
                        "nth-child" => {
                            if let Ok(n) = arg.parse::<usize>() {
                                compound.pseudos.push(PseudoSelector::NthChild(n));
                            }
                        }
                        "not" => {
                            let mut sub_idx = 0usize;
                            let inner = parse_compound_at(arg, &mut sub_idx)?;
                            compound.pseudos.push(PseudoSelector::Not(Box::new(inner)));
                        }
                        _ => {}
                    }
                } else {
                    match pseudo.as_str() {
                        "first-child" => compound.pseudos.push(PseudoSelector::FirstChild),
                        "last-child" => compound.pseudos.push(PseudoSelector::LastChild),
                        "empty" => compound.pseudos.push(PseudoSelector::Empty),
                        _ => {}
                    }
                }
                matched_any = true;
            }
            _ => break,
        }
    }

    if !matched_any {
        return Err(format!("expected compound selector at offset {}", *i));
    }
    Ok(compound)
}

fn read_ident(input: &str, i: &mut usize) -> String {
    let bytes = input.as_bytes();
    let start = *i;
    while *i < bytes.len()
        && (bytes[*i].is_ascii_alphanumeric() || bytes[*i] == b'-' || bytes[*i] == b'_')
    {
        *i += 1;
    }
    input[start..*i].to_string()
}

fn parse_attr_selector(input: &str, i: &mut usize) -> Result<AttrSelector, String> {
    let bytes = input.as_bytes();
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
    let name = read_ident(input, i).to_ascii_lowercase();
    if name.is_empty() {
        return Err("empty attribute selector name".to_string());
    }
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
    if *i < bytes.len() && bytes[*i] == b']' {
        *i += 1;
        return Ok(AttrSelector {
            name,
            op: AttrMatchOp::Exists,
            value: String::new(),
        });
    }
    let op = if input[*i..].starts_with("~=") {
        *i += 2;
        AttrMatchOp::Includes
    } else if input[*i..].starts_with("^=") {
        *i += 2;
        AttrMatchOp::Prefix
    } else if input[*i..].starts_with("$=") {
        *i += 2;
        AttrMatchOp::Suffix
    } else if input[*i..].starts_with("*=") {
        *i += 2;
        AttrMatchOp::Substring
    } else if input[*i..].starts_with('=') {
        *i += 1;
        AttrMatchOp::Exact
    } else {
        return Err("invalid attribute selector operator".to_string());
    };
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
    let value = if *i < bytes.len() && (bytes[*i] == b'"' || bytes[*i] == b'\'') {
        let quote = bytes[*i];
        *i += 1;
        let start = *i;
        while *i < bytes.len() && bytes[*i] != quote {
            *i += 1;
        }
        let val = input[start..*i].to_string();
        if *i < bytes.len() {
            *i += 1;
        }
        val
    } else {
        let start = *i;
        while *i < bytes.len() && bytes[*i] != b']' && !bytes[*i].is_ascii_whitespace() {
            *i += 1;
        }
        input[start..*i].to_string()
    };
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
    if *i >= bytes.len() || bytes[*i] != b']' {
        return Err("unclosed '[' in attribute selector".to_string());
    }
    *i += 1;
    Ok(AttrSelector { name, op, value })
}

fn matches_complex_selector(dom: &DomTree, node_id: NodeId, sel: &ComplexSelector) -> bool {
    // Match right-to-left starting from the subject (last compound).
    let mut chain: Vec<(&CompoundSelector, Option<SelectorCombinator>)> = Vec::new();
    chain.push((&sel.head, None));
    for (comb, comp) in &sel.steps {
        chain.push((comp, Some(*comb)));
    }
    matches_chain_at(dom, node_id, &chain, chain.len() - 1)
}

fn matches_chain_at(
    dom: &DomTree,
    node_id: NodeId,
    chain: &[(&CompoundSelector, Option<SelectorCombinator>)],
    idx: usize,
) -> bool {
    let (compound, comb_from_prev) = chain[idx];
    if !matches_compound_selector(dom, node_id, compound) {
        return false;
    }
    let Some(comb) = comb_from_prev else {
        return true;
    };
    let prev_idx = idx - 1;
    match comb {
        SelectorCombinator::Child => dom
            .parent(node_id)
            .is_some_and(|p| matches_chain_at(dom, p, chain, prev_idx)),
        SelectorCombinator::Descendant => {
            let mut cur = dom.parent(node_id);
            while let Some(anc) = cur {
                if matches_chain_at(dom, anc, chain, prev_idx) {
                    return true;
                }
                cur = dom.parent(anc);
            }
            false
        }
        SelectorCombinator::AdjacentSibling => prev_element_sibling(dom, node_id)
            .is_some_and(|sib| matches_chain_at(dom, sib, chain, prev_idx)),
        SelectorCombinator::GeneralSibling => {
            let mut cur = prev_element_sibling(dom, node_id);
            while let Some(sib) = cur {
                if matches_chain_at(dom, sib, chain, prev_idx) {
                    return true;
                }
                cur = prev_element_sibling(dom, sib);
            }
            false
        }
    }
}

fn prev_element_sibling(dom: &DomTree, node_id: NodeId) -> Option<NodeId> {
    let mut cur = dom.get_node(node_id)?.prev_sibling;
    while let Some(id) = cur {
        if dom.node_type(id) == Some(NodeType::Element) {
            return Some(id);
        }
        cur = dom.get_node(id)?.prev_sibling;
    }
    None
}

fn matches_compound_selector(dom: &DomTree, node_id: NodeId, comp: &CompoundSelector) -> bool {
    let Some(NodeData::Element(el)) = dom.get_node(node_id).map(|n| &n.data) else {
        return false;
    };
    if let Some(ref tag) = comp.tag
        && !el.tag_name.eq_ignore_ascii_case(tag)
    {
        return false;
    }
    if let Some(ref id) = comp.id
        && el.get_attribute("id") != Some(id.as_str())
    {
        return false;
    }
    if !comp.classes.is_empty() {
        let class_attr = el.get_attribute("class").unwrap_or("");
        for needed in &comp.classes {
            if !class_attr.split_whitespace().any(|c| c == needed) {
                return false;
            }
        }
    }
    for attr in &comp.attrs {
        let actual = el.get_attribute(&attr.name);
        let ok = match (actual, &attr.op) {
            (Some(_), AttrMatchOp::Exists) => true,
            (Some(v), AttrMatchOp::Exact) => v == attr.value,
            (Some(v), AttrMatchOp::Includes) => v.split_whitespace().any(|w| w == attr.value),
            (Some(v), AttrMatchOp::Prefix) => !attr.value.is_empty() && v.starts_with(&attr.value),
            (Some(v), AttrMatchOp::Suffix) => !attr.value.is_empty() && v.ends_with(&attr.value),
            (Some(v), AttrMatchOp::Substring) => !attr.value.is_empty() && v.contains(&attr.value),
            (None, _) => false,
        };
        if !ok {
            return false;
        }
    }
    for pseudo in &comp.pseudos {
        let ok = match pseudo {
            PseudoSelector::FirstChild => prev_element_sibling(dom, node_id).is_none(),
            PseudoSelector::LastChild => {
                let mut cur = dom.get_node(node_id).and_then(|n| n.next_sibling);
                let mut has_next_el = false;
                while let Some(id) = cur {
                    if dom.node_type(id) == Some(NodeType::Element) {
                        has_next_el = true;
                        break;
                    }
                    cur = dom.get_node(id).and_then(|n| n.next_sibling);
                }
                !has_next_el
            }
            PseudoSelector::Empty => dom.children(node_id).is_empty(),
            PseudoSelector::NthChild(target) => {
                let mut index = 1usize;
                let mut cur = prev_element_sibling(dom, node_id);
                while let Some(sib) = cur {
                    index += 1;
                    cur = prev_element_sibling(dom, sib);
                }
                index == *target
            }
            PseudoSelector::Not(inner) => !matches_compound_selector(dom, node_id, inner),
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Built-in lightweight evaluator used when no external JS engine callback is attached.
fn builtin_fallback_evaluate(expr: &str, dom: &DomTree) -> EvalResult {
    let trimmed = expr.trim();
    if trimmed == "undefined" {
        return EvalResult::ok(RemoteObject::undefined());
    }
    if trimmed == "null" {
        return EvalResult::ok(RemoteObject::null());
    }
    if trimmed == "true" {
        return EvalResult::ok(RemoteObject::boolean(true));
    }
    if trimmed == "false" {
        return EvalResult::ok(RemoteObject::boolean(false));
    }
    if let Ok(n) = trimmed.parse::<f64>() {
        return EvalResult::ok(RemoteObject::number(n));
    }
    if ((trimmed.starts_with('"') && trimmed.ends_with('"'))
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
        && trimmed.len() >= 2
    {
        return EvalResult::ok(RemoteObject::string(&trimmed[1..trimmed.len() - 1]));
    }
    if trimmed == "document.title" {
        let title = query_selector_all_dom(dom, dom.root_id(), "title")
            .ok()
            .and_then(|ids| ids.into_iter().next())
            .map(|id| {
                dom.children(id)
                    .into_iter()
                    .filter_map(|c| match dom.get_node(c).map(|n| &n.data) {
                        Some(NodeData::Text(t)) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect::<String>()
            })
            .unwrap_or_default();
        return EvalResult::ok(RemoteObject::string(title));
    }
    if trimmed == "document.nodeCount" {
        return EvalResult::ok(RemoteObject::number(dom.node_count() as f64));
    }
    if let Some(rest) = trimmed.strip_prefix("document.querySelectorAll(")
        && let Some(inner) = rest.strip_suffix(')')
    {
        let sel = inner.trim().trim_matches(|c| c == '"' || c == '\'');
        return match query_selector_all_dom(dom, dom.root_id(), sel) {
            Ok(ids) => {
                let arr: Vec<JsonValue> = ids
                    .into_iter()
                    .map(|id| JsonValue::from(node_id_to_cdp(id)))
                    .collect();
                EvalResult::ok(RemoteObject::from_json_value(JsonValue::Array(arr)))
            }
            Err(err) => EvalResult::exception(format!("SyntaxError: {err}")),
        };
    }

    EvalResult::exception(format!(
        "ReferenceError: no JS evaluator attached for expression '{trimmed}'"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dom() -> (DomTree, NodeId, NodeId, NodeId) {
        let mut dom = DomTree::new();
        let html = dom.create_element("html");
        let body = dom.create_element("body");
        let div = dom.create_element("div");
        dom.set_attribute(div, "id", "hero").unwrap();
        dom.set_attribute(div, "class", "card primary").unwrap();
        dom.set_attribute(div, "style", "color: red; padding: 8px").unwrap();
        let txt = dom.create_text("Hello Nirvana");
        dom.append_child(dom.root_id(), html).unwrap();
        dom.append_child(html, body).unwrap();
        dom.append_child(body, div).unwrap();
        dom.append_child(div, txt).unwrap();
        (dom, html, body, div)
    }

    #[test]
    fn dom_get_document_query_and_mutations() {
        let (mut dom, _, _, div) = sample_dom();
        let mut session = DevToolsSession::new();

        let resp_str = session.handle_json_message(
            r#"{"id":1,"method":"DOM.enable"}"#,
            &mut dom,
            None,
            None,
        );
        assert!(parse_json(&resp_str).unwrap().get("result").is_some());

        let q = session.handle_json_message(
            r#"{"id":2,"method":"DOM.querySelector","params":{"selector":"body > div#hero.card"}}"#,
            &mut dom,
            None,
            None,
        );
        let q_json = parse_json(&q).unwrap();
        assert_eq!(
            q_json.pointer("/result/nodeId").and_then(JsonValue::as_u64),
            Some(u64::from(node_id_to_cdp(div)))
        );

        let set_attr = format!(
            r#"{{"id":3,"method":"DOM.setAttributeValue","params":{{"nodeId":{},"name":"data-test","value":"ok"}}}}"#,
            node_id_to_cdp(div)
        );
        let _ = session.handle_json_message(&set_attr, &mut dom, None, None);
        assert_eq!(dom.get_attribute(div, "data-test"), Some("ok"));
        assert_eq!(session.drain_events().len(), 1);

        let outer = format!(
            r#"{{"id":4,"method":"DOM.getOuterHTML","params":{{"nodeId":{}}}}}"#,
            node_id_to_cdp(div)
        );
        let outer_json = parse_json(&session.handle_json_message(&outer, &mut dom, None, None)).unwrap();
        let html_str = outer_json.pointer("/result/outerHTML").and_then(JsonValue::as_str).unwrap();
        assert!(html_str.contains("data-test=\"ok\""));
        assert!(html_str.contains("Hello Nirvana"));
    }

    #[test]
    fn network_lifecycle_and_har_12_export() {
        let mut session = DevToolsSession::new();
        session.record_network_request(
            "req-1",
            "https://nirvana.dev/api/data?page=2",
            "GET",
            "Fetch",
            vec![("Accept".into(), "application/json".into())],
            None,
        );
        session.record_network_response(
            "req-1",
            200,
            "OK",
            "application/json",
            vec![("Content-Type".into(), "application/json".into())],
            ResourceTiming {
                blocked_ms: 1.0,
                dns_ms: 4.0,
                connect_ms: 10.0,
                ssl_ms: 6.0,
                send_ms: 1.0,
                wait_ms: 20.0,
                receive_ms: 5.0,
            },
        );
        session.record_network_finish("req-1", b"{\"ok\":true}".to_vec(), 11);

        let har = session.export_har();
        assert_eq!(har.pointer("/log/version").and_then(JsonValue::as_str), Some("1.2"));
        assert_eq!(
            har.pointer("/log/entries/0/response/status").and_then(JsonValue::as_u64),
            Some(200)
        );
        assert_eq!(
            har.pointer("/log/entries/0/request/queryString/0/name").and_then(JsonValue::as_str),
            Some("page")
        );
    }

    #[test]
    fn profiler_builds_call_tree_and_flamegraph() {
        let mut prof = CpuProfiler::new();
        prof.start(1000);
        let f_main = CallFrame::new("main", "app.js", 1, 1);
        let f_layout = CallFrame::new("layout", "engine.js", 42, 4);
        let f_paint = CallFrame::new("paint", "engine.js", 90, 4);

        prof.record_sample(&[f_main.clone(), f_layout.clone()], 500);
        prof.record_sample(&[f_main.clone(), f_layout], 700);
        prof.record_sample(&[f_main, f_paint], 300);

        let result = prof.stop().unwrap();
        assert_eq!(result.samples.len(), 3);
        let spans = result.to_flamegraph_spans();
        assert!(spans.iter().any(|s| s.label == "layout" && s.duration_us == 1200));
        assert!(spans.iter().any(|s| s.label == "main" && s.duration_us == 1500));
    }
}
