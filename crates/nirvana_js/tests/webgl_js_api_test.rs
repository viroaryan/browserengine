//! End-to-end JS WebGL 1.0 test via `document.createElement('canvas').getContext('webgl')`.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::{JsRuntime, StorageBackend};

#[test]
fn js_canvas_get_context_webgl_renders_triangle_and_reads_pixels() {
    let mut rt = JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        "https://webgl.nirvana.test",
        Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
        "https://webgl.nirvana.test/",
    );
    let dom = parse_html("<!doctype html><html><body><canvas id='c' width='32' height='32'></canvas></body></html>");
    rt.attach_dom(Rc::new(RefCell::new(dom))).expect("attach dom");

    let res = rt
        .eval(
            r#"
            const canvas = document.getElementById('c');
            const gl = canvas.getContext('webgl');
            const vs = gl.createShader(gl.VERTEX_SHADER);
            gl.shaderSource(vs, `
                attribute vec2 aPos;
                void main() { gl_Position = vec4(aPos, 0.0, 1.0); }
            `);
            gl.compileShader(vs);

            const fs = gl.createShader(gl.FRAGMENT_SHADER);
            gl.shaderSource(fs, `
                precision mediump float;
                uniform vec4 uColor;
                void main() { gl_FragColor = uColor; }
            `);
            gl.compileShader(fs);

            const prog = gl.createProgram();
            gl.attachShader(prog, vs);
            gl.attachShader(prog, fs);
            gl.linkProgram(prog);
            gl.useProgram(prog);

            const buf = gl.createBuffer();
            gl.bindBuffer(gl.ARRAY_BUFFER, buf);
            gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);

            const posLoc = gl.getAttribLocation(prog, 'aPos');
            gl.enableVertexAttribArray(posLoc);
            gl.vertexAttribPointer(posLoc, 2, gl.FLOAT, false, 0, 0);

            const uColor = gl.getUniformLocation(prog, 'uColor');
            gl.uniform4f(uColor, 0.0, 1.0, 0.5, 1.0);

            gl.clearColor(0, 0, 0, 1);
            gl.clear(gl.COLOR_BUFFER_BIT);
            gl.drawArrays(gl.TRIANGLES, 0, 3);

            const px = new Uint8Array(4);
            gl.readPixels(16, 16, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
            JSON.stringify({
                isWebGL: gl instanceof WebGLRenderingContext,
                vendor: gl.getParameter(gl.VENDOR),
                vsOk: gl.getShaderParameter(vs, gl.COMPILE_STATUS),
                linkOk: gl.getProgramParameter(prog, gl.LINK_STATUS),
                err: gl.getError(),
                rgba: [px[0], px[1], px[2], px[3]]
            });
            "#,
        )
        .expect("webgl js eval ok");

    assert_eq!(
        res,
        r#"{"isWebGL":true,"vendor":"Nirvana Sovereign Engine","vsOk":true,"linkOk":true,"err":0,"rgba":[0,255,128,255]}"#
    );
}

#[test]
fn a_canvas_asking_for_a_billion_pixels_gets_a_capped_drawing_buffer() {
    // `canvas.width = 1e9` used to make the engine allocate the whole drawing buffer.
    let mut rt = JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        "https://webgl.nirvana.test",
        Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
        "https://webgl.nirvana.test/",
    );
    let dom = parse_html("<!doctype html><html><body><canvas id='c' width='1000000000' height='1000000000'></canvas></body></html>");
    rt.attach_dom(Rc::new(RefCell::new(dom))).expect("attach dom");
    let res = rt
        .eval(
            r#"
            const gl = document.getElementById('c').getContext('webgl');
            const max = gl.getParameter(gl.MAX_TEXTURE_SIZE);
            [gl.drawingBufferWidth <= max, gl.drawingBufferHeight <= max, gl.drawingBufferWidth > 0].join(',');
            "#,
        )
        .expect("eval");
    assert_eq!(res, "true,true,true");
}
