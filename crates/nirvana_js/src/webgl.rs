//! Main-thread JS bindings for `nirvana_webgl` (`WebGLRenderingContext` via `canvas.getContext('webgl')`).
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use nirvana_webgl::{WebGlContext, gl};
use priti12::{Value, Vm};

/// Per-realm registry of live WebGL contexts created via `canvas.getContext('webgl')`.
#[derive(Clone, Default)]
pub struct WebGlHostState {
    contexts: Rc<RefCell<HashMap<u32, WebGlContext>>>,
    next_id: Rc<RefCell<u32>>,
}

impl WebGlHostState {
    pub fn new() -> Self {
        Self { contexts: Rc::new(RefCell::new(HashMap::new())), next_id: Rc::new(RefCell::new(1)) }
    }

    pub fn context_count(&self) -> usize {
        self.contexts.borrow().len()
    }
}

fn read_js_bytes(vm: &mut Vm, val: &Value) -> Vec<u8> {
    if val.is_nullish() {
        return Vec::new();
    }
    if let Some(obj) = val.as_object() {
        if let Some(bytes) = priti12::typed_array::read_array_buffer(vm, obj) {
            return bytes.to_vec();
        }
        // TypedArray / DataView: read `buffer`, `byteOffset`, `byteLength`!
        if let Ok(buf_v) = vm.get(val, "buffer")
            && let Some(buf_obj) = buf_v.as_object()
        {
            let off = vm.get(val, "byteOffset").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as usize;
            let len_opt = vm.get(val, "byteLength").ok().and_then(|v| vm.to_number(&v).ok()).map(|n| n as usize);
            if let Some(all) = priti12::typed_array::read_array_buffer(vm, buf_obj) {
                let len = len_opt.unwrap_or(all.len());
                let end = off.saturating_add(len).min(all.len());
                let start = off.min(end);
                return all[start..end].to_vec();
            }
        }
        // Plain JS array of numbers -> f32 bytes fallback
        if let Ok(len_v) = vm.get(val, "length")
            && let Ok(len) = vm.to_number(&len_v)
            && len.is_finite()
            && len > 0.0
        {
            let n = (len as usize).min(1_000_000);
            let mut out = Vec::with_capacity(n * 4);
            for i in 0..n {
                let v = vm.get(val, &i.to_string()).ok().and_then(|x| vm.to_number(&x).ok()).unwrap_or(0.0) as f32;
                out.extend_from_slice(&v.to_le_bytes());
            }
            return out;
        }
    }
    Vec::new()
}

fn read_js_f32_vec(vm: &mut Vm, val: &Value) -> Vec<f32> {
    if val.is_nullish() || val.as_object().is_none() {
        return Vec::new();
    }
    let len = vm.get(val, "length").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as usize;
    let mut out = Vec::with_capacity(len.min(1024));
    for i in 0..len.min(1024) {
        let v = vm.get(val, &i.to_string()).ok().and_then(|x| vm.to_number(&x).ok()).unwrap_or(0.0) as f32;
        out.push(v);
    }
    out
}

fn num(vm: &mut Vm, args: &[Value], i: usize) -> f64 {
    args.get(i).and_then(|v| vm.to_number(v).ok()).unwrap_or(0.0)
}

fn opt_u32(vm: &mut Vm, args: &[Value], i: usize) -> Option<u32> {
    let v = args.get(i)?;
    if v.is_nullish() {
        return None;
    }
    let n = vm.to_number(v).ok()?;
    if n <= 0.0 { None } else { Some(n as u32) }
}

/// Installs `WebGLRenderingContext` & `__nirvanaCreateWebGLContext` onto `vm.global`.
pub fn install_webgl(vm: &mut Vm, state: WebGlHostState) {
    let g = vm.global;

    // Create native WebGL context
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaGlNew", 2, move |vm, _this, args, _| {
            let w = num(vm, args, 0).max(1.0) as u32;
            let h = num(vm, args, 1).max(1.0) as u32;
            let id = {
                let mut next = st.next_id.borrow_mut();
                let cur = *next;
                *next += 1;
                cur
            };
            st.contexts.borrow_mut().insert(id, WebGlContext::new(w, h));
            Ok(Value::Number(id as f64))
        });
        vm.define(g, Rc::from("__nirvanaGlNew"), Value::Object(f));
    }

    // Unified command dispatcher `__nirvanaGlCall(ctxId, op, ...args)`
    {
        let st = state;
        let f = vm.new_host_fn("__nirvanaGlCall", 2, move |vm, _this, args, _| {
            let cid = num(vm, args, 0) as u32;
            let op = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
            let a = if args.len() > 2 { &args[2..] } else { &[] };

            // Pre-extract any JS objects/buffers before mutably borrowing contexts map.
            let pre_bytes = if matches!(op.as_ref(), "bufferData" | "bufferSubData" | "texImage2D") {
                let idx = match op.as_ref() {
                    "bufferData" => 1,
                    "bufferSubData" => 2,
                    "texImage2D" => 5,
                    _ => 0,
                };
                if a.get(idx).is_some_and(|v| !v.is_nullish()) {
                    Some(read_js_bytes(vm, &a[idx]))
                } else {
                    None
                }
            } else {
                None
            };
            let pre_f32 = if matches!(op.as_ref(), "uniformMatrix2fv" | "uniformMatrix3fv" | "uniformMatrix4fv") {
                read_js_f32_vec(vm, a.get(2).unwrap_or(&Value::Undefined))
            } else {
                Vec::new()
            };

            let mut ctxs = st.contexts.borrow_mut();
            let Some(ctx) = ctxs.get_mut(&cid) else {
                return Ok(Value::Undefined);
            };

            match op.as_ref() {
                "viewport" => {
                    ctx.viewport(num(vm, a, 0) as i32, num(vm, a, 1) as i32, num(vm, a, 2) as i32, num(vm, a, 3) as i32);
                    Ok(Value::Undefined)
                }
                "scissor" => {
                    ctx.scissor(num(vm, a, 0) as i32, num(vm, a, 1) as i32, num(vm, a, 2) as i32, num(vm, a, 3) as i32);
                    Ok(Value::Undefined)
                }
                "clearColor" => {
                    ctx.clear_color(num(vm, a, 0) as f32, num(vm, a, 1) as f32, num(vm, a, 2) as f32, num(vm, a, 3) as f32);
                    Ok(Value::Undefined)
                }
                "clearDepth" => { ctx.clear_depth(num(vm, a, 0) as f32); Ok(Value::Undefined) }
                "clear" => { ctx.clear(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "enable" => { ctx.enable(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "disable" => { ctx.disable(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "depthFunc" => { ctx.depth_func(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "depthMask" => { ctx.depth_mask(matches!(a.first(), Some(Value::Bool(true)))); Ok(Value::Undefined) }
                "cullFace" => { ctx.cull_face(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "frontFace" => { ctx.front_face(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "blendFunc" => { ctx.blend_func(num(vm, a, 0) as u32, num(vm, a, 1) as u32); Ok(Value::Undefined) }
                "blendFuncSeparate" => {
                    ctx.blend_func_separate(num(vm, a, 0) as u32, num(vm, a, 1) as u32, num(vm, a, 2) as u32, num(vm, a, 3) as u32);
                    Ok(Value::Undefined)
                }
                "blendEquation" => { ctx.blend_equation(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "blendColor" => {
                    ctx.blend_color(num(vm, a, 0) as f32, num(vm, a, 1) as f32, num(vm, a, 2) as f32, num(vm, a, 3) as f32);
                    Ok(Value::Undefined)
                }
                "colorMask" => {
                    ctx.color_mask(
                        matches!(a.first(), Some(Value::Bool(true))),
                        matches!(a.get(1), Some(Value::Bool(true))),
                        matches!(a.get(2), Some(Value::Bool(true))),
                        matches!(a.get(3), Some(Value::Bool(true))),
                    );
                    Ok(Value::Undefined)
                }
                "pixelStorei" => { ctx.pixel_storei(num(vm, a, 0) as u32, num(vm, a, 1) as i32); Ok(Value::Undefined) }
                "getError" => Ok(Value::Number(ctx.get_error() as f64)),

                "createBuffer" => Ok(Value::Number(ctx.create_buffer() as f64)),
                "deleteBuffer" => { if let Some(id) = opt_u32(vm, a, 0) { ctx.delete_buffer(id); } Ok(Value::Undefined) }
                "bindBuffer" => { ctx.bind_buffer(num(vm, a, 0) as u32, opt_u32(vm, a, 1)); Ok(Value::Undefined) }
                "bufferData" => {
                    let target = num(vm, a, 0) as u32;
                    if let Some(bytes) = pre_bytes {
                        ctx.buffer_data(target, &bytes);
                    } else {
                        let size = num(vm, a, 1).max(0.0) as usize;
                        ctx.buffer_data(target, &vec![0u8; size.min(64 * 1024 * 1024)]);
                    }
                    Ok(Value::Undefined)
                }
                "bufferSubData" => {
                    if let Some(bytes) = pre_bytes {
                        ctx.buffer_sub_data(num(vm, a, 0) as u32, num(vm, a, 1).max(0.0) as usize, &bytes);
                    }
                    Ok(Value::Undefined)
                }

                "createShader" => match ctx.create_shader(num(vm, a, 0) as u32) {
                    Some(id) => Ok(Value::Number(id as f64)),
                    None => Ok(Value::Null),
                },
                "shaderSource" => {
                    let id = num(vm, a, 0) as u32;
                    let src = vm.to_string(a.get(1).unwrap_or(&Value::Undefined))?;
                    ctx.shader_source(id, src.as_ref());
                    Ok(Value::Undefined)
                }
                "compileShader" => { ctx.compile_shader(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "getShaderParameter" => {
                    let id = num(vm, a, 0) as u32;
                    let pname = num(vm, a, 1) as u32;
                    if pname == gl::COMPILE_STATUS {
                        Ok(Value::Bool(ctx.get_shader_compile_status(id)))
                    } else {
                        Ok(Value::Null)
                    }
                }
                "getShaderInfoLog" => Ok(Value::str(&ctx.get_shader_info_log(num(vm, a, 0) as u32))),
                "deleteShader" => { if let Some(id) = opt_u32(vm, a, 0) { ctx.delete_shader(id); } Ok(Value::Undefined) }

                "createProgram" => Ok(Value::Number(ctx.create_program() as f64)),
                "attachShader" => { ctx.attach_shader(num(vm, a, 0) as u32, num(vm, a, 1) as u32); Ok(Value::Undefined) }
                "bindAttribLocation" => {
                    let pid = num(vm, a, 0) as u32;
                    let idx = num(vm, a, 1) as u32;
                    let name = vm.to_string(a.get(2).unwrap_or(&Value::Undefined))?;
                    ctx.bind_attrib_location(pid, idx, name.as_ref());
                    Ok(Value::Undefined)
                }
                "linkProgram" => { ctx.link_program(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "getProgramParameter" => {
                    let pid = num(vm, a, 0) as u32;
                    let pname = num(vm, a, 1) as u32;
                    match pname {
                        gl::LINK_STATUS => Ok(Value::Bool(ctx.get_program_link_status(pid))),
                        gl::ACTIVE_ATTRIBUTES => Ok(Value::Number(ctx.active_attrib_count(pid) as f64)),
                        gl::ACTIVE_UNIFORMS => Ok(Value::Number(ctx.active_uniform_count(pid) as f64)),
                        _ => Ok(Value::Null),
                    }
                }
                "getProgramInfoLog" => Ok(Value::str(&ctx.get_program_info_log(num(vm, a, 0) as u32))),
                "useProgram" => { ctx.use_program(opt_u32(vm, a, 0)); Ok(Value::Undefined) }
                "deleteProgram" => { if let Some(id) = opt_u32(vm, a, 0) { ctx.delete_program(id); } Ok(Value::Undefined) }
                "getAttribLocation" => {
                    let pid = num(vm, a, 0) as u32;
                    let name = vm.to_string(a.get(1).unwrap_or(&Value::Undefined))?;
                    Ok(Value::Number(ctx.get_attrib_location(pid, name.as_ref()) as f64))
                }
                "getUniformLocation" => {
                    let pid = num(vm, a, 0) as u32;
                    let name = vm.to_string(a.get(1).unwrap_or(&Value::Undefined))?;
                    match ctx.get_uniform_location(pid, name.as_ref()) {
                        Some(loc) => Ok(Value::Number(loc as f64)),
                        None => Ok(Value::Null),
                    }
                }
                "enableVertexAttribArray" => { ctx.enable_vertex_attrib_array(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "disableVertexAttribArray" => { ctx.disable_vertex_attrib_array(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "vertexAttribPointer" => {
                    ctx.vertex_attrib_pointer(
                        num(vm, a, 0) as u32,
                        num(vm, a, 1) as i32,
                        num(vm, a, 2) as u32,
                        matches!(a.get(3), Some(Value::Bool(true))),
                        num(vm, a, 4) as i32,
                        num(vm, a, 5).max(0.0) as usize,
                    );
                    Ok(Value::Undefined)
                }
                "uniform1f" => { ctx.uniform1f(num(vm, a, 0) as i32, num(vm, a, 1) as f32); Ok(Value::Undefined) }
                "uniform2f" => { ctx.uniform2f(num(vm, a, 0) as i32, num(vm, a, 1) as f32, num(vm, a, 2) as f32); Ok(Value::Undefined) }
                "uniform3f" => { ctx.uniform3f(num(vm, a, 0) as i32, num(vm, a, 1) as f32, num(vm, a, 2) as f32, num(vm, a, 3) as f32); Ok(Value::Undefined) }
                "uniform4f" => { ctx.uniform4f(num(vm, a, 0) as i32, num(vm, a, 1) as f32, num(vm, a, 2) as f32, num(vm, a, 3) as f32, num(vm, a, 4) as f32); Ok(Value::Undefined) }
                "uniform1i" => { ctx.uniform1i(num(vm, a, 0) as i32, num(vm, a, 1) as i32); Ok(Value::Undefined) }
                "uniformMatrix2fv" => { ctx.uniform_matrix2fv(num(vm, a, 0) as i32, matches!(a.get(1), Some(Value::Bool(true))), &pre_f32); Ok(Value::Undefined) }
                "uniformMatrix3fv" => { ctx.uniform_matrix3fv(num(vm, a, 0) as i32, matches!(a.get(1), Some(Value::Bool(true))), &pre_f32); Ok(Value::Undefined) }
                "uniformMatrix4fv" => { ctx.uniform_matrix4fv(num(vm, a, 0) as i32, matches!(a.get(1), Some(Value::Bool(true))), &pre_f32); Ok(Value::Undefined) }

                "createTexture" => Ok(Value::Number(ctx.create_texture() as f64)),
                "deleteTexture" => { if let Some(id) = opt_u32(vm, a, 0) { ctx.delete_texture(id); } Ok(Value::Undefined) }
                "activeTexture" => { ctx.active_texture(num(vm, a, 0) as u32); Ok(Value::Undefined) }
                "bindTexture" => { ctx.bind_texture(num(vm, a, 0) as u32, opt_u32(vm, a, 1)); Ok(Value::Undefined) }
                "texImage2D" => {
                    ctx.tex_image_2d(
                        num(vm, a, 0) as u32,
                        num(vm, a, 2) as u32,
                        num(vm, a, 3) as u32,
                        num(vm, a, 4) as u32,
                        pre_bytes.as_deref(),
                    );
                    Ok(Value::Undefined)
                }
                "texParameteri" => { ctx.tex_parameteri(num(vm, a, 0) as u32, num(vm, a, 1) as u32, num(vm, a, 2) as i32); Ok(Value::Undefined) }
                "generateMipmap" => { ctx.generate_mipmap(num(vm, a, 0) as u32); Ok(Value::Undefined) }

                "createFramebuffer" => Ok(Value::Number(ctx.create_framebuffer() as f64)),
                "bindFramebuffer" => { ctx.bind_framebuffer(num(vm, a, 0) as u32, opt_u32(vm, a, 1)); Ok(Value::Undefined) }
                "framebufferTexture2D" => {
                    ctx.framebuffer_texture_2d(num(vm, a, 0) as u32, num(vm, a, 1) as u32, num(vm, a, 2) as u32, opt_u32(vm, a, 3));
                    Ok(Value::Undefined)
                }
                "checkFramebufferStatus" => Ok(Value::Number(ctx.check_framebuffer_status(num(vm, a, 0) as u32) as f64)),
                "createRenderbuffer" => Ok(Value::Number(ctx.create_renderbuffer() as f64)),
                "bindRenderbuffer" => { ctx.bind_renderbuffer(num(vm, a, 0) as u32, opt_u32(vm, a, 1)); Ok(Value::Undefined) }
                "renderbufferStorage" => {
                    ctx.renderbuffer_storage(num(vm, a, 0) as u32, num(vm, a, 1) as u32, num(vm, a, 2) as u32, num(vm, a, 3) as u32);
                    Ok(Value::Undefined)
                }
                "framebufferRenderbuffer" => {
                    ctx.framebuffer_renderbuffer(num(vm, a, 0) as u32, num(vm, a, 1) as u32, num(vm, a, 2) as u32, opt_u32(vm, a, 3));
                    Ok(Value::Undefined)
                }

                "drawArrays" => {
                    ctx.draw_arrays(num(vm, a, 0) as u32, num(vm, a, 1) as i32, num(vm, a, 2) as i32);
                    Ok(Value::Undefined)
                }
                "drawElements" => {
                    ctx.draw_elements(num(vm, a, 0) as u32, num(vm, a, 1) as i32, num(vm, a, 2) as u32, num(vm, a, 3).max(0.0) as usize);
                    Ok(Value::Undefined)
                }
                // The drawing buffer may be smaller than the canvas asked for (WebGL 1.0 §2.2).
                "drawingBufferWidth" => Ok(Value::Number(f64::from(ctx.width()))),
                "drawingBufferHeight" => Ok(Value::Number(f64::from(ctx.height()))),
                "readPixels" => {
                    let pixels = ctx.read_pixels(num(vm, a, 0) as i32, num(vm, a, 1) as i32, num(vm, a, 2) as i32, num(vm, a, 3) as i32);
                    let arr = pixels.into_iter().map(|b| Value::Number(b as f64)).collect();
                    Ok(vm.new_array(arr))
                }
                "getParameter" => {
                    let pname = num(vm, a, 0) as u32;
                    if let Some(s) = ctx.get_parameter_string(pname) {
                        Ok(Value::str(s))
                    } else if let Some(n) = ctx.get_parameter_int(pname) {
                        Ok(Value::Number(n as f64))
                    } else if pname == gl::VIEWPORT {
                        let vp = ctx.viewport_rect();
                        Ok(vm.new_array(vp.iter().map(|&v| Value::Number(v as f64)).collect()))
                    } else {
                        Ok(Value::Null)
                    }
                }
                "getSupportedExtensions" => {
                    let exts = ctx.supported_extensions().iter().map(|s| Value::str(s)).collect();
                    Ok(vm.new_array(exts))
                }
                _ => Ok(Value::Undefined),
            }
        });
        vm.define(g, Rc::from("__nirvanaGlCall"), Value::Object(f));
    }

    // Compiled once per thread, like the other preludes (not parsed again per realm).
    let _ = crate::host::eval_cached_prelude!(vm, WEBGL_JS, "nirvana:webgl");
}

const WEBGL_JS: &str = r#"
(function(g) {
    function WebGLRenderingContext(canvas, w, h) {
        this.canvas = canvas;
        this.__cid = __nirvanaGlNew(w, h);
        this.drawingBufferWidth = __nirvanaGlCall(this.__cid, 'drawingBufferWidth');
        this.drawingBufferHeight = __nirvanaGlCall(this.__cid, 'drawingBufferHeight');
    }

    var C = {
        DEPTH_BUFFER_BIT: 0x0100, STENCIL_BUFFER_BIT: 0x0400, COLOR_BUFFER_BIT: 0x4000,
        POINTS: 0, LINES: 1, LINE_LOOP: 2, LINE_STRIP: 3, TRIANGLES: 4, TRIANGLE_STRIP: 5, TRIANGLE_FAN: 6,
        ZERO: 0, ONE: 1, SRC_COLOR: 0x0300, ONE_MINUS_SRC_COLOR: 0x0301, SRC_ALPHA: 0x0302, ONE_MINUS_SRC_ALPHA: 0x0303,
        DST_ALPHA: 0x0304, ONE_MINUS_DST_ALPHA: 0x0305, DST_COLOR: 0x0306, ONE_MINUS_DST_COLOR: 0x0307,
        FUNC_ADD: 0x8006, FUNC_SUBTRACT: 0x800A, FUNC_REVERSE_SUBTRACT: 0x800B,
        ARRAY_BUFFER: 0x8892, ELEMENT_ARRAY_BUFFER: 0x8893, STATIC_DRAW: 0x88E4, DYNAMIC_DRAW: 0x88E8, STREAM_DRAW: 0x88E0,
        FRONT: 0x0404, BACK: 0x0405, FRONT_AND_BACK: 0x0408, CW: 0x0900, CCW: 0x0901,
        CULL_FACE: 0x0B44, BLEND: 0x0BE2, DEPTH_TEST: 0x0B71, SCISSOR_TEST: 0x0C11, STENCIL_TEST: 0x0B90, DITHER: 0x0BD0,
        NO_ERROR: 0, INVALID_ENUM: 0x0500, INVALID_VALUE: 0x0501, INVALID_OPERATION: 0x0502,
        NEVER: 0x0200, LESS: 0x0201, EQUAL: 0x0202, LEQUAL: 0x0203, GREATER: 0x0204, NOTEQUAL: 0x0205, GEQUAL: 0x0206, ALWAYS: 0x0207,
        BYTE: 0x1400, UNSIGNED_BYTE: 0x1401, SHORT: 0x1402, UNSIGNED_SHORT: 0x1403, INT: 0x1404, UNSIGNED_INT: 0x1405, FLOAT: 0x1406,
        ALPHA: 0x1906, RGB: 0x1907, RGBA: 0x1908, LUMINANCE: 0x1909, LUMINANCE_ALPHA: 0x190A,
        FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31, COMPILE_STATUS: 0x8B81, LINK_STATUS: 0x8B82,
        ACTIVE_UNIFORMS: 0x8B86, ACTIVE_ATTRIBUTES: 0x8B89,
        TEXTURE_2D: 0x0DE1, TEXTURE_CUBE_MAP: 0x8513, TEXTURE0: 0x84C0, TEXTURE1: 0x84C1, TEXTURE2: 0x84C2, TEXTURE3: 0x84C3,
        TEXTURE_MAG_FILTER: 0x2800, TEXTURE_MIN_FILTER: 0x2801, TEXTURE_WRAP_S: 0x2802, TEXTURE_WRAP_T: 0x2803,
        NEAREST: 0x2600, LINEAR: 0x2601, NEAREST_MIPMAP_NEAREST: 0x2700, LINEAR_MIPMAP_NEAREST: 0x2701,
        NEAREST_MIPMAP_LINEAR: 0x2702, LINEAR_MIPMAP_LINEAR: 0x2703,
        REPEAT: 0x2901, CLAMP_TO_EDGE: 0x812F, MIRRORED_REPEAT: 0x8370,
        FRAMEBUFFER: 0x8D40, RENDERBUFFER: 0x8D41, DEPTH_COMPONENT16: 0x81A5,
        COLOR_ATTACHMENT0: 0x8CE0, DEPTH_ATTACHMENT: 0x8D00, FRAMEBUFFER_COMPLETE: 0x8CD5,
        VENDOR: 0x1F00, RENDERER: 0x1F01, VERSION: 0x1F02, SHADING_LANGUAGE_VERSION: 0x8B8C,
        MAX_TEXTURE_SIZE: 0x0D33, MAX_VERTEX_ATTRIBS: 0x8869, MAX_TEXTURE_IMAGE_UNITS: 0x8872,
        VIEWPORT: 0x0BA2, UNPACK_FLIP_Y_WEBGL: 0x9240, UNPACK_PREMULTIPLY_ALPHA_WEBGL: 0x9241
    };
    var ckeys = Object.keys(C);
    for (var i = 0; i < ckeys.length; i++) {
        WebGLRenderingContext[ckeys[i]] = C[ckeys[i]];
        WebGLRenderingContext.prototype[ckeys[i]] = C[ckeys[i]];
    }

    function unwrap(h) { return (h && typeof h === 'object' && h.__id != null) ? h.__id : h; }
    function wrap(id) { return id == null ? null : { __id: id }; }

    var P = WebGLRenderingContext.prototype;
    P.viewport = function(x, y, w, h) { __nirvanaGlCall(this.__cid, 'viewport', x, y, w, h); };
    P.scissor = function(x, y, w, h) { __nirvanaGlCall(this.__cid, 'scissor', x, y, w, h); };
    P.clearColor = function(r, gr, b, a) { __nirvanaGlCall(this.__cid, 'clearColor', r, gr, b, a); };
    P.clearDepth = function(d) { __nirvanaGlCall(this.__cid, 'clearDepth', d); };
    P.clear = function(m) { __nirvanaGlCall(this.__cid, 'clear', m); };
    P.enable = function(c) { __nirvanaGlCall(this.__cid, 'enable', c); };
    P.disable = function(c) { __nirvanaGlCall(this.__cid, 'disable', c); };
    P.depthFunc = function(f) { __nirvanaGlCall(this.__cid, 'depthFunc', f); };
    P.depthMask = function(f) { __nirvanaGlCall(this.__cid, 'depthMask', !!f); };
    P.cullFace = function(m) { __nirvanaGlCall(this.__cid, 'cullFace', m); };
    P.frontFace = function(m) { __nirvanaGlCall(this.__cid, 'frontFace', m); };
    P.blendFunc = function(s, d) { __nirvanaGlCall(this.__cid, 'blendFunc', s, d); };
    P.blendFuncSeparate = function(sr, dr, sa, da) { __nirvanaGlCall(this.__cid, 'blendFuncSeparate', sr, dr, sa, da); };
    P.blendEquation = function(m) { __nirvanaGlCall(this.__cid, 'blendEquation', m); };
    P.blendColor = function(r, gr, b, a) { __nirvanaGlCall(this.__cid, 'blendColor', r, gr, b, a); };
    P.colorMask = function(r, gr, b, a) { __nirvanaGlCall(this.__cid, 'colorMask', !!r, !!gr, !!b, !!a); };
    P.pixelStorei = function(p, v) { __nirvanaGlCall(this.__cid, 'pixelStorei', p, v); };
    P.getError = function() { return __nirvanaGlCall(this.__cid, 'getError'); };
    P.getParameter = function(p) { return __nirvanaGlCall(this.__cid, 'getParameter', p); };
    P.getSupportedExtensions = function() { return __nirvanaGlCall(this.__cid, 'getSupportedExtensions'); };
    P.getExtension = function(name) {
        var list = this.getSupportedExtensions();
        return list.indexOf(String(name)) !== -1 ? {} : null;
    };
    P.getContextAttributes = function() {
        return { alpha: true, depth: true, stencil: false, antialias: false, premultipliedAlpha: true, preserveDrawingBuffer: true };
    };
    P.isContextLost = function() { return false; };

    P.createBuffer = function() { return wrap(__nirvanaGlCall(this.__cid, 'createBuffer')); };
    P.deleteBuffer = function(b) { __nirvanaGlCall(this.__cid, 'deleteBuffer', unwrap(b)); };
    P.bindBuffer = function(t, b) { __nirvanaGlCall(this.__cid, 'bindBuffer', t, unwrap(b)); };
    P.bufferData = function(t, data, usage) { __nirvanaGlCall(this.__cid, 'bufferData', t, data, usage); };
    P.bufferSubData = function(t, off, data) { __nirvanaGlCall(this.__cid, 'bufferSubData', t, off, data); };

    P.createShader = function(t) { return wrap(__nirvanaGlCall(this.__cid, 'createShader', t)); };
    P.shaderSource = function(s, src) { __nirvanaGlCall(this.__cid, 'shaderSource', unwrap(s), String(src)); };
    P.compileShader = function(s) { __nirvanaGlCall(this.__cid, 'compileShader', unwrap(s)); };
    P.getShaderParameter = function(s, p) { return __nirvanaGlCall(this.__cid, 'getShaderParameter', unwrap(s), p); };
    P.getShaderInfoLog = function(s) { return __nirvanaGlCall(this.__cid, 'getShaderInfoLog', unwrap(s)); };
    P.deleteShader = function(s) { __nirvanaGlCall(this.__cid, 'deleteShader', unwrap(s)); };

    P.createProgram = function() { return wrap(__nirvanaGlCall(this.__cid, 'createProgram')); };
    P.attachShader = function(p, s) { __nirvanaGlCall(this.__cid, 'attachShader', unwrap(p), unwrap(s)); };
    P.bindAttribLocation = function(p, i, n) { __nirvanaGlCall(this.__cid, 'bindAttribLocation', unwrap(p), i, String(n)); };
    P.linkProgram = function(p) { __nirvanaGlCall(this.__cid, 'linkProgram', unwrap(p)); };
    P.getProgramParameter = function(p, k) { return __nirvanaGlCall(this.__cid, 'getProgramParameter', unwrap(p), k); };
    P.getProgramInfoLog = function(p) { return __nirvanaGlCall(this.__cid, 'getProgramInfoLog', unwrap(p)); };
    P.useProgram = function(p) { __nirvanaGlCall(this.__cid, 'useProgram', unwrap(p)); };
    P.deleteProgram = function(p) { __nirvanaGlCall(this.__cid, 'deleteProgram', unwrap(p)); };
    P.getAttribLocation = function(p, n) { return __nirvanaGlCall(this.__cid, 'getAttribLocation', unwrap(p), String(n)); };
    P.getUniformLocation = function(p, n) {
        var loc = __nirvanaGlCall(this.__cid, 'getUniformLocation', unwrap(p), String(n));
        return loc === null ? null : { __id: loc };
    };
    P.enableVertexAttribArray = function(i) { __nirvanaGlCall(this.__cid, 'enableVertexAttribArray', i); };
    P.disableVertexAttribArray = function(i) { __nirvanaGlCall(this.__cid, 'disableVertexAttribArray', i); };
    P.vertexAttribPointer = function(i, sz, ty, norm, stride, off) {
        __nirvanaGlCall(this.__cid, 'vertexAttribPointer', i, sz, ty, !!norm, stride, off);
    };
    P.uniform1f = function(l, x) { if (l != null) __nirvanaGlCall(this.__cid, 'uniform1f', unwrap(l), x); };
    P.uniform2f = function(l, x, y) { if (l != null) __nirvanaGlCall(this.__cid, 'uniform2f', unwrap(l), x, y); };
    P.uniform3f = function(l, x, y, z) { if (l != null) __nirvanaGlCall(this.__cid, 'uniform3f', unwrap(l), x, y, z); };
    P.uniform4f = function(l, x, y, z, w) { if (l != null) __nirvanaGlCall(this.__cid, 'uniform4f', unwrap(l), x, y, z, w); };
    P.uniform1i = function(l, x) { if (l != null) __nirvanaGlCall(this.__cid, 'uniform1i', unwrap(l), x); };
    P.uniformMatrix2fv = function(l, t, v) { if (l != null) __nirvanaGlCall(this.__cid, 'uniformMatrix2fv', unwrap(l), !!t, v); };
    P.uniformMatrix3fv = function(l, t, v) { if (l != null) __nirvanaGlCall(this.__cid, 'uniformMatrix3fv', unwrap(l), !!t, v); };
    P.uniformMatrix4fv = function(l, t, v) { if (l != null) __nirvanaGlCall(this.__cid, 'uniformMatrix4fv', unwrap(l), !!t, v); };

    P.createTexture = function() { return wrap(__nirvanaGlCall(this.__cid, 'createTexture')); };
    P.deleteTexture = function(t) { __nirvanaGlCall(this.__cid, 'deleteTexture', unwrap(t)); };
    P.activeTexture = function(u) { __nirvanaGlCall(this.__cid, 'activeTexture', u); };
    P.bindTexture = function(t, tex) { __nirvanaGlCall(this.__cid, 'bindTexture', t, unwrap(tex)); };
    P.texImage2D = function(t, level, intFmt, w, h, border, fmt, ty, pixels) {
        __nirvanaGlCall(this.__cid, 'texImage2D', t, level, w, h, fmt, pixels);
    };
    P.texParameteri = function(t, p, v) { __nirvanaGlCall(this.__cid, 'texParameteri', t, p, v); };
    P.generateMipmap = function(t) { __nirvanaGlCall(this.__cid, 'generateMipmap', t); };

    P.createFramebuffer = function() { return wrap(__nirvanaGlCall(this.__cid, 'createFramebuffer')); };
    P.bindFramebuffer = function(t, fb) { __nirvanaGlCall(this.__cid, 'bindFramebuffer', t, unwrap(fb)); };
    P.framebufferTexture2D = function(t, att, tt, tex, lvl) { __nirvanaGlCall(this.__cid, 'framebufferTexture2D', t, att, tt, unwrap(tex), lvl || 0); };
    P.checkFramebufferStatus = function(t) { return __nirvanaGlCall(this.__cid, 'checkFramebufferStatus', t); };
    P.createRenderbuffer = function() { return wrap(__nirvanaGlCall(this.__cid, 'createRenderbuffer')); };
    P.bindRenderbuffer = function(t, rb) { __nirvanaGlCall(this.__cid, 'bindRenderbuffer', t, unwrap(rb)); };
    P.renderbufferStorage = function(t, f, w, h) { __nirvanaGlCall(this.__cid, 'renderbufferStorage', t, f, w, h); };
    P.framebufferRenderbuffer = function(t, att, rbt, rb) { __nirvanaGlCall(this.__cid, 'framebufferRenderbuffer', t, att, rbt, unwrap(rb)); };

    P.drawArrays = function(m, first, count) { __nirvanaGlCall(this.__cid, 'drawArrays', m, first, count); };
    P.drawElements = function(m, count, ty, off) { __nirvanaGlCall(this.__cid, 'drawElements', m, count, ty, off); };
    P.readPixels = function(x, y, w, h, fmt, ty, dst) {
        var px = __nirvanaGlCall(this.__cid, 'readPixels', x, y, w, h);
        if (dst && dst.length) {
            var n = Math.min(dst.length, px.length);
            for (var i = 0; i < n; i++) dst[i] = px[i];
        }
    };
    P.flush = function() {};
    P.finish = function() {};

    g.WebGLRenderingContext = WebGLRenderingContext;
    g.__nirvanaCreateWebGLContext = function(canvas, w, h) {
        return new WebGLRenderingContext(canvas, w, h);
    };
})(globalThis);
"#;
