//! End-to-end tests for `globalThis.WebAssembly` inside `nirvana_js::JsRuntime`.

use nirvana_js::JsRuntime;
use nirvana_wasm::wat2wasm;

fn js_u8_array(wat: &str) -> String {
    let bytes = wat2wasm(wat).expect("valid WAT");
    let nums: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
    format!("new Uint8Array([{}])", nums.join(","))
}

#[test]
fn validate_module_instance_and_exports_imports() {
    let mut rt = JsRuntime::new();
    let wasm_add = js_u8_array(
        r#"(module
            (func (export "add") (param i32 i32) (result i32)
              local.get 0
              local.get 1
              i32.add)
            (func (export "mul64") (param i64 i64) (result i64)
              local.get 0
              local.get 1
              i64.mul)
            (func (export "swap") (param i32 i32) (result i32 i32)
              local.get 1
              local.get 0)
        )"#,
    );

    let script = format!(
        r#"
        const bytes = {wasm_add};
        const valid = WebAssembly.validate(bytes);
        const invalid = WebAssembly.validate(new Uint8Array([0, 1, 2, 3]));
        const mod = new WebAssembly.Module(bytes);
        const exportsMeta = WebAssembly.Module.exports(mod).map(e => e.name + ":" + e.kind).join(",");
        const importsMeta = WebAssembly.Module.imports(mod).length;
        const inst = new WebAssembly.Instance(mod);
        const sum = inst.exports.add(19, 23);
        const prod = inst.exports.mul64(10000000000n, 3n);
        const swapped = inst.exports.swap(7, 9);
        JSON.stringify({{
            tag: Object.prototype.toString.call(WebAssembly),
            valid,
            invalid,
            exportsMeta,
            importsMeta,
            sum,
            prod: prod.toString(),
            swapped,
            arity: inst.exports.add.length,
            frozen: Object.isFrozen(inst.exports)
        }});
        "#
    );

    let out = rt.eval(&script).expect("eval succeeded");
    assert_eq!(
        out,
        r#"{"tag":"[object WebAssembly]","valid":true,"invalid":false,"exportsMeta":"add:function,mul64:function,swap:function","importsMeta":0,"sum":42,"prod":"30000000000","swapped":[9,7],"arity":2,"frozen":true}"#
    );
}

#[test]
fn memory_live_buffer_sync_and_detach_on_grow() {
    let mut rt = JsRuntime::new();
    let wasm_mem = js_u8_array(
        r#"(module
            (import "env" "mem" (memory 1 4))
            (func (export "sum4") (param i32) (result i32)
              (i32.add
                (i32.add (i32.load (local.get 0)) (i32.load (i32.add (local.get 0) (i32.const 4))))
                (i32.add (i32.load (i32.add (local.get 0) (i32.const 8))) (i32.load (i32.add (local.get 0) (i32.const 12))))))
            (func (export "writeAt") (param i32 i32)
              local.get 0
              local.get 1
              i32.store)
            (func (export "growOne") (result i32)
              i32.const 1
              memory.grow)
        )"#,
    );

    let script = format!(
        r#"
        const mem = new WebAssembly.Memory({{ initial: 1, maximum: 4 }});
        const view1 = new Int32Array(mem.buffer);
        view1[0] = 10; view1[1] = 20; view1[2] = 30; view1[3] = 40;
        const mod = new WebAssembly.Module({wasm_mem});
        const inst = new WebAssembly.Instance(mod, {{ env: {{ mem }} }});

        const s = inst.exports.sum4(0);
        inst.exports.writeAt(16, 777);
        const sawWriteInExistingView = view1[4];

        const oldBuf = mem.buffer;
        const prevPages = mem.grow(1);
        const detachedAfterJsGrow = oldBuf.byteLength;
        const newSize = mem.buffer.byteLength;
        const preserved = new Int32Array(mem.buffer)[4];

        const bufBeforeWasmGrow = mem.buffer;
        const prevFromWasm = inst.exports.growOne();
        const detachedAfterWasmGrow = bufBeforeWasmGrow.byteLength;
        const finalSize = mem.buffer.byteLength;

        JSON.stringify({{
            s,
            sawWriteInExistingView,
            prevPages,
            detachedAfterJsGrow,
            newSize,
            preserved,
            prevFromWasm,
            detachedAfterWasmGrow,
            finalSize
        }});
        "#
    );

    let out = rt.eval(&script).expect("eval succeeded");
    assert_eq!(
        out,
        r#"{"s":100,"sawWriteInExistingView":777,"prevPages":1,"detachedAfterJsGrow":0,"newSize":131072,"preserved":777,"prevFromWasm":2,"detachedAfterWasmGrow":0,"finalSize":196608}"#
    );
}

#[test]
fn bidirectional_js_imports_globals_tables_and_start() {
    let mut rt = JsRuntime::new();
    let wasm_host = js_u8_array(
        r#"(module
            (import "env" "log" (func $log (param i32)))
            (import "env" "scale" (func $scale (param i32) (result i32)))
            (import "env" "counter" (global $counter (mut i32)))
            (import "env" "offset" (global $offset i32))
            (import "env" "tbl" (table 2 funcref))
            (memory (export "mem") 1)
            (func $double (export "double") (param i32) (result i32)
              local.get 0
              i32.const 2
              i32.mul)
            (func $init
              i32.const 99
              call $log)
            (start $init)
            (func (export "run") (param i32) (result i32)
              (local $v i32)
              (local.set $v (call $scale (i32.add (local.get 0) (global.get $offset))))
              (global.set $counter (i32.add (global.get $counter) (i32.const 1)))
              (call $log (local.get $v))
              (local.get $v))
        )"#,
    );

    let script = format!(
        r#"
        const logged = [];
        const counter = new WebAssembly.Global({{ value: "i32", mutable: true }}, 5);
        const tbl = new WebAssembly.Table({{ element: "funcref", initial: 2, maximum: 5 }});
        const mod = new WebAssembly.Module({wasm_host});
        const inst = new WebAssembly.Instance(mod, {{
            env: {{
                log(x) {{ logged.push(x); }},
                scale(x) {{ return x * 3; }},
                counter,
                offset: 4,
                tbl
            }}
        }});

        const r1 = inst.exports.run(6);
        tbl.set(0, inst.exports.double);
        const fromTable = tbl.get(0)(21);
        const oldTblLen = tbl.grow(2);

        JSON.stringify({{
            logged,
            r1,
            counterVal: counter.value,
            fromTable,
            oldTblLen,
            newTblLen: tbl.length
        }});
        "#
    );

    let out = rt.eval(&script).expect("eval succeeded");
    assert_eq!(
        out,
        r#"{"logged":[99,30],"r1":30,"counterVal":6,"fromTable":42,"oldTblLen":2,"newTblLen":4}"#
    );
}

#[test]
fn async_compile_instantiate_streaming_and_error_classes() {
    let mut rt = JsRuntime::new();
    let wasm_trap = js_u8_array(
        r#"(module
            (func (export "div") (param i32 i32) (result i32)
              local.get 0
              local.get 1
              i32.div_s)
        )"#,
    );

    let script = format!(
        r#"
        var result = "";
        const bytes = {wasm_trap};

        let compileErr = false;
        try {{ new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 99, 0, 0, 0])); }}
        catch (e) {{ compileErr = (e instanceof WebAssembly.CompileError) && (e instanceof Error); }}

        let runtimeErr = false;
        const instSync = new WebAssembly.Instance(new WebAssembly.Module(bytes));
        try {{ instSync.exports.div(10, 0); }}
        catch (e) {{ runtimeErr = (e instanceof WebAssembly.RuntimeError) && (e instanceof Error); }}

        const fakeResp = Promise.resolve({{ arrayBuffer: () => Promise.resolve(bytes.buffer) }});
        Promise.all([
            WebAssembly.compile(bytes).then(m => WebAssembly.instantiate(m)),
            WebAssembly.instantiate(bytes),
            WebAssembly.instantiateStreaming(fakeResp)
        ]).then(([i1, r2, r3]) => {{
            result = JSON.stringify({{
                compileErr,
                runtimeErr,
                a: i1.exports.div(40, 5),
                b: r2.instance.exports.div(63, 7),
                c: r3.instance.exports.div(81, 9)
            }});
        }});
        "#
    );

    rt.eval(&script).expect("eval ok");
    rt.flush_microtasks();
    let out = rt.eval("result").expect("read result");
    assert_eq!(
        out,
        r#"{"compileErr":true,"runtimeErr":true,"a":8,"b":9,"c":9}"#
    );
}

#[test]
fn shared_memory_buffer_is_a_frozen_shared_array_buffer() {
    let mut rt = JsRuntime::new();
    let script = r#"
        const out = {};
        try { new WebAssembly.Memory({ initial: 1, shared: true }); out.noMax = "no error"; }
        catch (e) { out.noMax = e.constructor.name; }

        const mem = new WebAssembly.Memory({ initial: 1, maximum: 3, shared: true });
        const buf = mem.buffer;
        out.isSab = buf instanceof SharedArrayBuffer;
        out.notAb = !(buf instanceof ArrayBuffer);
        out.tag = Object.prototype.toString.call(buf);
        out.frozen = Object.isFrozen(buf);
        out.same = mem.buffer === buf;
        out.len = buf.byteLength;

        new Int32Array(buf)[1] = 42;
        out.seen = new Int32Array(mem.buffer)[1];

        out.prev = mem.grow(1);
        out.oldLenAfterGrow = buf.byteLength;
        out.newLen = mem.buffer.byteLength;
        out.newIsSab = mem.buffer instanceof SharedArrayBuffer;
        out.kept = new Int32Array(mem.buffer)[1];

        const plain = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: false });
        out.plainIsAb = plain.buffer instanceof ArrayBuffer;
        JSON.stringify(out);
    "#;
    let out = rt.eval(script).expect("eval succeeded");
    assert_eq!(
        out,
        r#"{"noMax":"TypeError","isSab":true,"notAb":true,"tag":"[object SharedArrayBuffer]","frozen":true,"same":true,"len":65536,"seen":42,"prev":1,"oldLenAfterGrow":65536,"newLen":131072,"newIsSab":true,"kept":42,"plainIsAb":true}"#
    );
}
