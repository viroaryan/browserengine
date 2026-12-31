//! WebGL 1.0 §5.14 limits and §6.6 out-of-range checks, with the sizes a hostile page
//! can pass: every call returns a GL error instead of panicking or allocating gigabytes.

use nirvana_webgl::{WebGlContext, gl};

const VS: &str = "attribute vec2 aPos;\nvoid main() {\n    gl_Position = vec4(aPos, 0.0, 1.0);\n}\n";
const FS: &str = "precision mediump float;\nvoid main() {\n    gl_FragColor = vec4(1.0);\n}\n";

fn ready() -> (WebGlContext, u32) {
    let mut ctx = WebGlContext::new(16, 16);
    let vs = ctx.create_shader(gl::VERTEX_SHADER).unwrap();
    ctx.shader_source(vs, VS);
    ctx.compile_shader(vs);
    let fs = ctx.create_shader(gl::FRAGMENT_SHADER).unwrap();
    ctx.shader_source(fs, FS);
    ctx.compile_shader(fs);
    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    ctx.link_program(prog);
    assert!(ctx.get_program_link_status(prog), "{}", ctx.get_program_info_log(prog));
    ctx.use_program(Some(prog));
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(gl::ARRAY_BUFFER, Some(vbo));
    let tri: Vec<u8> = [-1.0f32, -1.0, 1.0, -1.0, 0.0, 1.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    ctx.buffer_data(gl::ARRAY_BUFFER, &tri);
    let loc = ctx.get_attrib_location(prog, "aPos") as u32;
    ctx.enable_vertex_attrib_array(loc);
    ctx.vertex_attrib_pointer(loc, 2, gl::FLOAT, false, 0, 0);
    assert_eq!(ctx.get_error(), gl::NO_ERROR, "setup, attribute location {loc}");
    (ctx, prog)
}

#[test]
fn a_huge_drawing_buffer_is_capped_at_the_viewport_limit() {
    // The canvas size comes from the page (`canvas.width = 1e9`); a drawing buffer may be
    // smaller than asked (§2.2) and reports its real size.
    let ctx = WebGlContext::new(1_000_000_000, 1_000_000_000);
    let max = ctx.get_parameter_int(gl::MAX_TEXTURE_SIZE).unwrap() as u32;
    assert!(ctx.width() <= max && ctx.height() <= max, "{}x{}", ctx.width(), ctx.height());
    let mut ctx = WebGlContext::new(8, 8);
    ctx.resize(u32::MAX, 3);
    assert!(ctx.width() <= max && ctx.height() == 3);
    assert_eq!(ctx.framebuffer_rgba8_top_down().len(), (ctx.width() * ctx.height() * 4) as usize);
}

#[test]
fn draws_past_the_end_of_their_buffers_are_invalid_operations() {
    let (mut ctx, _) = ready();
    ctx.draw_arrays(gl::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), gl::NO_ERROR);
    for (first, count) in [(0, 4), (1, 3), (i32::MAX, 3), (3, i32::MAX), (0, i32::MAX)] {
        ctx.draw_arrays(gl::TRIANGLES, first, count);
        assert_eq!(ctx.get_error(), gl::INVALID_OPERATION, "draw_arrays({first}, {count})");
    }
    ctx.draw_arrays(gl::TRIANGLES, -1, 3);
    assert_eq!(ctx.get_error(), gl::INVALID_VALUE);
}

#[test]
fn indexed_draws_check_the_index_buffer_and_the_indices() {
    let (mut ctx, _) = ready();
    let ebo = ctx.create_buffer();
    ctx.bind_buffer(gl::ELEMENT_ARRAY_BUFFER, Some(ebo));
    ctx.buffer_data(gl::ELEMENT_ARRAY_BUFFER, &[0, 0, 1, 0, 2, 0]);
    ctx.draw_elements(gl::TRIANGLES, 3, gl::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), gl::NO_ERROR);
    // More indices than the buffer holds, a far offset, or a huge count.
    for (count, offset) in [(4, 0), (3, 2), (1, usize::MAX), (i32::MAX, 0), (3, usize::MAX - 1)] {
        ctx.draw_elements(gl::TRIANGLES, count, gl::UNSIGNED_SHORT, offset);
        assert_eq!(ctx.get_error(), gl::INVALID_OPERATION, "draw_elements({count}, {offset})");
    }
    // An index past the vertex data.
    ctx.buffer_data(gl::ELEMENT_ARRAY_BUFFER, &[0, 0, 1, 0, 0xff, 0xff]);
    ctx.draw_elements(gl::TRIANGLES, 3, gl::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), gl::INVALID_OPERATION);
    // Unaligned offsets are invalid for 16-bit indices.
    ctx.draw_elements(gl::TRIANGLES, 1, gl::UNSIGNED_SHORT, 1);
    assert_eq!(ctx.get_error(), gl::INVALID_OPERATION);
}

#[test]
fn buffer_sub_data_past_the_end_is_an_invalid_value() {
    let (mut ctx, _) = ready();
    for offset in [24, 23, usize::MAX, usize::MAX - 2] {
        ctx.buffer_sub_data(gl::ARRAY_BUFFER, offset, &[1, 2, 3]);
        assert_eq!(ctx.get_error(), gl::INVALID_VALUE, "offset {offset}");
    }
    ctx.buffer_sub_data(gl::ARRAY_BUFFER, 20, &[1, 2, 3, 4]);
    assert_eq!(ctx.get_error(), gl::NO_ERROR);
}

#[test]
fn textures_and_renderbuffers_past_the_size_limit_are_invalid_values() {
    let mut ctx = WebGlContext::new(4, 4);
    let max = ctx.get_parameter_int(gl::MAX_TEXTURE_SIZE).unwrap() as u32;
    let tex = ctx.create_texture();
    ctx.bind_texture(gl::TEXTURE_2D, Some(tex));
    ctx.tex_image_2d(gl::TEXTURE_2D, max + 1, 1, gl::RGBA, None);
    assert_eq!(ctx.get_error(), gl::INVALID_VALUE);
    ctx.tex_image_2d(gl::TEXTURE_2D, u32::MAX, u32::MAX, gl::RGBA, None);
    assert_eq!(ctx.get_error(), gl::INVALID_VALUE);
    ctx.tex_image_2d(gl::TEXTURE_2D, 2, 2, gl::RGBA, Some(&[0; 16]));
    assert_eq!(ctx.get_error(), gl::NO_ERROR);
    let rmax = ctx.get_parameter_int(gl::MAX_RENDERBUFFER_SIZE).unwrap() as u32;
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(gl::RENDERBUFFER, Some(rb));
    ctx.renderbuffer_storage(gl::RENDERBUFFER, gl::DEPTH_COMPONENT16, rmax + 1, 1);
    assert_eq!(ctx.get_error(), gl::INVALID_VALUE);
    ctx.renderbuffer_storage(gl::RENDERBUFFER, gl::DEPTH_COMPONENT16, u32::MAX, u32::MAX);
    assert_eq!(ctx.get_error(), gl::INVALID_VALUE);
}

#[test]
fn reading_pixels_with_a_huge_rectangle_does_not_allocate_it() {
    let ctx = WebGlContext::new(4, 4);
    let px = ctx.read_pixels(0, 0, i32::MAX, i32::MAX);
    assert!(px.len() <= 4 * 4 * 4 || px.is_empty(), "{} bytes", px.len());
    let _ = ctx.read_pixels(i32::MIN, i32::MIN, 2, 2);
}

#[test]
fn a_minified_one_line_shader_keeps_its_attributes_uniforms_and_varyings() {
    // Bundlers ship shaders on one line; declarations were read a line at a time, so
    // everything after the first statement was lost.
    let mut ctx = WebGlContext::new(8, 8);
    let vs = ctx.create_shader(gl::VERTEX_SHADER).unwrap();
    ctx.shader_source(vs, "attribute vec2 aPos; uniform float uScale; varying float vK; void main() { vK = 1.0; gl_Position = vec4(aPos * uScale, 0.0, 1.0); }");
    ctx.compile_shader(vs);
    let fs = ctx.create_shader(gl::FRAGMENT_SHADER).unwrap();
    ctx.shader_source(fs, "precision mediump float; varying float vK; uniform vec4 uColor; void main() { gl_FragColor = uColor * vK; }");
    ctx.compile_shader(fs);
    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    ctx.link_program(prog);
    assert!(ctx.get_program_link_status(prog), "{}", ctx.get_program_info_log(prog));
    assert_eq!(ctx.get_attrib_location(prog, "aPos"), 0);
    let scale = ctx.get_uniform_location(prog, "uScale").expect("uScale");
    let color = ctx.get_uniform_location(prog, "uColor").expect("uColor");

    ctx.use_program(Some(prog));
    ctx.uniform1f(scale, 1.0);
    ctx.uniform4f(color, 0.0, 1.0, 0.0, 1.0);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(gl::ARRAY_BUFFER, Some(vbo));
    let tri: Vec<u8> = [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    ctx.buffer_data(gl::ARRAY_BUFFER, &tri);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 2, gl::FLOAT, false, 0, 0);
    ctx.draw_arrays(gl::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), gl::NO_ERROR);
    assert_eq!(ctx.read_pixels(4, 4, 1, 1), vec![0, 255, 0, 255]);
}

/// Compiles `body` into a fragment shader, links it and draws a full-screen triangle with
/// it, on a 1 MiB stack. Returns whether it compiled.
fn draw_with_fragment_body(body: String) -> bool {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            let mut ctx = WebGlContext::new(4, 4);
            let vs = ctx.create_shader(gl::VERTEX_SHADER).unwrap();
            ctx.shader_source(vs, VS);
            ctx.compile_shader(vs);
            let fs = ctx.create_shader(gl::FRAGMENT_SHADER).unwrap();
            ctx.shader_source(fs, &format!("precision mediump float;\nvoid main() {{\n{body}\n}}\n"));
            ctx.compile_shader(fs);
            if !ctx.get_shader_compile_status(fs) {
                assert!(!ctx.get_shader_info_log(fs).is_empty());
                return false;
            }
            let prog = ctx.create_program();
            ctx.attach_shader(prog, vs);
            ctx.attach_shader(prog, fs);
            ctx.link_program(prog);
            ctx.use_program(Some(prog));
            let vbo = ctx.create_buffer();
            ctx.bind_buffer(gl::ARRAY_BUFFER, Some(vbo));
            let tri: Vec<u8> = [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0].iter().flat_map(|v| v.to_le_bytes()).collect();
            ctx.buffer_data(gl::ARRAY_BUFFER, &tri);
            ctx.enable_vertex_attrib_array(0);
            ctx.vertex_attrib_pointer(0, 2, gl::FLOAT, false, 0, 0);
            ctx.draw_arrays(gl::TRIANGLES, 0, 3);
            true
        })
        .unwrap()
        .join()
        .expect("compiling or drawing the shader overflowed the stack or panicked")
}

#[test]
fn deeply_nested_shaders_fail_to_compile_instead_of_overflowing_the_stack() {
    // 300 nested parentheses used to close the browser: four recursive passes (two
    // parsers, the SPIR-V code generator and the interpreter) follow the nesting.
    for n in [300usize, 100_000] {
        let parens = format!("gl_FragColor = vec4({}1.0{});", "(".repeat(n), ")".repeat(n));
        assert!(!draw_with_fragment_body(parens), "{n} parentheses");
        let sum = format!("gl_FragColor = vec4({});", vec!["0.001"; n].join(" + "));
        assert!(!draw_with_fragment_body(sum), "{n}-term sum");
        let negs = format!("gl_FragColor = vec4({}1.0);", "-".repeat(n));
        assert!(!draw_with_fragment_body(negs), "{n} minus signs");
        let blocks = format!("{}gl_FragColor = vec4(1.0);{}", "{".repeat(n), "}".repeat(n));
        assert!(!draw_with_fragment_body(blocks), "{n} nested blocks");
        let ifs = format!("{}gl_FragColor = vec4(1.0);", "if (true) ".repeat(n));
        assert!(!draw_with_fragment_body(ifs), "{n} chained ifs");
    }
}

#[test]
fn shaders_at_the_nesting_limits_still_compile_and_draw() {
    let parens = format!("gl_FragColor = vec4({}1.0{});", "(".repeat(60), ")".repeat(60));
    assert!(draw_with_fragment_body(parens));
    let sum = format!("gl_FragColor = vec4({});", vec!["0.001"; 250].join(" + "));
    assert!(draw_with_fragment_body(sum));
    let ifs = format!("{}gl_FragColor = vec4(1.0);", "if (true) ".repeat(60));
    assert!(draw_with_fragment_body(ifs));
    let blocks = format!("{}gl_FragColor = vec4(1.0);{}", "{".repeat(60), "}".repeat(60));
    assert!(draw_with_fragment_body(blocks));
}
