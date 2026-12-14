//! Phase 5/10 Integration Tests for `web_platform_bridge` (`F-04`, `F-05`, `F-06`, `F-07`).

use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use nirvana_engine::web_platform_bridge::{
    BridgeError, CanvasElementId, ContextLossReason, MemoryPressureLevel, OriginKey,
    OriginStorageQuotaBridge, ServiceWorkerBridge, SwFetchOutcome, TabId, WasmRuntimeBridge,
    WasmTabBudget, WebGlCommand, WebGlContextAttributes, WebGlContextState, WebGlDrawBatch,
    WebGlSurfaceBridge, WebPlatformPolicy, WebPlatformRuntime, WorkerPoolBridge,
    extract_cloned_string,
};
use nirvana_storage::{CacheQueryOptions, CachedRequest, CachedResponse};
use nirvana_sw::RegisterOptions;
use nirvana_wasm::{ExternVal, FuncType, Imports, Val, ValType, wat2wasm};
use nirvana_webgl::gl;
use nirvana_workers::{SerializedRecord, WorkerEvent};

const ADD_WAT: &str = r#"
(module
  (func (export "add") (param i32 i32) (result i32)
    local.get 0
    local.get 1
    i32.add)
)
"#;

const HOST_IMPORT_WAT: &str = r#"
(module
  (import "env" "scale" (func $scale (param i32) (result i32)))
  (func (export "compute") (param i32) (result i32)
    local.get 0
    call $scale
    i32.const 1
    i32.add)
)
"#;

const MEMORY_WAT: &str = r#"
(module
  (memory (export "mem") 1 4)
  (func (export "load_i32") (param i32) (result i32)
    local.get 0
    i32.load)
)
"#;

const INFINITE_LOOP_WAT: &str = r#"
(module
  (func (export "spin")
    (loop $l
      br $l))
)
"#;

const SIMPLE_VERT_GLSL: &str = r#"
attribute vec2 a_pos;
void main() {
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

const SIMPLE_FRAG_GLSL: &str = r#"
precision mediump float;
uniform vec4 u_color;
void main() {
    gl_FragColor = u_color;
}
"#;

#[test]
fn test_wasm_validate_compile_cache_and_disassemble() {
    let mut bridge = WasmRuntimeBridge::default();
    let wasm_bytes = wat2wasm(ADD_WAT).expect("wat2wasm should succeed");

    assert!(bridge.validate(&wasm_bytes));
    assert!(!bridge.validate(&[0x00, 0x61, 0x73, 0x6d, 0xFF]));

    let id1 = bridge.compile_bytes(&wasm_bytes).expect("first compile");
    let id2 = bridge.compile_bytes(&wasm_bytes).expect("cache hit compile");
    assert_eq!(id1, id2);

    let desc = bridge.describe_module(id1).expect("descriptor");
    assert_eq!(desc.defined_func_count, 1);
    assert_eq!(desc.exports.len(), 1);
    assert_eq!(desc.exports[0].name, "add");

    let disasm = bridge.disassemble_module(id1).expect("disasm");
    assert!(disasm.contains("module"));

    let stats = bridge.stats();
    assert_eq!(stats.cached_modules, 1);
    assert_eq!(stats.cache_hits, 1);
    assert_eq!(stats.cache_misses, 1);
    assert!(stats.validations_passed >= 2);
    assert_eq!(stats.validations_failed, 1);
}

#[test]
fn test_wasm_execute_export_and_host_import() {
    let mut bridge = WasmRuntimeBridge::default();
    let tab = TabId(1);
    let mod_id = bridge.compile_wat(HOST_IMPORT_WAT).expect("compile host import wat");

    let host_ty = FuncType { params: vec![ValType::I32], results: vec![ValType::I32] };
    let host_addr = bridge.register_host_func(
        tab,
        host_ty,
        Rc::new(|_store, args| match args {
            [Val::I32(x)] => Ok(vec![Val::I32(x * 10)]),
            _ => Ok(vec![Val::I32(0)]),
        }),
    );

    let mut imports = Imports::new();
    imports.insert("env", "scale", ExternVal::Func(host_addr));

    let inst = bridge.instantiate(tab, mod_id, &imports).expect("instantiate");
    let outcome = bridge
        .call_export(tab, inst, "compute", &[Val::I32(4)])
        .expect("call compute(4)");
    assert_eq!(outcome.values, vec![Val::I32(41)]);
    assert!(outcome.fuel_consumed >= 1);

    let tab_stats = bridge.tab_stats(tab).expect("tab stats");
    assert_eq!(tab_stats.instance_count, 1);
    assert_eq!(tab_stats.invocations, 1);
    assert_eq!(tab_stats.traps, 0);
}

#[test]
fn test_wasm_linear_memory_read_write_and_grow_budget() {
    let mut bridge = WasmRuntimeBridge::default();
    let tab = TabId(2);
    bridge.set_tab_budget(
        tab,
        WasmTabBudget {
            max_memory_pages: 4,
            max_total_tab_pages: 2,
            ..WasmTabBudget::default()
        },
    );

    let mod_id = bridge.compile_wat(MEMORY_WAT).expect("compile memory wat");
    let inst = bridge.instantiate(tab, mod_id, &Imports::new()).expect("instantiate");

    let payload = 0x1234_5678i32.to_le_bytes();
    bridge.write_memory(tab, inst, "mem", 64, &payload).expect("write memory");
    let read_back = bridge.read_memory(tab, inst, "mem", 64, 4).expect("read memory");
    assert_eq!(read_back, payload);

    let loaded = bridge
        .call_export(tab, inst, "load_i32", &[Val::I32(64)])
        .expect("load_i32");
    assert_eq!(loaded.values, vec![Val::I32(0x1234_5678)]);

    // Growing by 1 page fits within max_total_tab_pages (1 + 1 == 2).
    let prev = bridge.grow_memory(tab, inst, "mem", 1).expect("grow 1 page");
    assert_eq!(prev, 1);

    // Growing by another page exceeds tab page cap (2 + 1 > 2).
    let err = bridge.grow_memory(tab, inst, "mem", 1).expect_err("should exceed tab budget");
    assert!(matches!(err, BridgeError::BudgetExceeded(_)));
}

#[test]
fn test_wasm_fuel_budget_exhaustion_and_trap_telemetry() {
    let mut bridge = WasmRuntimeBridge::default();
    let tab = TabId(3);
    bridge.set_tab_budget(
        tab,
        WasmTabBudget {
            fuel_per_invocation: 100,
            total_fuel_budget: 150,
            ..WasmTabBudget::default()
        },
    );

    let mod_id = bridge.compile_wat(INFINITE_LOOP_WAT).expect("compile loop");
    let inst = bridge.instantiate(tab, mod_id, &Imports::new()).expect("instantiate");

    let err = bridge
        .call_export(tab, inst, "spin", &[])
        .expect_err("infinite loop must exhaust fuel");
    assert!(matches!(err, BridgeError::BudgetExceeded(_)));

    let traps = bridge.drain_trap_events();
    assert_eq!(traps.len(), 1);
    assert_eq!(traps[0].export_name, "spin");

    let refilled = bridge.refill_tab_fuel(tab, 200);
    assert_eq!(refilled, 150); // capped at total_fuel_budget
}

#[test]
fn test_wasm_module_cache_lru_eviction() {
    let mut bridge = WasmRuntimeBridge::new(2, 1024 * 1024, WasmTabBudget::default());
    let m1 = bridge.compile_wat(ADD_WAT).expect("m1");
    let m2 = bridge.compile_wat(MEMORY_WAT).expect("m2");
    // Touch m1 so m2 becomes LRU.
    let m1_again = bridge.compile_wat(ADD_WAT).expect("m1 hit");
    assert_eq!(m1, m1_again);

    // Compiling m3 should evict m2 (the LRU entry).
    let m3 = bridge.compile_wat(INFINITE_LOOP_WAT).expect("m3");
    assert!(bridge.describe_module(m1).is_some());
    assert!(bridge.describe_module(m2).is_none());
    assert!(bridge.describe_module(m3).is_some());
    assert_eq!(bridge.stats().cache_evictions, 1);
}

#[test]
fn test_webgl_context_create_resize_and_capabilities() {
    let mut gl_bridge = WebGlSurfaceBridge::default();
    let tab = TabId(10);
    let canvas = CanvasElementId(100);

    gl_bridge
        .create_context(tab, canvas, 320, 240, WebGlContextAttributes::default())
        .expect("create context");
    assert_eq!(gl_bridge.surface_dimensions(canvas), Some((320, 240)));
    assert_eq!(gl_bridge.viewport_rect(canvas).expect("vp"), [0, 0, 320, 240]);

    gl_bridge.resize_surface(canvas, 640, 480).expect("resize");
    assert_eq!(gl_bridge.surface_dimensions(canvas), Some((640, 480)));
    assert_eq!(gl_bridge.viewport_rect(canvas).expect("vp"), [0, 0, 640, 480]);

    let caps = gl_bridge.query_capabilities(canvas).expect("caps");
    assert!(caps.vendor.contains("Nirvana"));
    assert!(caps.max_texture_size >= 2048);
    assert!(caps.max_vertex_attribs >= 8);
}

#[test]
fn test_webgl_shader_compile_link_and_triangle_readback() {
    let mut gl_bridge = WebGlSurfaceBridge::default();
    let tab = TabId(11);
    let canvas = CanvasElementId(101);
    let attrs = WebGlContextAttributes {
        preserve_drawing_buffer: true,
        ..WebGlContextAttributes::default()
    };
    gl_bridge.create_context(tab, canvas, 32, 32, attrs).expect("create");

    let linked = gl_bridge
        .compile_and_link_program(canvas, SIMPLE_VERT_GLSL, SIMPLE_FRAG_GLSL)
        .expect("compile & link");
    let pos_loc = gl_bridge
        .get_attrib_location(canvas, linked.program_id, "a_pos")
        .expect("attrib loc");
    assert!(pos_loc >= 0);
    let color_loc = gl_bridge
        .get_uniform_location(canvas, linked.program_id, "u_color")
        .expect("uniform loc")
        .expect("u_color exists");

    // Full-screen triangle covering the entire [-1, 1] clip space.
    let verts: [f32; 6] = [-1.0, -1.0, 3.0, -1.0, -1.0, 3.0];
    let mut vbo_bytes = Vec::with_capacity(verts.len() * 4);
    for f in verts {
        vbo_bytes.extend_from_slice(&f.to_le_bytes());
    }

    let vbo = gl_bridge.create_buffer(canvas).expect("vbo");
    let mut batch = WebGlDrawBatch::with_label("red-triangle");
    batch.push(WebGlCommand::ClearColor { r: 0.0, g: 0.0, b: 0.0, a: 1.0 });
    batch.push(WebGlCommand::Clear(gl::COLOR_BUFFER_BIT));
    batch.push(WebGlCommand::UseProgram(Some(linked.program_id)));
    batch.push(WebGlCommand::Uniform4f { location: color_loc, x: 1.0, y: 0.0, z: 0.0, w: 1.0 });
    batch.push(WebGlCommand::BindBuffer { target: gl::ARRAY_BUFFER, buffer: Some(vbo) });
    batch.push(WebGlCommand::BufferData { target: gl::ARRAY_BUFFER, data: vbo_bytes });
    batch.push(WebGlCommand::EnableVertexAttribArray(pos_loc as u32));
    batch.push(WebGlCommand::VertexAttribPointer {
        index: pos_loc as u32,
        size: 2,
        data_type: gl::FLOAT,
        normalized: false,
        stride: 0,
        offset: 0,
    });
    batch.push(WebGlCommand::DrawArrays { mode: gl::TRIANGLES, first: 0, count: 3 });

    let report = gl_bridge.dispatch_batch(canvas, &batch).expect("dispatch");
    assert_eq!(report.first_gl_error, gl::NO_ERROR);
    assert_eq!(report.draw_calls, 1);
    assert_eq!(report.vertices_submitted, 3);

    let frame = gl_bridge.readback_compositor_frame(canvas).expect("readback");
    assert_eq!(frame.width, 32);
    assert_eq!(frame.height, 32);
    assert_eq!(frame.pixels_rgba8.len(), 32 * 32 * 4);
    // Center pixel (16, 16) should be bright red (255, 0, 0, 255).
    let idx = (16 * 32 + 16) * 4;
    assert_eq!(&frame.pixels_rgba8[idx..idx + 4], &[255, 0, 0, 255]);
}

#[test]
fn test_webgl_invalid_glsl_rejected_by_validator() {
    let mut gl_bridge = WebGlSurfaceBridge::default();
    let canvas = CanvasElementId(102);
    gl_bridge
        .create_context(TabId(12), canvas, 64, 64, WebGlContextAttributes::default())
        .expect("create");

    // Missing mandatory `precision mediump float;` in fragment shader.
    let bad_frag = "uniform vec4 u_color; void main() { gl_FragColor = u_color; }";
    let err = gl_bridge
        .compile_and_link_program(canvas, SIMPLE_VERT_GLSL, bad_frag)
        .expect_err("invalid fragment shader must fail validation");
    assert!(matches!(err, BridgeError::WebGl(_)));
}

#[test]
fn test_webgl_context_lost_and_restored_lifecycle() {
    let mut gl_bridge = WebGlSurfaceBridge::default();
    let tab = TabId(13);
    let canvas = CanvasElementId(103);
    gl_bridge
        .create_context(tab, canvas, 64, 64, WebGlContextAttributes::default())
        .expect("create");

    gl_bridge
        .lose_context(canvas, ContextLossReason::Explicit)
        .expect("lose");
    assert!(matches!(
        gl_bridge.context_state(canvas),
        Some(WebGlContextState::Lost { reason: ContextLossReason::Explicit, .. })
    ));

    let err = gl_bridge
        .dispatch_command(canvas, &WebGlCommand::Clear(gl::COLOR_BUFFER_BIT))
        .expect_err("lost context must reject commands");
    assert!(matches!(err, BridgeError::ContextLost { .. }));

    gl_bridge.restore_context(canvas).expect("restore");
    assert_eq!(gl_bridge.context_state(canvas), Some(WebGlContextState::Active));
    let gl_err = gl_bridge
        .dispatch_command(canvas, &WebGlCommand::Clear(gl::COLOR_BUFFER_BIT))
        .expect("restored context accepts commands");
    assert_eq!(gl_err, gl::NO_ERROR);

    let events = gl_bridge.drain_lifecycle_events();
    assert_eq!(events.len(), 3); // Created, Lost, Restored
}

#[test]
fn test_webgl_per_tab_context_cap_evicts_lru() {
    let mut gl_bridge = WebGlSurfaceBridge::new(2, 8, 2048, 1024, 64 * 1024 * 1024);
    let tab = TabId(14);
    let c1 = CanvasElementId(1);
    let c2 = CanvasElementId(2);
    let c3 = CanvasElementId(3);

    gl_bridge.create_context(tab, c1, 32, 32, WebGlContextAttributes::default()).unwrap();
    gl_bridge.create_context(tab, c2, 32, 32, WebGlContextAttributes::default()).unwrap();
    // Touch c1 so c2 is LRU.
    gl_bridge.dispatch_command(c1, &WebGlCommand::Clear(gl::COLOR_BUFFER_BIT)).unwrap();
    // Creating c3 should lose c2 due to ResourcePressure.
    gl_bridge.create_context(tab, c3, 32, 32, WebGlContextAttributes::default()).unwrap();

    assert_eq!(gl_bridge.context_state(c1), Some(WebGlContextState::Active));
    assert!(matches!(
        gl_bridge.context_state(c2),
        Some(WebGlContextState::Lost { reason: ContextLossReason::ResourcePressure, .. })
    ));
    assert_eq!(gl_bridge.context_state(c3), Some(WebGlContextState::Active));
}

#[test]
fn test_worker_dedicated_spawn_post_message_and_reply() {
    let mut pool = WorkerPoolBridge::default();
    let tab = TabId(20);
    let script = r#"
        self.onmessage = function(e) {
            self.postMessage("pong:" + e.data);
        };
    "#;

    let wid = pool
        .spawn_dedicated_worker(
            tab,
            "https://app.example/index.html",
            "/worker.js",
            "echo",
            Some(script.to_string()),
        )
        .expect("spawn dedicated worker");

    pool.post_string_to_dedicated(tab, wid, "hello")
        .expect("postMessage");

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut reply = None;
    while Instant::now() < deadline {
        for ev in pool.drain_tab_events(tab) {
            if let WorkerEvent::Message { worker_id, data } = ev
                && worker_id == wid
            {
                reply = extract_cloned_string(&data).map(ToString::to_string);
                break;
            }
        }
        if reply.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(reply.as_deref(), Some("pong:hello"));

    let report = pool.terminate_tab_workers(tab);
    assert_eq!(report.dedicated_terminated, 1);
    assert_eq!(pool.stats().live_dedicated_workers, 0);
}

#[test]
fn test_worker_same_origin_policy_and_tab_cap() {
    let mut pool = WorkerPoolBridge::new(1, 8, 1024 * 1024, true, false);
    let tab = TabId(21);

    // Cross-origin worker script must be rejected.
    let cross = pool.spawn_dedicated_worker(
        tab,
        "https://a.example/page.html",
        "https://evil.example/w.js",
        "bad",
        Some("".into()),
    );
    assert!(matches!(cross, Err(BridgeError::CrossOriginDenied(_))));

    // data: worker script denied by default policy.
    let data_err = pool.spawn_dedicated_worker(
        tab,
        "https://a.example/page.html",
        "data:application/javascript,postMessage(1)",
        "data-w",
        Some("".into()),
    );
    assert!(matches!(data_err, Err(BridgeError::CrossOriginDenied(_))));

    // First same-origin worker succeeds; second exceeds per-tab cap (1).
    let _w1 = pool
        .spawn_dedicated_worker(
            tab,
            "https://a.example/page.html",
            "/w1.js",
            "w1",
            Some("var x = 1;".into()),
        )
        .expect("first worker");
    let cap_err = pool.spawn_dedicated_worker(
        tab,
        "https://a.example/page.html",
        "/w2.js",
        "w2",
        Some("var x = 2;".into()),
    );
    assert!(matches!(cap_err, Err(BridgeError::LimitExceeded(_))));
    pool.shutdown_all();
}

#[test]
fn test_worker_shared_worker_deduplication_and_tab_cleanup() {
    let mut pool = WorkerPoolBridge::default();
    let script = r#"
        self.onconnect = function(e) {
            var port = e.ports[0];
            port.onmessage = function(ev) {
                port.postMessage("shared:" + ev.data);
            };
        };
    "#;

    let c1 = pool
        .connect_shared_worker(
            TabId(30),
            "https://shared.example/a",
            "/shared.js",
            "hub",
            Some(script.into()),
        )
        .expect("connect tab 30");
    let c2 = pool
        .connect_shared_worker(
            TabId(31),
            "https://shared.example/b",
            "/shared.js",
            "hub",
            Some(script.into()),
        )
        .expect("connect tab 31");
    // Same (origin, url, name) => deduplicated to the exact same SharedWorkerId.
    assert_eq!(c1.worker_id, c2.worker_id);
    assert_ne!(c1.client_port, c2.client_port);

    pool.post_to_shared_port(TabId(30), c1.client_port, SerializedRecord::from_string("ping"))
        .expect("post to shared port");

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut received = None;
    while Instant::now() < deadline {
        let msgs = pool.drain_shared_port(TabId(30), c1.client_port).unwrap();
        if let Some(first) = msgs.first() {
            received = extract_cloned_string(first).map(ToString::to_string);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(received.as_deref(), Some("shared:ping"));

    let rep = pool.terminate_tab_workers(TabId(30));
    assert_eq!(rep.shared_ports_closed, 1);
    pool.shutdown_all();
}

#[test]
fn test_sw_register_scope_match_and_fetch_interception() {
    let storage = OriginStorageQuotaBridge::default();
    let mut sw = ServiceWorkerBridge::in_memory(storage.storage_hub().clone(), true);
    let tab = TabId(40);
    sw.register_tab_client(tab, "https://pwa.example/app/index.html")
        .expect("register client");

    let sw_script = r#"
        self.addEventListener("install", function(e) { self.skipWaiting(); });
        self.addEventListener("activate", function(e) { e.waitUntil(self.clients.claim()); });
        self.addEventListener("fetch", function(e) {
            if (e.request.url.indexOf("/app/data.json") !== -1) {
                e.respondWith(new Response('{"offline":true}', {
                    status: 200,
                    headers: { "Content-Type": "application/json" }
                }));
            }
        });
    "#;

    let reg = sw
        .register_worker(
            "https://pwa.example/app/index.html",
            "/app/sw.js",
            RegisterOptions {
                inline_source: Some(sw_script.into()),
                ..RegisterOptions::default()
            },
        )
        .expect("register SW");
    assert_eq!(reg.scope, "https://pwa.example/app/");
    assert!(sw.controller_for_tab(tab, "https://pwa.example/app/index.html").is_some());

    let outcome = sw.intercept_fetch(tab, &CachedRequest::get("https://pwa.example/app/data.json"));
    match outcome {
        SwFetchOutcome::SwHandled { scope, response } => {
            assert_eq!(scope, "https://pwa.example/app/");
            assert_eq!(response.status, 200);
            assert_eq!(String::from_utf8_lossy(&response.body), r#"{"offline":true}"#);
        }
        other => panic!("expected SwHandled, got {other:?}"),
    }

    // URL outside SW scope passes through to network.
    let outside = sw.intercept_fetch(tab, &CachedRequest::get("https://pwa.example/other.txt"));
    assert_eq!(outside, SwFetchOutcome::NetworkPassthrough);
}

#[test]
fn test_sw_offline_cache_fallback_and_insecure_origin_rejection() {
    let mut storage = OriginStorageQuotaBridge::default();
    let mut sw = ServiceWorkerBridge::in_memory(storage.storage_hub().clone(), true);
    let tab = TabId(41);

    // Non-HTTPS non-localhost origin must be rejected.
    let insecure = sw.register_worker(
        "http://insecure.example/index.html",
        "/sw.js",
        RegisterOptions { inline_source: Some("".into()), ..RegisterOptions::default() },
    );
    assert!(matches!(insecure, Err(BridgeError::CrossOriginDenied(_))));

    // Pre-populate CacheStorage for https://offline.example.
    let req = CachedRequest::get("https://offline.example/page.html");
    let resp = CachedResponse::new(
        200,
        vec![("Content-Type".into(), "text/html".into())],
        b"<h1>Cached Offline</h1>".to_vec(),
    );
    storage
        .put_cache_entry("https://offline.example", "v1", req.clone(), resp)
        .expect("put cache");

    sw.set_offline_mode(true);
    match sw.intercept_fetch(tab, &req) {
        SwFetchOutcome::OfflineCacheFallback { origin, response } => {
            assert_eq!(origin, "https://offline.example");
            assert_eq!(response.body, b"<h1>Cached Offline</h1>");
        }
        other => panic!("expected OfflineCacheFallback, got {other:?}"),
    }

    // Uncached URL in offline mode returns OfflineUnavailable.
    let miss = sw.intercept_fetch(tab, &CachedRequest::get("https://offline.example/missing.html"));
    assert!(matches!(miss, SwFetchOutcome::OfflineUnavailable { .. }));
}

#[test]
fn test_storage_origin_quota_persist_and_lru_eviction() {
    // Origin quota 64 KiB, global quota 96 KiB, trigger 80%, target 50%.
    let mut storage = OriginStorageQuotaBridge::in_memory(64 * 1024, 96 * 1024, 80, 50);

    // Origin A: persisted (protected from LRU eviction).
    assert!(storage.request_persist("https://persisted.example"));
    assert!(storage.is_persisted("https://persisted.example"));
    storage.record_local_storage_bytes("https://persisted.example", 20 * 1024);

    // Origin B: best-effort oldest.
    let b_resp = CachedResponse::new(200, Vec::new(), vec![b'B'; 40 * 1024]);
    storage
        .put_cache_entry(
            "https://old.example",
            "assets",
            CachedRequest::get("https://old.example/big.bin"),
            b_resp,
        )
        .expect("put B");

    // Origin C: best-effort newer; writing 30 KiB triggers global eviction of Origin B,
    // while keeping persisted Origin A intact.
    let c_resp = CachedResponse::new(200, Vec::new(), vec![b'C'; 30 * 1024]);
    let evict = storage
        .put_cache_entry(
            "https://new.example",
            "assets",
            CachedRequest::get("https://new.example/data.bin"),
            c_resp,
        )
        .expect("put C");

    let report = evict.expect("global quota eviction should have run");
    assert!(report.origins_evicted.contains(&"https://old.example".to_string()));
    assert!(!report.origins_evicted.contains(&"https://persisted.example".to_string()));
    assert!(report.persisted_origins_skipped >= 1);

    // Origin B's cache should be gone; Origin C's cache should be intact.
    assert!(storage
        .match_cache_entry(
            "https://old.example",
            &CachedRequest::get("https://old.example/big.bin"),
            &CacheQueryOptions::default()
        )
        .is_none());
    assert!(storage
        .match_cache_entry(
            "https://new.example",
            &CachedRequest::get("https://new.example/data.bin"),
            &CacheQueryOptions::default()
        )
        .is_some());

    // Single write exceeding per-origin 64 KiB quota must fail with BudgetExceeded.
    let huge = storage.check_write_budget("https://new.example", 100 * 1024);
    assert!(matches!(huge, Err(BridgeError::BudgetExceeded(_))));
}

#[test]
fn test_unified_runtime_navigation_reset_teardown() {
    let mut rt = WebPlatformRuntime::new();
    let tab = TabId(50);

    // 1. Initial navigation.
    let init = rt.on_navigation_reset(tab, "https://site-a.example/start");
    assert_eq!(init.new_origin.as_deref(), Some("https://site-a.example"));
    assert!(init.sw_client_registered);
    assert_eq!(rt.tab_origin(tab).map(OriginKey::as_str), Some("https://site-a.example"));

    // 2. Populate WASM, WebGL, and Dedicated Worker in Tab 50.
    let mod_id = rt.wasm.compile_wat(ADD_WAT).unwrap();
    let _inst = rt.wasm.instantiate(tab, mod_id, &Imports::new()).unwrap();
    rt.webgl
        .create_context(tab, CanvasElementId(500), 64, 64, WebGlContextAttributes::default())
        .unwrap();
    rt.workers
        .spawn_dedicated_worker(
            tab,
            "https://site-a.example/start",
            "/bg.js",
            "bg",
            Some("var a = 1;".into()),
        )
        .unwrap();

    let mid = rt.snapshot_stats();
    assert_eq!(mid.wasm.active_instances, 1);
    assert_eq!(mid.webgl.active_contexts, 1);
    assert_eq!(mid.workers.live_dedicated_workers, 1);

    // 3. Navigate Tab 50 to a new origin -> all per-document resources torn down cleanly.
    let reset = rt.on_navigation_reset(tab, "https://site-b.example/home");
    assert_eq!(reset.previous_origin.as_deref(), Some("https://site-a.example"));
    assert_eq!(reset.new_origin.as_deref(), Some("https://site-b.example"));
    assert_eq!(reset.wasm_instances_destroyed, 1);
    assert_eq!(reset.webgl_contexts_destroyed, 1);
    assert_eq!(reset.workers_report.dedicated_terminated, 1);
    assert!(reset.sw_client_unregistered);
    assert!(reset.sw_client_registered);

    let after = rt.snapshot_stats();
    assert_eq!(after.wasm.active_instances, 0);
    assert_eq!(after.webgl.active_contexts, 0);
    assert_eq!(after.workers.live_dedicated_workers, 0);
    assert_eq!(after.total_navigations, 2);
    rt.shutdown();
}

#[test]
fn test_unified_runtime_memory_pressure_and_clear_site_data() {
    let policy = WebPlatformPolicy {
        storage_origin_quota_bytes: 128 * 1024,
        storage_global_quota_bytes: 128 * 1024,
        ..WebPlatformPolicy::default()
    };
    let mut rt = WebPlatformRuntime::with_policy(policy);
    let tab = TabId(60);

    rt.on_navigation_reset(tab, "https://clean.example/app");
    let _m1 = rt.wasm.compile_wat(ADD_WAT).unwrap();
    let _m2 = rt.wasm.compile_wat(MEMORY_WAT).unwrap();
    rt.webgl
        .create_context(tab, CanvasElementId(600), 64, 64, WebGlContextAttributes::default())
        .unwrap();
    rt.sw
        .register_worker(
            "https://clean.example/app",
            "/sw.js",
            RegisterOptions { inline_source: Some("".into()), ..RegisterOptions::default() },
        )
        .unwrap();
    rt.storage
        .put_cache_entry(
            "https://clean.example",
            "v1",
            CachedRequest::get("https://clean.example/a.js"),
            CachedResponse::new(200, Vec::new(), vec![b'x'; 48 * 1024]),
        )
        .unwrap();

    // Critical memory pressure evicts cached WASM modules, loses WebGL contexts, & trims storage.
    let pressure = rt.on_memory_pressure(MemoryPressureLevel::Critical);
    assert_eq!(pressure.wasm_modules_evicted, 2);
    assert_eq!(pressure.webgl_contexts_lost, 1);
    assert!(pressure.storage_eviction.bytes_reclaimed >= 48 * 1024);

    // Clear-Site-Data unregisters Service Workers for the origin.
    let cleared = rt.clear_site_data_for_origin("https://clean.example");
    assert_eq!(cleared.service_workers_unregistered, 1);
    assert!(rt.sw.get_registrations("https://clean.example").is_empty());

    let stats = rt.snapshot_stats();
    assert_eq!(stats.total_memory_pressure_events, 1);
    rt.shutdown();
}
