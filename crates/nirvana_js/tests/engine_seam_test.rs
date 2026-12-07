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
