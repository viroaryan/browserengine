//! Script-level tests for Compression Streams, the geometry interfaces, the
//! lazily built element members and stream-bodied `Response`s.

use nirvana_dom::DomTree;
use nirvana_js::runtime::JsRuntime;
use std::cell::RefCell;
use std::rc::Rc;

/// Runs an async script that stores its result in `globalThis.__out`.
fn run_async(rt: &mut JsRuntime, body: &str) -> String {
    let script = format!(
        "globalThis.__out = 'pending'; (async function () {{ try {{ {body} }} catch (e) {{ globalThis.__out = 'threw ' + e; }} }})(); 'scheduled'"
    );
    assert_eq!(rt.eval(&script).expect("script"), "scheduled");
    for _ in 0..64 {
        rt.flush_microtasks();
    }
    rt.eval("globalThis.__out").expect("out")
}

const ROUND_TRIP: &str = r#"
    async function pump(stream, chunks) {
        const writer = stream.writable.getWriter();
        for (const c of chunks) writer.write(c);
        writer.close();
        const parts = [];
        const reader = stream.readable.getReader();
        while (true) {
            const { value, done } = await reader.read();
            if (done) break;
            parts.push(value);
        }
        let len = 0;
        for (const p of parts) len += p.byteLength;
        const out = new Uint8Array(len);
        let at = 0;
        for (const p of parts) { out.set(p, at); at += p.byteLength; }
        return out;
    }
"#;

#[test]
fn every_format_round_trips_through_script() {
    let mut rt = JsRuntime::new();
    let body = format!(
        r#"{ROUND_TRIP}
        const text = 'Nirvana compression '.repeat(200);
        const input = new TextEncoder().encode(text);
        const results = [];
        for (const f of ['gzip', 'deflate', 'deflate-raw', 'brotli']) {{
            const packed = await pump(new CompressionStream(f), [input.subarray(0, 100), input.subarray(100)]);
            const back = await pump(new DecompressionStream(f), [packed]);
            results.push(f + ':' + (packed.byteLength < input.byteLength / 5) + ':' + (new TextDecoder().decode(back) === text));
        }}
        globalThis.__out = results.join(' ');"#
    );
    assert_eq!(
        run_async(&mut rt, &body),
        "gzip:true:true deflate:true:true deflate-raw:true:true brotli:true:true"
    );
}

#[test]
fn bad_formats_and_chunks_are_type_errors() {
    let mut rt = JsRuntime::new();
    let out = rt
        .eval(
            r#"
        const r = [];
        try { new CompressionStream('zip'); r.push('no'); } catch (e) { r.push(e instanceof TypeError); }
        try { new DecompressionStream(); r.push('no'); } catch (e) { r.push(e instanceof TypeError); }
        try { CompressionStream('gzip'); r.push('no'); } catch (e) { r.push(e instanceof TypeError); }
        const s = new CompressionStream('gzip');
        r.push(Object.prototype.toString.call(s));
        r.push(s.readable instanceof ReadableStream && s.writable instanceof WritableStream);
        try { Object.getOwnPropertyDescriptor(CompressionStream.prototype, 'readable').get.call({}); r.push('no'); }
        catch (e) { r.push(e instanceof TypeError); }
        r.join('|')
    "#,
        )
        .expect("eval");
    assert_eq!(out, "true|true|true|[object CompressionStream]|true|true");

    let body = r#"
        const s = new CompressionStream('deflate');
        const writer = s.writable.getWriter();
        const reader = s.readable.getReader();
        let writeErr = 'none', readErr = 'none';
        await writer.write('not bytes').catch(e => { writeErr = e.constructor.name; });
        await reader.read().catch(e => { readErr = e.constructor.name; });
        globalThis.__out = writeErr + '|' + readErr;"#;
    assert_eq!(run_async(&mut rt, body), "TypeError|TypeError");
}

#[test]
fn corrupt_and_truncated_input_error_the_stream() {
    let mut rt = JsRuntime::new();
    let body = format!(
        r#"{ROUND_TRIP}
        const packed = await pump(new CompressionStream('gzip'), [new TextEncoder().encode('hello hello hello')]);
        const results = [];
        try {{ await pump(new DecompressionStream('gzip'), [packed.subarray(0, packed.length - 3)]); results.push('ok'); }}
        catch (e) {{ results.push(e.constructor.name); }}
        const junk = new Uint8Array(packed.length + 1); junk.set(packed); junk[packed.length] = 7;
        try {{ await pump(new DecompressionStream('gzip'), [junk]); results.push('ok'); }}
        catch (e) {{ results.push(e.constructor.name); }}
        try {{ await pump(new DecompressionStream('brotli'), [new Uint8Array([1, 2, 3, 4, 5])]); results.push('ok'); }}
        catch (e) {{ results.push(e.constructor.name); }}
        globalThis.__out = results.join('|');"#
    );
    assert_eq!(run_async(&mut rt, &body), "TypeError|TypeError|TypeError");
}

#[test]
fn response_reads_a_stream_body_and_binary_text() {
    let mut rt = JsRuntime::new();
    let body = r#"
        const bytes = new TextEncoder().encode('streamed body');
        const stream = new ReadableStream({ start(c) { c.enqueue(bytes.subarray(0, 4)); c.enqueue(bytes.subarray(4)); c.close(); } });
        const r = new Response(stream);
        const sameBody = r.body === stream;
        const copy = r.clone();
        const a = await r.text();
        const b = new Uint8Array(await copy.arrayBuffer()).length;
        const bin = await new Response(null, { _bin: new TextEncoder().encode('binary text').buffer }).text();
        globalThis.__out = [sameBody, a, b, bin, r.bodyUsed].join('|');"#;
    assert_eq!(run_async(&mut rt, body), "true|streamed body|13|binary text|true");
}

#[test]
fn geometry_interfaces_follow_the_spec() {
    let mut rt = JsRuntime::new();
    let out = rt
        .eval(
            r#"
        const m = new DOMMatrix().translate(10, 20).scale(2);
        const p = m.transformPoint(new DOMPoint(1, 1));
        const inv = m.inverse();
        const q = DOMQuad.fromRect({ x: 0, y: 0, width: 4, height: 2 });
        const b = q.getBounds();
        [
            DOMMatrix.length, DOMMatrixReadOnly.length,
            p.x, p.y, m.is2D, inv.is2D, inv.e,
            b.width, b.height, Object.prototype.toString.call(q),
            typeof m.setMatrixValue
        ].join('|')
    "#,
        )
        .expect("eval");
    // `setMatrixValue` and the string forms exist only in a Window realm.
    assert_eq!(out, "0|0|12|22|true|true|-5|4|2|[object DOMQuad]|undefined");
}

#[test]
fn element_members_are_built_on_first_use_and_only_for_elements() {
    let dom = Rc::new(RefCell::new(DomTree::new()));
    let root = dom.borrow().root_id();
    let html = dom.borrow_mut().create_element("html");
    let body = dom.borrow_mut().create_element("body");
    let _ = dom.borrow_mut().append_child(root, html);
    let _ = dom.borrow_mut().append_child(html, body);
    let mut rt = JsRuntime::new();
    rt.bind_dom(dom.clone()).expect("bind_dom");
    let out = rt
        .eval(
            r#"
        const el = document.createElement('div');
        const text = document.createTextNode('t');
        const r = [];
        r.push(el.style === el.style, el.classList === el.classList, el.dataset === el.dataset);
        el.classList = 'a b';
        r.push(el.className, el.classList.length);
        el.style = 'color: red';
        r.push(el.style.color, el.getAttribute('style').indexOf('red') >= 0);
        const fresh = document.createElement('span');
        fresh.style = 'width: 5px';
        r.push(fresh.style.width);
        el.dataset.fooBar = 'x';
        r.push(el.getAttribute('data-foo-bar'));
        r.push(text.style === undefined, text.classList === undefined, text.dataset === undefined);
        r.join('|')
    "#,
        )
        .expect("eval");
    assert_eq!(out, "true|true|true|a b|2|red|true|5px|x|true|true|true");
}

#[test]
fn shared_memory_chunks_are_type_errors() {
    let mut rt = JsRuntime::new();
    let body = r#"
        const out = [];
        for (const fmt of ['gzip', 'deflate', 'deflate-raw']) {
            for (const kind of ['sab', 'view']) {
                for (const Ctor of [CompressionStream, DecompressionStream]) {
                    const buf = new WebAssembly.Memory({ shared: true, initial: 1, maximum: 1 }).buffer;
                    const chunk = kind === 'sab' ? buf : new Uint8Array(buf);
                    const s = new Ctor(fmt);
                    const writer = s.writable.getWriter();
                    const reader = s.readable.getReader();
                    let w = 'ok', r = 'ok';
                    const wp = writer.write(chunk).catch(e => { w = e.constructor.name; });
                    const rp = reader.read().catch(e => { r = e.constructor.name; });
                    await wp; await rp;
                    out.push(w + '/' + r);
                }
            }
        }
        globalThis.__out = out.join('|');"#;
    let expected = vec!["TypeError/TypeError"; 12].join("|");
    assert_eq!(run_async(&mut rt, body), expected);
}
