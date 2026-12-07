//! Dual-engine parity tests verifying that BoaEngine and Priti12Engine behave
//! identically behind the `nirvana_js::engine::JsEngine` seam.

use std::time::Duration;

use nirvana_js::engine::{create_engine, EngineKind, EngineValue, JsEngine};

fn run_parity_suite(engine: &mut dyn JsEngine) {
    // 1. Core ES2023+ language: classes, private fields, RegExp, Map/Set, Symbol, async/await.
    let script = r#"
        class Box {
            #v;
            constructor(v) { this.#v = v; }
            get value() { return this.#v; }
        }
        const m = new Map([['a', 10], ['b', 20]]);
        const s = new Set([1, 2, 2, 3]);
        const rx = /(\w+)-(\d+)/.exec('item-42');
        globalThis.__out = '';
        async function compute() {
            const b = new Box(await Promise.resolve(m.get('a') + m.get('b') + s.size));
            return rx[1] + ':' + (b.value + Number(rx[2]));
        }
        compute().then(v => { globalThis.__out = v; });
        'ok'
    "#;
    assert_eq!(engine.eval(script).unwrap(), "ok");
    engine.run_jobs().unwrap();
    let g = engine.global_object();
    assert_eq!(engine.get_prop(&g, "__out").unwrap().as_str(), Some("item:75"));

    // 2. Rust <-> JS object creation, property access, and function calls.
    let obj = engine.new_object();
    engine.set_prop(&obj, "x", EngineValue::Number(12.0)).unwrap();
    engine.set_prop(&g, "rustObj", EngineValue::Object(obj.clone())).unwrap();
    assert_eq!(engine.eval("function bump(o, d) { o.x += d; return o.x; } bump(rustObj, 8)").unwrap(), "20");
    assert_eq!(engine.get_prop(&obj, "x").unwrap().as_f64(), Some(20.0));

    let bump = engine.get_prop(&g, "bump").unwrap();
    let bump_obj = bump.as_object().expect("bump function").clone();
    let res = engine
        .call(&bump_obj, EngineValue::Undefined, &[EngineValue::Object(obj.clone()), EngineValue::Number(5.0)])
        .unwrap();
    assert_eq!(res.as_f64(), Some(25.0));

    // 3. Host objects + GC root pinning.
    let host = engine.new_host_object(99);
    engine.pin_root(&host);
    engine.collect_garbage();
    assert_eq!(engine.host_id(&host), Some(99));
    engine.unpin_root(&host);
    engine.collect_garbage();

    // 4. Web built-ins parity: BigInt, TypedArray/DataView, Proxy/Reflect, eval/Function, async generator + for-await.
    let modern = r#"
        const ab = new ArrayBuffer(8);
        const dv = new DataView(ab);
        dv.setInt32(0, 123456, true);
        const u8 = new Uint8Array(ab);
        const p = new Proxy({ k: 10 }, { get(t, k, r) { return Reflect.get(t, k, r) + 5; } });
        const fnAdd = new Function("a", "b", "return a + b;");
        const bi = (1n << 40n) + 7n;
        globalThis.__modern = "";
        async function* nums() {
            yield await Promise.resolve(1);
            yield 2;
        }
        (async () => {
            let s = 0;
            for await (const x of nums()) s += x;
            globalThis.__modern = [
                dv.getInt32(0, true),
                u8.length,
                p.k,
                fnAdd(eval("3"), 4),
                bi.toString(),
                s
            ].join(":");
        })();
        "ok"
    "#;
    assert_eq!(engine.eval(modern).unwrap(), "ok");
    engine.run_jobs().unwrap();
    assert_eq!(
        engine.get_prop(&g, "__modern").unwrap().as_str(),
        Some("123456:8:15:7:1099511627783:3")
    );

    // 5. Budgeted runaway loop termination.
    let err = engine
        .eval_with_budget("while (true) {}", 50_000, Some(Duration::from_millis(200)))
        .unwrap_err();
    assert!(!err.is_empty(), "expected runaway loop error");
}

#[test]
fn boa_and_priti12_pass_identical_engine_seam_suite() {
    let mut boa = create_engine(EngineKind::Boa);
    assert_eq!(boa.kind(), EngineKind::Boa);
    run_parity_suite(&mut *boa);

    let mut priti = create_engine(EngineKind::Priti12);
    assert_eq!(priti.kind(), EngineKind::Priti12);
    run_parity_suite(&mut *priti);
}

#[test]
fn priti12_executes_all_real_nirvana_browser_preludes() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let mut vm = priti12::Vm::new();
    let g = vm.global;

    // Minimal host bridges matching what nirvana_js installs before running the 3 preludes.
    let pending_http: Rc<RefCell<Vec<(u32, String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let next_id = Rc::new(RefCell::new(1u32));
    let ph = Rc::clone(&pending_http);
    let nid = Rc::clone(&next_id);
    vm.define_host_fn(g, "__nirvanaHttpStart", 5, move |vm, _this, args, _nt| {
        let method = args.first().map(|v| vm.to_string(v)).transpose()?.map(|s| s.to_string()).unwrap_or_default();
        let url = args.get(1).map(|v| vm.to_string(v)).transpose()?.map(|s| s.to_string()).unwrap_or_default();
        let mut id_ref = nid.borrow_mut();
        let id = *id_ref;
        *id_ref += 1;
        ph.borrow_mut().push((id, method, url));
        Ok(priti12::Value::Number(id as f64))
    });
    vm.define_host_fn(g, "__nirvanaMeasureText", 2, |vm, _this, args, _nt| {
        let s = args.first().map(|v| vm.to_string(v)).transpose()?.map(|s| s.len()).unwrap_or(0);
        Ok(priti12::Value::Number((s as f64) * 8.0))
    });
    vm.define_host_fn(g, "__nirvanaTakeListeners", 3, |vm, _this, _args, _nt| {
        Ok(vm.new_array(Vec::new()))
    });
    vm.define_host_fn(g, "__nirvanaAttrNames", 1, |vm, _this, _args, _nt| {
        Ok(vm.new_array(Vec::new()))
    });

    // Minimal global window/document stubs required by dom_prelude.js
    vm.eval(
        r#"
        globalThis.window = globalThis;
        globalThis.self = globalThis;
        globalThis.document = {
            nodeType: 9,
            nodeName: '#document',
            createElement(tag) { return { nodeType: 1, tagName: String(tag).toUpperCase(), nodeName: String(tag).toUpperCase(), attributes: {} }; },
            createTextNode(t) { return { nodeType: 3, nodeName: '#text', data: String(t) }; },
        };
        "#,
    )
    .expect("bootstrap globals");

    // Execute ALL THREE real Nirvana browser preludes (2,030 lines of JS) inside priti12!
    let dom_prelude = include_str!("../src/dom/dom_prelude.js");
    let canvas_prelude = include_str!("../src/dom/canvas_prelude.js");
    let net_prelude = include_str!("../src/net_prelude.js");

    vm.eval(dom_prelude).expect("dom_prelude.js should execute cleanly on priti12");
    vm.eval(canvas_prelude).expect("canvas_prelude.js should execute cleanly on priti12");
    vm.eval(net_prelude).expect("net_prelude.js should execute cleanly on priti12");

    // Exercise real Web APIs installed by the preludes on priti12:
    // 1. EventTarget + CustomEvent
    // 2. Canvas 2D recording + __nirvanaCanvasFlush()
    // 3. Headers + fetch() async resolution via __nirvanaHttpDone
    vm.eval(
        r##"
        // EventTarget
        const bus = new EventTarget();
        let evOut = "";
        bus.addEventListener("ping", e => { evOut = e.type + ":" + e.detail; });
        bus.dispatchEvent(new CustomEvent("ping", { detail: "priti12" }));

        // Canvas 2D
        const cvs = Object.create(HTMLCanvasElement.prototype);
        const _attrs = {};
        cvs.getAttribute = k => (_attrs[k] !== undefined ? _attrs[k] : null);
        cvs.setAttribute = (k, v) => { _attrs[k] = String(v); };
        cvs.width = 200;
        cvs.height = 100;
        const ctx = cvs.getContext("2d");
        ctx.fillStyle = "#ff0000";
        ctx.fillRect(10, 20, 50, 30);
        ctx.beginPath();
        ctx.arc(40, 40, 15, 0, Math.PI * 2);
        ctx.stroke();
        const flushed = __nirvanaCanvasFlush();

        // Headers + fetch()
        const h = new Headers({ "Content-Type": "application/json", "X-Test": "ok" });
        globalThis.__fetchResult = "";
        fetch("https://example.com/api", { method: "POST", headers: h, body: '{"a":1}' })
            .then(r => r.json())
            .then(data => { globalThis.__fetchResult = data.engine + ":" + data.ok; });

        globalThis.__preludeCheck = [
            evOut,
            flushed.startsWith("#canvas nirvana-canvas:1 200 100"),
            flushed.includes("\nF "),
            h.get("content-type"),
            typeof XMLHttpRequest === "function",
            typeof Element === "function",
            typeof HTMLElement === "function"
        ].join("|");
        "##,
    )
    .expect("prelude Web API usage failed on priti12");

    // Verify fetch queued a real host HTTP request and settle it via __nirvanaHttpDone!
    let reqs = pending_http.borrow().clone();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].1, "POST");
    assert_eq!(reqs[0].2, "https://example.com/api");

    vm.eval(
        r#"
        __nirvanaHttpDone(1, {
            status: 200,
            statusText: "OK",
            url: "https://example.com/api",
            headers: [["content-type", "application/json"]],
            body: '{"engine":"priti12","ok":true}'
        }, null);
        "#,
    )
    .expect("settle fetch on priti12");

    let check = vm.get(&priti12::Value::Object(g), "__preludeCheck").unwrap();
    let fetch_res = vm.get(&priti12::Value::Object(g), "__fetchResult").unwrap();
    assert_eq!(vm.display(&check), "ping:priti12|true|true|application/json|true|true|true");
    assert_eq!(vm.display(&fetch_res), "priti12:true");
}
