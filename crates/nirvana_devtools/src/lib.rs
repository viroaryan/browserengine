//! Nirvana DevTools Protocol, WebSocket Server, JSON Codec, and Inspector UI.
//!
//! Sovereign zero-dependency implementation (`#![forbid(unsafe_code)]`) covering:
//! - [`json`]: RFC 8259 JSON parser, DOM, JSON Pointer, RFC 7396 merge-patch, and NDJSON.
//! - [`ws_server`]: RFC 6455 WebSocket server, pure-Rust SHA-1 + Base64 handshake,
//!   HTTP discovery endpoints (`/json/version`, `/json/list`, `/json/protocol`),
//!   and loopback-only + DNS-rebinding security guards.
//! - [`domains`]: JSON-RPC 2.0 router and 6 DevTools domains (`DOM`, `CSS`, `Runtime`/`Console`,
//!   `Network` with HAR 1.2 export, `Performance`, and `Profiler`).
//! - [`inspector_ui`]: Built-in Android/Desktop `InspectorViewModel`, DOM tree flattener,
//!   box-model overlay geometry, console/network formatters, and self-contained HTML frontend.

#![forbid(unsafe_code)]

pub mod domains;
pub mod inspector_ui;
pub mod json;
pub mod ws_server;

pub use domains::{
    ActiveHighlight, CallFrame, ConsoleLevel, ConsoleMessage, ConsoleStore, CpuProfile,
    CpuProfiler, DevToolsSession, EvalResult, FlamegraphSpan, FrameTimeHistogram, HeapSummary,
    HighlightConfig, HighlightRgba, JsEvaluatorCallback, NetworkEntry, NetworkEntryStatus,
    NetworkStore, PerformanceMetrics, ProfileNode, RPC_INTERNAL_ERROR, RPC_INVALID_PARAMS,
    RPC_INVALID_REQUEST, RPC_METHOD_NOT_FOUND, RPC_PARSE_ERROR, RPC_SERVER_ERROR, RemoteObject,
    ResourceTiming, RpcError, RpcEvent, RpcRequest, RpcResponse, TrackedCssRule,
    TrackedDeclaration, cdp_to_node_id, dimensions_to_box_model_json,
    element_matches_selector_list, find_layout_box_for_node, format_css_declarations,
    hit_test_layout_box, node_id_to_cdp, parse_css_declarations, query_selector_all_dom,
    serialize_dom_node, serialize_outer_html, wcag_contrast_ratio,
};
pub use inspector_ui::{
    BoxModelOverlay, ConsoleFilterState, ConsoleLevelCounts, ConsoleLevelFilter, DomTreeFlattener,
    FilteredConsoleRow, FlattenedDomNode, InspectorHtmlOptions, InspectorTab, InspectorTheme,
    InspectorViewModel, NetworkFilterState, NetworkResourceFilter, NetworkSortColumn,
    NetworkWaterfallRow, NetworkWaterfallSummary, OverlayRect, OverlayRing, OverlayTooltip,
    PerformancePanelSnapshot, RulerLine, StylePropertyRow, WaterfallBar, compute_box_model_overlay,
    console_level_counts, escape_html, extract_matched_style_rows, extract_url_name_and_domain,
    filter_console_messages, format_byte_size, format_duration_ms, format_network_waterfall,
    generate_inspector_html,
};
pub use json::{
    DEFAULT_MAX_DEPTH, JsonArrayBuilder, JsonError, JsonErrorKind, JsonObjectBuilder, JsonValue,
    ParseOptions, SerializeOptions, json_merge_patch, parse_json, parse_json_bytes,
    parse_json_with_options, parse_ndjson, to_ndjson, write_escaped_string,
};
pub use ws_server::{
    Base64Error, DEFAULT_MAX_MESSAGE_SIZE, DevToolsServer, DevToolsServerConfig, DevToolsTarget,
    DispatchOutcome, HttpParseError, HttpRequest, HttpResponse, MAX_CONTROL_FRAME_PAYLOAD,
    MAX_HTTP_HEADER_BYTES, SecurityError, Sha1, WS_HANDSHAKE_GUID, WsCloseCode, WsConnection,
    WsFragmentAssembler, WsFrame, WsFrameError, WsMessage, WsOpcode, apply_mask, base64_decode,
    base64_encode, compute_websocket_accept, validate_host_header, validate_loopback_addr,
};
