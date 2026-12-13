//! Integration tests for `nirvana_devtools` covering:
//! - RFC 8259 JSON parser, pointer, merge-patch, NDJSON, and serializer
//! - RFC 6455 WebSocket handshake, frame codec, fragment assembler, and loopback/DNS-rebinding guards
//! - JSON-RPC 2.0 DOM, CSS, Runtime, Console, Network (HAR 1.2), Performance, and Profiler domains
//! - Built-in InspectorViewModel (DOM flattener, box-model overlay, console/network filters, HTML UI)

#![forbid(unsafe_code)]

use std::io::{Cursor, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::thread;

use nirvana_devtools::{
    CallFrame, ConsoleFilterState, ConsoleLevel, ConsoleLevelFilter, DevToolsServer,
    DevToolsServerConfig, DevToolsSession, DevToolsTarget, EvalResult, HighlightConfig,
    InspectorHtmlOptions, InspectorTab, InspectorTheme, InspectorViewModel, JsonErrorKind,
    JsonObjectBuilder, JsonValue, NetworkFilterState, NetworkResourceFilter, NetworkSortColumn,
    OverlayRect, OverlayRing, ParseOptions, RemoteObject, ResourceTiming, RpcRequest,
    SecurityError, SerializeOptions, Sha1, TrackedCssRule, TrackedDeclaration, WsCloseCode,
    WsFragmentAssembler, WsFrame, WsMessage, WsOpcode, base64_decode, base64_encode,
    compute_box_model_overlay, compute_websocket_accept, console_level_counts,
    filter_console_messages, format_byte_size, format_duration_ms, format_network_waterfall,
    generate_inspector_html, json_merge_patch, node_id_to_cdp, parse_json,
    parse_json_with_options, parse_ndjson, to_ndjson, validate_host_header, validate_loopback_addr,
};
use nirvana_dom::DomTree;
use nirvana_layout::{BoxType, EdgeSizes, LayoutBox};

// ============================================================================
// Helper: Build Sample DOM + Layout Tree
// ============================================================================

struct SamplePage {
    dom: DomTree,
    card_id: nirvana_dom::NodeId,
    title_id: nirvana_dom::NodeId,
    layout: LayoutBox,
}

fn build_sample_page() -> SamplePage {
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html_id = dom.create_element("html");
    let head_id = dom.create_element("head");
    let body_id = dom.create_element("body");
    let card_id = dom.create_element("div");
    dom.set_attribute(card_id, "id", "app")
        .expect("set id attr");
    dom.set_attribute(card_id, "class", "card primary")
        .expect("set class attr");

    let title_id = dom.create_element("h1");
    dom.set_attribute(title_id, "class", "heading")
        .expect("set class");
    let text_id = dom.create_text("Hello Nirvana");

    dom.append_child(root, html_id).expect("append html");
    dom.append_child(html_id, head_id).expect("append head");
    dom.append_child(html_id, body_id).expect("append body");
    dom.append_child(body_id, card_id).expect("append card");
    dom.append_child(card_id, title_id).expect("append title");
    dom.append_child(title_id, text_id).expect("append text");

    let mut title_box = LayoutBox::new(BoxType::BlockNode(title_id));
    title_box.dimensions.content.origin.x = 52.0;
    title_box.dimensions.content.origin.y = 60.0;
    title_box.dimensions.content.size.width = 200.0;
    title_box.dimensions.content.size.height = 32.0;

    let mut card_box = LayoutBox::new(BoxType::BlockNode(card_id));
    card_box.dimensions.content.origin.x = 40.0;
    card_box.dimensions.content.origin.y = 50.0;
    card_box.dimensions.content.size.width = 300.0;
    card_box.dimensions.content.size.height = 120.0;
    card_box.dimensions.padding = EdgeSizes::new(10.0, 12.0, 10.0, 12.0);
    card_box.dimensions.border = EdgeSizes::new(2.0, 2.0, 2.0, 2.0);
    card_box.dimensions.margin = EdgeSizes::new(8.0, 16.0, 8.0, 16.0);
    card_box.children = vec![title_box];

    let mut layout = LayoutBox::new(BoxType::BlockNode(body_id));
    layout.dimensions.content.size.width = 1024.0;
    layout.dimensions.content.size.height = 768.0;
    layout.children = vec![card_box];

    SamplePage {
        dom,
        card_id,
        title_id,
        layout,
    }
}

// ============================================================================
// 1. RFC 8259 JSON Parser & Serializer Tests
// ============================================================================

#[test]
fn json_rfc8259_roundtrip_and_surrogate_pairs() {
    let raw = r#"{
        "nullVal": null,
        "flag": true,
        "count": -42,
        "ratio": 3.25,
        "emoji": "\uD83D\uDE80",
        "escaped": "line1\n\t\"quoted\"\\slash\/",
        "arr": [1, false, "ok", {"nested": 99}]
    }"#;

    let parsed = parse_json(raw).expect("valid RFC 8259 JSON");
    assert_eq!(parsed.get("nullVal"), Some(&JsonValue::Null));
    assert_eq!(parsed.get_bool("flag"), Some(true));
    assert_eq!(parsed.get_i64("count"), Some(-42));
    assert_eq!(parsed.get_f64("ratio"), Some(3.25));
    assert_eq!(parsed.get_str("emoji"), Some("🚀"));
    assert_eq!(
        parsed.get_str("escaped"),
        Some("line1\n\t\"quoted\"\\slash/")
    );
    assert_eq!(
        parsed.pointer("/arr/3/nested"),
        Some(&JsonValue::Int(99))
    );

    let compact = parsed.to_json_string();
    let reparsed = parse_json(&compact).expect("compact roundtrip");
    assert_eq!(parsed, reparsed);

    let pretty = parsed.to_json_pretty();
    assert!(pretty.contains('\n'));
    let reparsed_pretty = parse_json(&pretty).expect("pretty roundtrip");
    assert_eq!(parsed, reparsed_pretty);

    let ascii_escaped = parsed.to_json_with_options(&SerializeOptions {
        escape_non_ascii: true,
        ..SerializeOptions::compact()
    });
    assert!(!ascii_escaped.contains('🚀'));
    assert_eq!(parse_json(&ascii_escaped).unwrap(), parsed);
}

#[test]
fn json_rfc8259_error_diagnostics_and_depth_limit() {
    let err_trailing = parse_json("123 456").unwrap_err();
    assert_eq!(err_trailing.kind, JsonErrorKind::TrailingCharacters);
    assert_eq!(err_trailing.line, 1);

    let err_leading_zero = parse_json("01").unwrap_err();
    assert_eq!(err_leading_zero.kind, JsonErrorKind::InvalidNumber);

    let err_lone_surrogate = parse_json("\"\\uD800\"").unwrap_err();
    assert_eq!(err_lone_surrogate.kind, JsonErrorKind::InvalidUnicodeEscape);

    let err_ctrl = parse_json("\"hello\nworld\"").unwrap_err();
    assert_eq!(err_ctrl.kind, JsonErrorKind::ControlCharacterInString);

    let deep = "[".repeat(10) + &"]".repeat(10);
    let err_depth = parse_json_with_options(
        &deep,
        ParseOptions {
            max_depth: 5,
            deduplicate_keys: true,
        },
    )
    .unwrap_err();
    assert_eq!(err_depth.kind, JsonErrorKind::MaxDepthExceeded);
}

#[test]
fn json_merge_patch_and_ndjson() {
    let mut doc = parse_json(r#"{"a":"b","c":{"d":"e","f":"g"}}"#).unwrap();
    let patch = parse_json(r#"{"a":"z","c":{"f":null,"h":123}}"#).unwrap();
    json_merge_patch(&mut doc, patch);

    assert_eq!(doc.get_str("a"), Some("z"));
    assert_eq!(doc.pointer("/c/d"), Some(&JsonValue::String("e".into())));
    assert_eq!(doc.pointer("/c/f"), None);
    assert_eq!(doc.pointer("/c/h"), Some(&JsonValue::Int(123)));

    let nd = to_ndjson(&[
        JsonObjectBuilder::new().field("id", 1).build(),
        JsonObjectBuilder::new().field("id", 2).build(),
    ]);
    let items = parse_ndjson(&nd).expect("ndjson roundtrip");
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].get_i64("id"), Some(2));
}

// ============================================================================
// 2. RFC 6455 WebSocket Handshake, Framing & Security Guards
// ============================================================================

#[test]
fn ws_sha1_base64_and_rfc6455_accept_key() {
    let mut hasher = Sha1::new();
    hasher.update(b"abc");
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");

    let encoded = base64_encode(b"NirvanaDevTools");
    assert_eq!(base64_decode(&encoded).unwrap(), b"NirvanaDevTools");

    // RFC 6455 §1.3 canonical test vector
    let accept = compute_websocket_accept("dGhlIHNhbXBsZSBub25jZQ==");
    assert_eq!(accept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
}

#[test]
fn ws_frame_encode_decode_masked_extended_and_fragmented() {
    // 1. Small masked client-to-server text frame
    let mask = [0x37, 0xfa, 0x21, 0x3d];
    let frame = WsFrame::text("{\"id\":1,\"method\":\"DOM.enable\"}").with_mask(mask);
    let wire = frame.encode();
    let mut cursor = Cursor::new(wire);
    let decoded = WsFrame::read_from(&mut cursor, true, 65536).expect("decode masked frame");
    assert!(decoded.fin);
    assert_eq!(decoded.opcode, WsOpcode::Text);
    assert_eq!(decoded.mask, Some(mask));
    assert_eq!(decoded.payload, frame.payload);

    // 2. 16-bit extended payload (>= 126 bytes)
    let big_text = "x".repeat(512);
    let big_frame = WsFrame::text(big_text.clone());
    let mut big_cursor = Cursor::new(big_frame.encode());
    let decoded_big =
        WsFrame::read_from(&mut big_cursor, false, 65536).expect("decode 16-bit extended");
    assert_eq!(decoded_big.payload, big_text.as_bytes());

    // 3. Control frames (Ping & Close)
    let close = WsFrame::close(WsCloseCode::Normal, "bye");
    let mut close_cursor = Cursor::new(close.encode());
    let decoded_close = WsFrame::read_from(&mut close_cursor, false, 1024).expect("decode close");
    assert_eq!(decoded_close.opcode, WsOpcode::Close);
    assert_eq!(&decoded_close.payload[..2], &1000u16.to_be_bytes());
    assert_eq!(&decoded_close.payload[2..], b"bye");

    // 4. Fragmented message reassembly
    let mut assembler = WsFragmentAssembler::new(4096);
    let f1 = WsFrame {
        fin: false,
        opcode: WsOpcode::Text,
        mask: None,
        payload: b"hello ".to_vec(),
    };
    let f2 = WsFrame {
        fin: true,
        opcode: WsOpcode::Continuation,
        mask: None,
        payload: b"world".to_vec(),
    };
    assert!(assembler.push_frame(f1).unwrap().is_none());
    let msg = assembler.push_frame(f2).unwrap().expect("completed message");
    assert_eq!(msg, WsMessage::Text("hello world".to_string()));
}

#[test]
fn ws_loopback_and_dns_rebinding_guards() {
    assert!(validate_loopback_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9222)).is_ok());
    assert!(validate_loopback_addr(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 9222)).is_ok());
    let unspec = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 9222);
    assert_eq!(
        validate_loopback_addr(unspec),
        Err(SecurityError::NonLoopbackBind(unspec))
    );
    let lan = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)), 9222);
    assert_eq!(
        validate_loopback_addr(lan),
        Err(SecurityError::NonLoopbackBind(lan))
    );

    assert!(validate_host_header("127.0.0.1:9222").is_ok());
    assert!(validate_host_header("localhost:9222").is_ok());
    assert!(validate_host_header("[::1]:9222").is_ok());
    assert_eq!(
        validate_host_header("evil-rebinding.example:9222"),
        Err(SecurityError::InvalidHostHeader(
            "evil-rebinding.example:9222".to_string()
        ))
    );

    // Non-loopback DevToolsServer::bind must fail with PermissionDenied
    let bad_cfg = DevToolsServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        ..DevToolsServerConfig::default()
    };
    let err = DevToolsServer::bind(bad_cfg).err().expect("must reject 0.0.0.0");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
fn ws_live_server_discovery_and_upgrade_roundtrip() {
    let server = DevToolsServer::bind(DevToolsServerConfig::loopback(0)).expect("bind loopback");
    server.set_targets(vec![DevToolsTarget::page(
        "tab-1",
        "Test Page",
        "https://example.test/",
    )]);
    let addr = server.local_addr();
    let host_port = server.host_port();

    // Test /json/list over real loopback TCP
    let handle = thread::spawn(move || {
        // 1. Handle HTTP /json/list
        server
            .accept_one(|_text| None)
            .expect("serve /json/list");
        // 2. Handle WebSocket upgrade + 1 echo message
        server
            .accept_one(|text| Some(format!("echo:{text}")))
            .expect("serve ws upgrade");
    });

    // Client 1: HTTP GET /json/list
    {
        let mut stream = TcpStream::connect(addr).expect("connect http");
        let req = format!(
            "GET /json/list HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.contains("tab-1"));
        assert!(resp.contains("Test Page"));
    }

    // Client 2: WebSocket upgrade + masked text frame
    {
        let mut stream = TcpStream::connect(addr).expect("connect ws");
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let req = format!(
            "GET /devtools/page/tab-1 HTTP/1.1\r\n\
             Host: {host_port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).unwrap();

        let mut buf = [0u8; 1024];
        let n = stream.read(&mut buf).unwrap();
        let header_str = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(header_str.contains("101 Switching Protocols"));
        assert!(header_str.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));

        // Send masked text frame and read server's unmasked reply
        let out_frame = WsFrame::text("ping-rpc").with_mask([1, 2, 3, 4]);
        stream.write_all(&out_frame.encode()).unwrap();

        let reply = WsFrame::read_from(&mut stream, false, 4096).expect("read ws reply");
        assert_eq!(reply.opcode, WsOpcode::Text);
        assert_eq!(reply.payload, b"echo:ping-rpc");

        let close = WsFrame::close(WsCloseCode::Normal, "done").with_mask([5, 6, 7, 8]);
        stream.write_all(&close.encode()).unwrap();
    }

    handle.join().unwrap();
}

// ============================================================================
// 3. JSON-RPC 2.0 Domain Handlers (DOM, CSS, Runtime, Console, Network, Perf, Profiler)
// ============================================================================

#[test]
fn domains_dom_and_css_dispatch() {
    let mut page = build_sample_page();
    let mut session = DevToolsSession::new();
    session.add_tracked_css_rule(TrackedCssRule {
        style_sheet_id: "sheet-1".to_string(),
        selector_text: "div#app".to_string(),
        origin: "regular".to_string(),
        declarations: vec![
            TrackedDeclaration {
                name: "color".to_string(),
                value: "#111111".to_string(),
                important: false,
                disabled: false,
            },
            TrackedDeclaration {
                name: "background-color".to_string(),
                value: "#ffffff".to_string(),
                important: false,
                disabled: false,
            },
        ],
    });

    let rpc = |id: i64, method: &str, params: JsonValue| RpcRequest {
        id: JsonValue::Int(id),
        method: method.to_string(),
        params,
        session_id: None,
    };

    // DOM.getDocument
    let resp = session.dispatch(
        &rpc(1, "DOM.getDocument", JsonValue::empty_object()),
        &mut page.dom,
        None,
        Some(&page.layout),
    );
    assert!(resp.error.is_none());
    let root_node_id = resp
        .result
        .as_ref()
        .unwrap()
        .pointer("/root/nodeId")
        .and_then(JsonValue::as_u64)
        .unwrap();
    assert_eq!(root_node_id, u64::from(node_id_to_cdp(page.dom.root_id())));

    // DOM.querySelectorAll
    let q_resp = session.dispatch(
        &rpc(
            2,
            "DOM.querySelectorAll",
            JsonObjectBuilder::new()
                .field("nodeId", node_id_to_cdp(page.dom.root_id()))
                .field("selector", "div#app.card")
                .build(),
        ),
        &mut page.dom,
        None,
        Some(&page.layout),
    );
    let node_ids = q_resp
        .result
        .unwrap()
        .get("nodeIds")
        .unwrap()
        .as_array()
        .unwrap()
        .to_vec();
    assert_eq!(node_ids, vec![JsonValue::from(node_id_to_cdp(page.card_id))]);

    // DOM.getOuterHTML + DOM.setAttributeValue
    let card_cdp = node_id_to_cdp(page.card_id);
    session.dispatch(
        &rpc(
            3,
            "DOM.setAttributeValue",
            JsonObjectBuilder::new()
                .field("nodeId", card_cdp)
                .field("name", "data-ready")
                .field("value", "true")
                .build(),
        ),
        &mut page.dom,
        None,
        Some(&page.layout),
    );
    let html_resp = session.dispatch(
        &rpc(
            4,
            "DOM.getOuterHTML",
            JsonObjectBuilder::new().field("nodeId", card_cdp).build(),
        ),
        &mut page.dom,
        None,
        Some(&page.layout),
    );
    let outer_html = html_resp
        .result
        .as_ref()
        .unwrap()
        .get_str("outerHTML")
        .unwrap();
    assert!(outer_html.contains("data-ready=\"true\""));
    assert!(outer_html.contains("Hello Nirvana"));

    // DOM.getBoxModel + DOM.highlightNode
    let bm_resp = session.dispatch(
        &rpc(
            5,
            "DOM.getBoxModel",
            JsonObjectBuilder::new().field("nodeId", card_cdp).build(),
        ),
        &mut page.dom,
        None,
        Some(&page.layout),
    );
    assert_eq!(
        bm_resp.result.unwrap().pointer("/model/width"),
        Some(&JsonValue::Int(328)) // 300 + 12*2 + 2*2
    );

    session.dispatch(
        &rpc(
            6,
            "DOM.highlightNode",
            JsonObjectBuilder::new().field("nodeId", card_cdp).build(),
        ),
        &mut page.dom,
        None,
        Some(&page.layout),
    );
    assert_eq!(
        session.active_highlight().map(|h| h.node_id),
        Some(page.card_id)
    );

    // CSS.getMatchedStylesForNode + CSS.setStyleTexts
    let css_resp = session.dispatch(
        &rpc(
            7,
            "CSS.getMatchedStylesForNode",
            JsonObjectBuilder::new().field("nodeId", card_cdp).build(),
        ),
        &mut page.dom,
        None,
        Some(&page.layout),
    );
    let matched = css_resp
        .result
        .unwrap()
        .get("matchedCSSRules")
        .unwrap()
        .as_array()
        .unwrap()
        .len();
    assert_eq!(matched, 1);

    let edit_resp = session.dispatch(
        &rpc(
            8,
            "CSS.setStyleTexts",
            JsonObjectBuilder::new()
                .field(
                    "edits",
                    JsonValue::Array(vec![
                        JsonObjectBuilder::new()
                            .field("styleSheetId", "sheet-1")
                            .field("text", "color: #222222; padding: 8px;")
                            .build(),
                    ]),
                )
                .build(),
        ),
        &mut page.dom,
        None,
        Some(&page.layout),
    );
    assert!(edit_resp.error.is_none());
    assert_eq!(session.tracked_css_rules()[0].declarations.len(), 2);
}

#[test]
fn domains_runtime_console_network_har_and_profiler() {
    let mut page = build_sample_page();
    let mut session = DevToolsSession::new();
    session.set_evaluator(|expr| {
        if expr == "1 + 2" {
            EvalResult::ok(RemoteObject::number(3.0))
        } else {
            EvalResult::exception("ReferenceError: unknown")
        }
    });

    let rpc = |id: i64, method: &str, params: JsonValue| RpcRequest {
        id: JsonValue::Int(id),
        method: method.to_string(),
        params,
        session_id: None,
    };

    // Runtime.enable + Runtime.evaluate
    session.dispatch(
        &rpc(1, "Runtime.enable", JsonValue::empty_object()),
        &mut page.dom,
        None,
        None,
    );
    let eval_ok = session.dispatch(
        &rpc(
            2,
            "Runtime.evaluate",
            JsonObjectBuilder::new().field("expression", "1 + 2").build(),
        ),
        &mut page.dom,
        None,
        None,
    );
    assert_eq!(
        eval_ok.result.unwrap().pointer("/result/value"),
        Some(&JsonValue::Int(3))
    );

    // Console logging & event queue
    session.log_console(
        ConsoleLevel::Warn,
        vec![RemoteObject::string("Deprecated API")],
        vec![CallFrame::new("init", "app.js", 12, 4)],
    );
    let events = session.drain_events();
    assert!(events.iter().any(|e| e.method == "Runtime.consoleAPICalled"));

    // Network + HAR 1.2 export
    session.network_mut().record_request(
        "req-1",
        "https://api.nirvana.dev/v1/data?format=json",
        "GET",
        "Fetch",
        vec![("Accept".into(), "application/json".into())],
        None,
        1000.0,
    );
    session.network_mut().record_response(
        "req-1",
        200,
        "OK",
        "application/json",
        vec![("Content-Type".into(), "application/json".into())],
        ResourceTiming {
            blocked_ms: 1.0,
            dns_ms: 2.0,
            connect_ms: 3.0,
            ssl_ms: 4.0,
            send_ms: 1.0,
            wait_ms: 15.0,
            receive_ms: 2.0,
        },
    );
    session
        .network_mut()
        .record_finish("req-1", br#"{"ok":true}"#.to_vec(), 11);

    let har_resp = session.dispatch(
        &rpc(3, "Network.exportHar", JsonValue::empty_object()),
        &mut page.dom,
        None,
        None,
    );
    let har_json = har_resp.result.expect("HAR 1.2 JSON object");
    assert_eq!(
        har_json.pointer("/log/version"),
        Some(&JsonValue::String("1.2".into()))
    );
    assert_eq!(
        har_json.pointer("/log/entries/0/response/status"),
        Some(&JsonValue::Int(200))
    );

    // Performance & CPU Profiler
    session
        .performance_mut()
        .frame_histogram
        .record_frame_ms(12.5);
    session
        .performance_mut()
        .frame_histogram
        .record_frame_ms(22.0);
    let perf_resp = session.dispatch(
        &rpc(4, "Performance.getMetrics", JsonValue::empty_object()),
        &mut page.dom,
        None,
        None,
    );
    assert!(perf_resp.result.unwrap().get("metrics").is_some());

    session.dispatch(
        &rpc(
            5,
            "Profiler.setSamplingInterval",
            JsonObjectBuilder::new().field("interval", 500).build(),
        ),
        &mut page.dom,
        None,
        None,
    );
    session.dispatch(
        &rpc(6, "Profiler.start", JsonValue::empty_object()),
        &mut page.dom,
        None,
        None,
    );
    session.profiler_mut().record_sample(
        &[
            CallFrame::new("main", "bundle.js", 1, 1),
            CallFrame::new("render", "bundle.js", 42, 8),
        ],
        500,
    );
    let prof_resp = session.dispatch(
        &rpc(7, "Profiler.stop", JsonValue::empty_object()),
        &mut page.dom,
        None,
        None,
    );
    let prof_res = prof_resp.result.unwrap();
    assert!(prof_res.get("profile").is_some());
    assert!(!prof_res.get("flamegraph").unwrap().as_array().unwrap().is_empty());
}

// ============================================================================
// 4. InspectorViewModel Tests
// ============================================================================

#[test]
fn inspector_vm_dom_flattener_and_search() {
    let page = build_sample_page();
    let mut vm = InspectorViewModel::new(1280.0, 800.0);

    // Initially nothing is expanded -> only root `#document` is visible
    let flat_collapsed = vm.snapshot_dom(&page.dom);
    assert_eq!(flat_collapsed.len(), 1);
    assert_eq!(flat_collapsed[0].tag_name, "#document");

    // Search for `#app` automatically selects & expands all ancestors
    let matches = vm.dom_tree.search(&page.dom, "#app");
    assert_eq!(matches, &[page.card_id]);
    assert_eq!(vm.dom_tree.selected_node(), Some(page.card_id));

    let flat_after_search = vm.snapshot_dom(&page.dom);
    assert!(flat_after_search.iter().any(|n| n.node_id == page.card_id && n.selected));

    let crumbs = vm.dom_tree.breadcrumb_path(&page.dom, page.title_id);
    let labels: Vec<&str> = crumbs.iter().map(|(_, s)| s.as_str()).collect();
    assert_eq!(labels, vec!["#document", "html", "body", "div#app", "h1"]);
}

#[test]
fn inspector_vm_box_model_overlay_and_svg() {
    let page = build_sample_page();
    let mut session = DevToolsSession::new();
    let mut vm = InspectorViewModel::new(800.0, 600.0);
    vm.dom_tree.select(&page.dom, page.card_id);

    let cfg = HighlightConfig {
        show_info: true,
        show_rulers: true,
        ..HighlightConfig::default()
    };
    let overlay = compute_box_model_overlay(
        &page.dom,
        Some(&page.layout),
        None,
        page.card_id,
        &cfg,
        800.0,
        600.0,
    )
    .expect("overlay geometry");

    assert_eq!(overlay.content_rect, OverlayRect::new(40.0, 50.0, 300.0, 120.0));
    assert_eq!(overlay.padding_rect, OverlayRect::new(28.0, 40.0, 324.0, 140.0));
    assert_eq!(overlay.border_rect, OverlayRect::new(26.0, 38.0, 328.0, 144.0));
    assert_eq!(overlay.margin_rect, OverlayRect::new(10.0, 30.0, 360.0, 160.0));
    assert_eq!(overlay.rulers.len(), 4);

    let tip = overlay.tooltip.as_ref().expect("tooltip");
    assert_eq!(tip.selector_label, "div#app.card.primary");
    assert_eq!(tip.dimensions_label, "328 × 144");
    assert!(tip.x >= 4.0 && tip.x + tip.width <= 800.0);

    let svg = overlay.to_svg_overlay(800.0, 600.0);
    assert!(svg.contains("<svg "));
    assert!(svg.contains("div#app.card.primary"));

    // Verify OverlayRing non-overlapping invariant
    let ring = OverlayRing::from_outer_inner(overlay.margin_rect, overlay.border_rect);
    assert_eq!(ring.non_empty_strips().len(), 4);

    // Verify InspectorViewModel::compute_active_overlay picks up selected node
    assert!(
        vm.compute_active_overlay(&session, &page.dom, Some(&page.layout), None)
            .is_some()
    );
    session.performance_mut().layout_count = 3;
    let snap = vm.to_json_snapshot(&session, &page.dom, Some(&page.layout), None);
    assert_eq!(snap.pointer("/performance/layoutCount"), Some(&JsonValue::Int(3)));
}

#[test]
fn inspector_vm_console_and_network_formatters_and_html() {
    let page = build_sample_page();
    let mut session = DevToolsSession::new();
    session.log_console(ConsoleLevel::Log, vec![RemoteObject::string("boot")], vec![]);
    session.log_console(ConsoleLevel::Error, vec![RemoteObject::string("boom")], vec![]);
    session.log_console(ConsoleLevel::Error, vec![RemoteObject::string("boom")], vec![]);

    let counts = console_level_counts(session.console());
    assert_eq!(counts.total, 3);
    assert_eq!(counts.errors, 2);

    let filter = ConsoleFilterState {
        levels: ConsoleLevelFilter::errors_only(),
        search_text: "BOOM".to_string(),
        case_sensitive: false,
        group_identical: true,
        show_timestamps: true,
    };
    let rows = filter_console_messages(session.console(), &filter);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].repeat_count, 2);
    assert_eq!(rows[0].badge, "ERR");

    session.network_mut().record_request(
        "r1",
        "https://cdn.nirvana.dev/assets/app.js",
        "GET",
        "Script",
        Vec::new(),
        None,
        100.0,
    );
    session.network_mut().record_response(
        "r1",
        200,
        "OK",
        "application/javascript",
        Vec::new(),
        ResourceTiming {
            wait_ms: 20.0,
            receive_ms: 5.0,
            ..ResourceTiming::default()
        },
    );
    session
        .network_mut()
        .record_finish("r1", b"console.log(1);".to_vec(), 2048);

    let net_filter = NetworkFilterState {
        resource_filter: NetworkResourceFilter::Script,
        search_text: String::new(),
        only_errors: false,
        hide_data_urls: true,
        sort_by: NetworkSortColumn::Waterfall,
        sort_asc: true,
    };
    let (net_rows, summary) = format_network_waterfall(session.network(), &net_filter);
    assert_eq!(net_rows.len(), 1);
    assert_eq!(net_rows[0].name, "app.js");
    assert_eq!(net_rows[0].domain, "cdn.nirvana.dev");
    assert_eq!(net_rows[0].size_formatted, format_byte_size(2048));
    assert_eq!(format_duration_ms(25.0), "25 ms");
    assert_eq!(summary.total_requests, 1);

    let vm = InspectorViewModel::new(1280.0, 800.0);
    let html = generate_inspector_html(
        &vm,
        Some(&session),
        Some(&page.dom),
        Some(&page.layout),
        None,
        &InspectorHtmlOptions {
            ws_url: "ws://127.0.0.1:9222/devtools/page/main".to_string(),
            title: "Nirvana <Inspector>".to_string(),
            theme: InspectorTheme::Dark,
            initial_tab: InspectorTab::Network,
            include_snapshot_data: true,
        },
    );
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("Nirvana &lt;Inspector&gt;"));
    assert!(html.contains("cdn.nirvana.dev"));
    assert!(html.contains("data-tab=\"network\""));
}
