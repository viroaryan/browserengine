//! Integration tests for `nirvana_workers`: Structured Clone (cycles, transferables,
//! wire codec), `MessageChannel`/`MessagePort` cross-thread transfer, `BroadcastChannel`,
//! and real OS-thread Dedicated `Worker`s with `importScripts` and timers.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use nirvana_workers::{
    BroadcastHub, PortHub, SerializedRecord, WorkerConfig, WorkerEvent, WorkerManager,
    structured_deserialize, structured_serialize,
};
use priti12::{Value, Vm};

#[test]
fn structured_clone_cycles_types_transfer_detach_and_wire_codec() {
    let mut vm1 = Vm::new();
    let val = vm1
        .eval(
            r#"
            const buf = new ArrayBuffer(16);
            const u32 = new Uint32Array(buf);
            u32[0] = 0xDEADBEEF; u32[1] = 42;
            const obj = {
                str: "नमस्ते Nirvana",
                num: -0,
                big: 90071992547409931234n,
                arr: [1, 2, 3],
                date: new Date(1700000000000),
                rx: /nirvana-\d+/gi,
                map: new Map([["k1", 100]]),
                set: new Set(["a", "b"]),
                view: new Uint32Array(buf, 0, 2)
            };
            obj.self = obj; // cycle!
            globalThis.__buf = buf;
            obj;
            "#,
        )
        .expect("eval ok");

    let buf_val = vm1.eval("globalThis.__buf").expect("buf");
    let rec = structured_serialize(&mut vm1, &val, &[buf_val]).expect("serialize ok");

    // Transferred ArrayBuffer MUST be detached on the sender!
    let sender_len = vm1.eval("globalThis.__buf.byteLength").expect("len");
    assert_eq!(vm1.to_string(&sender_len).unwrap().as_ref(), "0");

    // Roundtrip through compact binary wire format (`NSC1`)!
    let wire = rec.to_bytes();
    let decoded = SerializedRecord::from_bytes(&wire).expect("decode wire");
    assert_eq!(decoded, rec);

    // Deserialize into a completely separate Vm!
    let mut vm2 = Vm::new();
    let cloned = structured_deserialize(&mut vm2, &decoded).expect("deserialize ok");
    let g2 = vm2.global;
    vm2.define(g2, std::rc::Rc::from("c"), cloned);
    let check = vm2
        .eval(
            r#"
            JSON.stringify({
                selfCycle: c.self === c,
                str: c.str,
                negZero: Object.is(c.num, -0),
                big: c.big.toString(),
                arrLen: c.arr.length,
                dateMs: c.date.getTime(),
                rx: c.rx.source + "/" + c.rx.flags,
                mapV: c.map.get("k1"),
                setHas: c.set.has("b"),
                u32_0: c.view[0],
                u32_1: c.view[1]
            });
            "#,
        )
        .expect("verify ok");
    assert_eq!(
        vm2.to_string(&check).unwrap().as_ref(),
        r#"{"selfCycle":true,"str":"नमस्ते Nirvana","negZero":true,"big":"90071992547409931234","arrLen":3,"dateMs":1700000000000,"rx":"nirvana-\\d+/gi","mapV":100,"setHas":true,"u32_0":3735928559,"u32_1":42}"#
    );

    // Functions & Symbols MUST throw DataCloneError!
    let fn_val = vm2.eval("() => 1").unwrap();
    assert!(structured_serialize(&mut vm2, &fn_val, &[]).is_err());
    let sym_val = vm2.eval("Symbol('x')").unwrap();
    assert!(structured_serialize(&mut vm2, &sym_val, &[]).is_err());
}

#[test]
fn dedicated_worker_thread_ping_pong_import_scripts_and_port_transfer() {
    let ports = PortHub::new();
    let broadcasts = BroadcastHub::new();
    let mut mgr = WorkerManager::new(ports.clone(), broadcasts.clone());

    let loader = Arc::new(|url: &str| -> Result<String, String> {
        if url.ends_with("helper.js") {
            Ok("function triple(x) { return x * 3; }".into())
        } else {
            Err(format!("404: {url}"))
        }
    });

    // Main thread opens a BroadcastChannel & a MessageChannel pair.
    let main_bc = broadcasts.open("https://example.com", "sync-bus");
    let (p1, p2) = ports.create_channel();
    ports.start(p1);

    let worker_src = r#"
        importScripts("https://example.com/helper.js");
        const bc = new BroadcastChannel("sync-bus");
        self.onmessage = function(ev) {
            if (ev.data.cmd === "compute") {
                const port = ev.ports[0];
                port.onmessage = function(pe) {
                    port.postMessage({ doubled: pe.data * 2 });
                };
                const res = triple(ev.data.n);
                bc.postMessage("bc-from-worker:" + res);
                self.postMessage({ result: res });
            }
        };
    "#;

    let wid = mgr
        .spawn(WorkerConfig {
            script_url: "https://example.com/worker.js".into(),
            origin: "https://example.com".into(),
            name: "compute-worker".into(),
            inline_source: Some(worker_src.into()),
            ports: ports.clone(),
            broadcasts: broadcasts.clone(),
            loader: Some(loader),
            scope_init: None,
        })
        .expect("spawn ok");

    // Send `{ cmd: "compute", n: 14 }` while transferring `p2` into the worker!
    let mut main_vm = Vm::new();
    let msg_val = main_vm
        .eval(&format!("const p2 = {{ __nirvanaPortId: {} }}; globalThis.__p2 = p2; ({{ cmd: 'compute', n: 14 }})", p2.0))
        .unwrap();
    let p2_val = main_vm.eval("globalThis.__p2").unwrap();
    let rec = structured_serialize(&mut main_vm, &msg_val, &[p2_val]).expect("serialize");
    assert!(mgr.post_message(wid, rec));

    // Wait for worker's reply on main Worker channel AND BroadcastChannel.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut got_worker_reply = None;
    let mut got_bc = None;
    while Instant::now() < deadline && (got_worker_reply.is_none() || got_bc.is_none()) {
        for ev in mgr.drain_events() {
            if let WorkerEvent::Message { data, .. } = ev {
                let v = structured_deserialize(&mut main_vm, &data).unwrap();
                let r = main_vm.get(&v, "result").unwrap();
                got_worker_reply = Some(main_vm.to_string(&r).unwrap().to_string());
            } else if let WorkerEvent::Error { message, .. } = ev {
                panic!("worker error: {message}");
            }
        }
        for bmsg in broadcasts.drain(main_bc) {
            let v = structured_deserialize(&mut main_vm, &bmsg).unwrap();
            got_bc = Some(main_vm.to_string(&v).unwrap().to_string());
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(got_worker_reply.as_deref(), Some("42"));
    assert_eq!(got_bc.as_deref(), Some("bc-from-worker:42"));

    // Now send `21` directly across the entangled MessagePort (`p1 -> p2` inside worker)!
    let num_rec = structured_serialize(&mut main_vm, &Value::Number(21.0), &[]).unwrap();
    assert!(ports.post_message(p1, num_rec));

    let mut got_port_reply = None;
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline2 && got_port_reply.is_none() {
        for pmsg in ports.drain(p1) {
            let v = structured_deserialize(&mut main_vm, &pmsg).unwrap();
            let d = main_vm.get(&v, "doubled").unwrap();
            got_port_reply = Some(main_vm.to_string(&d).unwrap().to_string());
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(got_port_reply.as_deref(), Some("42"));

    mgr.terminate(wid);
    assert_eq!(mgr.live_count(), 0);
}

#[test]
fn shared_worker_deduplicates_by_origin_url_name_and_shares_state() {
    use nirvana_workers::{SharedWorkerConnect, SharedWorkerHub, WorkerTelemetry};

    let ports = PortHub::new();
    let broadcasts = BroadcastHub::new();
    let hub = SharedWorkerHub::new(ports.clone(), broadcasts.clone());

    let shared_src = r#"
        var counter = 0;
        self.onconnect = function(ev) {
            var port = ev.ports[0];
            port.onmessage = function(me) {
                counter += me.data.add || 1;
                port.postMessage({ count: counter, name: self.name });
            };
        };
    "#;

    let c1 = hub
        .connect(SharedWorkerConnect {
            origin: "https://app.nirvana.test".into(),
            script_url: "https://app.nirvana.test/sw.js".into(),
            name: "state-hub".into(),
            inline_source: Some(shared_src.into()),
            loader: None,
        })
        .expect("connect c1");

    let c2 = hub
        .connect(SharedWorkerConnect {
            origin: "https://app.nirvana.test".into(),
            script_url: "https://app.nirvana.test/sw.js".into(),
            name: "state-hub".into(),
            inline_source: Some(shared_src.into()),
            loader: None,
        })
        .expect("connect c2");

    // Same (origin, url, name) MUST attach to the SAME SharedWorker thread!
    assert_eq!(c1.worker_id, c2.worker_id);
    assert_eq!(hub.active_count(), 1);

    // Different name MUST spawn a separate SharedWorker thread.
    let c3 = hub
        .connect(SharedWorkerConnect {
            origin: "https://app.nirvana.test".into(),
            script_url: "https://app.nirvana.test/sw.js".into(),
            name: "other-hub".into(),
            inline_source: Some(shared_src.into()),
            loader: None,
        })
        .expect("connect c3");
    assert_ne!(c1.worker_id, c3.worker_id);
    assert_eq!(hub.active_count(), 2);

    let mut vm = Vm::new();
    let m1 = vm.eval("({ add: 10 })").unwrap();
    let r1 = structured_serialize(&mut vm, &m1, &[]).unwrap();
    assert!(ports.post_message(c1.client_port, r1));

    let wait_reply = |vm: &mut Vm, port| -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(msg) = ports.drain(port).into_iter().next() {
                let v = structured_deserialize(vm, &msg).unwrap();
                let cnt = vm.get(&v, "count").unwrap();
                let nm = vm.get(&v, "name").unwrap();
                return format!(
                    "{}:{}",
                    vm.to_string(&nm).unwrap(),
                    vm.to_string(&cnt).unwrap()
                );
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for SharedWorker reply; errors={:?}", hub.drain_errors());
    };

    assert_eq!(wait_reply(&mut vm, c1.client_port), "state-hub:10");

    // Client 2 sends +5 to the SAME shared worker and sees counter = 15!
    let m2 = vm.eval("({ add: 5 })").unwrap();
    let r2 = structured_serialize(&mut vm, &m2, &[]).unwrap();
    assert!(ports.post_message(c2.client_port, r2));
    assert_eq!(wait_reply(&mut vm, c2.client_port), "state-hub:15");

    // Client 3 is on "other-hub" with its own independent counter = 7!
    let m3 = vm.eval("({ add: 7 })").unwrap();
    let r3 = structured_serialize(&mut vm, &m3, &[]).unwrap();
    assert!(ports.post_message(c3.client_port, r3));
    assert_eq!(wait_reply(&mut vm, c3.client_port), "other-hub:7");

    // Verify telemetry accounting too.
    let tel = WorkerTelemetry::new(2);
    assert!(tel.try_acquire("https://a.test").is_ok());
    assert!(tel.try_acquire("https://a.test").is_ok());
    assert!(tel.try_acquire("https://a.test").is_err());
    tel.record_post(128);
    tel.record_deliver();
    tel.release("https://a.test");
    let snap = tel.snapshot(1, 2);
    assert_eq!(snap.spawned_total, 2);
    assert_eq!(snap.terminated_total, 1);
    assert_eq!(snap.messages_posted, 1);
    assert_eq!(snap.bytes_cloned, 128);

    hub.shutdown_all();
    assert_eq!(hub.active_count(), 0);
}
