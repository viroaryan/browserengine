//! Integration tests for `nirvana_webgl`: GLSL ES 1.00 -> Vulkan SPIR-V compilation,
//! colored triangle interpolation, 3D depth buffer + `mat4` transform + `drawElements`,
//! alpha blending, texture sampling, and offscreen Framebuffer (FBO) render-to-texture.

use nirvana_webgl::{WebGlContext, gl};

fn f32_bytes(slice: &[f32]) -> Vec<u8> {
    slice.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn u16_bytes(slice: &[u16]) -> Vec<u8> {
    slice.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn build_program(ctx: &mut WebGlContext, vs_src: &str, fs_src: &str) -> u32 {
    let vs = ctx.create_shader(gl::VERTEX_SHADER).unwrap();
    ctx.shader_source(vs, vs_src);
    ctx.compile_shader(vs);
    assert!(ctx.get_shader_compile_status(vs), "VS log: {}", ctx.get_shader_info_log(vs));

    let fs = ctx.create_shader(gl::FRAGMENT_SHADER).unwrap();
    ctx.shader_source(fs, fs_src);
    ctx.compile_shader(fs);
    assert!(ctx.get_shader_compile_status(fs), "FS log: {}", ctx.get_shader_info_log(fs));

    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    ctx.link_program(prog);
    assert!(ctx.get_program_link_status(prog), "Link log: {}", ctx.get_program_info_log(prog));
    prog
}

#[test]
fn webgl_triangle_interpolation_and_vulkan_spirv_emission() {
    let mut ctx = WebGlContext::new(64, 64);
    let vs = r#"
        attribute vec2 aPos;
        attribute vec3 aColor;
        varying vec3 vColor;
        void main() {
            vColor = aColor;
            gl_Position = vec4(aPos, 0.0, 1.0);
        }
    "#;
    let fs = r#"
        precision mediump float;
        varying vec3 vColor;
        void main() {
            gl_FragColor = vec4(vColor, 1.0);
        }
    "#;

    let prog = build_program(&mut ctx, vs, fs);
    ctx.use_program(Some(prog));

    // Verify sovereign Vulkan SPIR-V 1.0 was emitted by `nirvana_shader`!
    let (vspv, fspv) = ctx.program_spirv(prog).expect("spirv tuple");
    let vwords = vspv.expect("vertex SPIR-V compiled");
    let fwords = fspv.expect("fragment SPIR-V compiled");
    assert_eq!(vwords[0], 0x0723_0203, "valid SPIR-V magic in VS");
    assert_eq!(fwords[0], 0x0723_0203, "valid SPIR-V magic in FS");

    // Full-screen red-green-blue triangle covering center (32, 32).
    let verts: [f32; 15] = [
        -1.0, -1.0,  1.0, 0.0, 0.0,
         3.0, -1.0,  0.0, 1.0, 0.0,
        -1.0,  3.0,  0.0, 0.0, 1.0,
    ];
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(gl::ARRAY_BUFFER, Some(vbo));
    ctx.buffer_data(gl::ARRAY_BUFFER, &f32_bytes(&verts));

    let pos_loc = ctx.get_attrib_location(prog, "aPos") as u32;
    let col_loc = ctx.get_attrib_location(prog, "aColor") as u32;
    ctx.enable_vertex_attrib_array(pos_loc);
    ctx.enable_vertex_attrib_array(col_loc);
    ctx.vertex_attrib_pointer(pos_loc, 2, gl::FLOAT, false, 20, 0);
    ctx.vertex_attrib_pointer(col_loc, 3, gl::FLOAT, false, 20, 8);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(gl::COLOR_BUFFER_BIT);
    ctx.draw_arrays(gl::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), gl::NO_ERROR);

    // Bottom-left corner (1, 1) is near vertex 0 (pure red).
    let bl = ctx.read_pixels(1, 1, 1, 1);
    assert!(bl[0] > 230 && bl[1] < 25 && bl[2] < 25 && bl[3] == 255, "bl={bl:?}");

    // Center (32, 32) has interpolated R, G, B > 50 each!
    let center = ctx.read_pixels(32, 32, 1, 1);
    assert!(center[0] > 100 && center[1] > 50 && center[2] > 50 && center[3] == 255, "center={center:?}");
}

#[test]
fn webgl_depth_test_mat4_draw_elements_and_blending() {
    let mut ctx = WebGlContext::new(32, 32);
    let vs = r#"
        attribute vec3 aPos;
        uniform mat4 uMvp;
        void main() {
            gl_Position = uMvp * vec4(aPos, 1.0);
        }
    "#;
    let fs = r#"
        precision mediump float;
        uniform vec4 uColor;
        void main() {
            gl_FragColor = uColor;
        }
    "#;
    let prog = build_program(&mut ctx, vs, fs);
    ctx.use_program(Some(prog));

    // Quad vertices at z = 0
    let quad: [f32; 12] = [
        -0.8, -0.8, 0.0,
         0.8, -0.8, 0.0,
         0.8,  0.8, 0.0,
        -0.8,  0.8, 0.0,
    ];
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(gl::ARRAY_BUFFER, Some(vbo));
    ctx.buffer_data(gl::ARRAY_BUFFER, &f32_bytes(&quad));

    let ebo = ctx.create_buffer();
    ctx.bind_buffer(gl::ELEMENT_ARRAY_BUFFER, Some(ebo));
    ctx.buffer_data(gl::ELEMENT_ARRAY_BUFFER, &u16_bytes(&[0, 1, 2, 0, 2, 3]));

    let pos_loc = ctx.get_attrib_location(prog, "aPos") as u32;
    ctx.enable_vertex_attrib_array(pos_loc);
    ctx.vertex_attrib_pointer(pos_loc, 3, gl::FLOAT, false, 12, 0);

    let mvp_loc = ctx.get_uniform_location(prog, "uMvp").unwrap();
    let col_loc = ctx.get_uniform_location(prog, "uColor").unwrap();

    ctx.enable(gl::DEPTH_TEST);
    ctx.depth_func(gl::LESS);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear_depth(1.0);
    ctx.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT);

    // 1. Draw NEAR red quad at z = -0.5 (column-major translation m[14] = -0.5)
    let near_mat: [f32; 16] = [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, -0.5, 1.0,
    ];
    ctx.uniform_matrix4fv(mvp_loc, false, &near_mat);
    ctx.uniform4f(col_loc, 1.0, 0.0, 0.0, 1.0);
    ctx.draw_elements(gl::TRIANGLES, 6, gl::UNSIGNED_SHORT, 0);

    // 2. Draw FAR green quad at z = +0.5 -> MUST be occluded by DEPTH_TEST!
    let far_mat: [f32; 16] = [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.5, 1.0,
    ];
    ctx.uniform_matrix4fv(mvp_loc, false, &far_mat);
    ctx.uniform4f(col_loc, 0.0, 1.0, 0.0, 1.0);
    ctx.draw_elements(gl::TRIANGLES, 6, gl::UNSIGNED_SHORT, 0);

    let px = ctx.read_pixels(16, 16, 1, 1);
    assert_eq!(px, vec![255, 0, 0, 255], "far green quad must be depth-rejected");

    // 3. Draw even closer semi-transparent blue quad (z = -0.8, alpha = 0.5) with SRC_ALPHA blending!
    ctx.enable(gl::BLEND);
    ctx.blend_func(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA);
    let closer_mat: [f32; 16] = [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, -0.8, 1.0,
    ];
    ctx.uniform_matrix4fv(mvp_loc, false, &closer_mat);
    ctx.uniform4f(col_loc, 0.0, 0.0, 1.0, 0.5);
    ctx.draw_elements(gl::TRIANGLES, 6, gl::UNSIGNED_SHORT, 0);

    let blended = ctx.read_pixels(16, 16, 1, 1);
    assert!((blended[0] as i32 - 128).abs() <= 2 && blended[1] == 0 && (blended[2] as i32 - 128).abs() <= 2, "blended={blended:?}");
}

#[test]
fn webgl_texture_sampling_and_offscreen_fbo_render_to_texture() {
    let mut ctx = WebGlContext::new(32, 32);

    // Create 16x16 offscreen FBO texture, clear it to solid cyan, and verify completeness.
    let fbo = ctx.create_framebuffer();
    let fbo_tex = ctx.create_texture();
    ctx.active_texture(gl::TEXTURE0);
    ctx.bind_texture(gl::TEXTURE_2D, Some(fbo_tex));
    ctx.tex_image_2d(gl::TEXTURE_2D, 16, 16, gl::RGBA, None);
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::NEAREST as i32);
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::NEAREST as i32);

    ctx.bind_framebuffer(gl::FRAMEBUFFER, Some(fbo));
    ctx.framebuffer_texture_2d(gl::FRAMEBUFFER, gl::COLOR_ATTACHMENT0, gl::TEXTURE_2D, Some(fbo_tex));
    assert_eq!(ctx.check_framebuffer_status(gl::FRAMEBUFFER), gl::FRAMEBUFFER_COMPLETE);

    ctx.clear_color(0.0, 1.0, 1.0, 1.0);
    ctx.clear(gl::COLOR_BUFFER_BIT);
    assert_eq!(ctx.read_pixels(4, 4, 1, 1), vec![0, 255, 255, 255]);

    // Switch back to default framebuffer and sample `fbo_tex` via `texture2D`!
    ctx.bind_framebuffer(gl::FRAMEBUFFER, None);
    ctx.generate_mipmap(gl::TEXTURE_2D);

    let vs = r#"
        attribute vec2 aPos;
        attribute vec2 aUv;
        varying vec2 vUv;
        void main() {
            vUv = aUv;
            gl_Position = vec4(aPos, 0.0, 1.0);
        }
    "#;
    let fs = r#"
        precision mediump float;
        uniform sampler2D uTex;
        varying vec2 vUv;
        void main() {
            gl_FragColor = texture2D(uTex, vUv);
        }
    "#;
    let prog = build_program(&mut ctx, vs, fs);
    ctx.use_program(Some(prog));
    let u_tex = ctx.get_uniform_location(prog, "uTex").unwrap();
    ctx.uniform1i(u_tex, 0);

    let verts: [f32; 16] = [
        -1.0, -1.0, 0.0, 0.0,
         1.0, -1.0, 1.0, 0.0,
         1.0,  1.0, 1.0, 1.0,
        -1.0,  1.0, 0.0, 1.0,
    ];
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(gl::ARRAY_BUFFER, Some(vbo));
    ctx.buffer_data(gl::ARRAY_BUFFER, &f32_bytes(&verts));

    let p = ctx.get_attrib_location(prog, "aPos") as u32;
    let uv = ctx.get_attrib_location(prog, "aUv") as u32;
    ctx.enable_vertex_attrib_array(p);
    ctx.enable_vertex_attrib_array(uv);
    ctx.vertex_attrib_pointer(p, 2, gl::FLOAT, false, 16, 0);
    ctx.vertex_attrib_pointer(uv, 2, gl::FLOAT, false, 16, 8);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(gl::COLOR_BUFFER_BIT);
    ctx.draw_arrays(gl::TRIANGLE_FAN, 0, 4);

    assert_eq!(ctx.read_pixels(16, 16, 1, 1), vec![0, 255, 255, 255]);
}
