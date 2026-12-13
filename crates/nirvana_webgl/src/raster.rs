//! Sovereign 3D Rasterizer Pipeline for WebGL 1.0 (`#![forbid(unsafe_code)]`).
//!
//! Performs clip-space near-plane clipping, perspective division, viewport mapping,
//! CW/CCW face culling, perspective-correct barycentric interpolation (`1/w`),
//! fragment shader invocation, depth testing, scissor clipping, and full WebGL blending.
#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::gl::{self, GLenum};
use crate::shader_eval::{CompiledGlsl, GlslVal, ShaderExecEnv};
use crate::texture::Texture2D;

/// Output of one vertex shader invocation (clip-space `gl_Position`, `gl_PointSize`, varyings).
#[derive(Debug, Clone)]
pub struct ShadedVertex {
    pub pos: [f32; 4],
    pub point_size: f32,
    pub varyings: Vec<(String, GlslVal)>,
}

/// Active rasterization & blending pipeline configuration.
#[derive(Debug, Clone)]
pub struct RasterState {
    pub viewport: [i32; 4],
    pub scissor_enabled: bool,
    pub scissor: [i32; 4],
    pub depth_test: bool,
    pub depth_mask: bool,
    pub depth_func: GLenum,
    pub cull_face_enabled: bool,
    pub cull_face_mode: GLenum,
    pub front_face: GLenum,
    pub blend_enabled: bool,
    pub blend_src_rgb: GLenum,
    pub blend_dst_rgb: GLenum,
    pub blend_src_alpha: GLenum,
    pub blend_dst_alpha: GLenum,
    pub blend_eq_rgb: GLenum,
    pub blend_eq_alpha: GLenum,
    pub blend_color: [f32; 4],
    pub color_mask: [bool; 4],
}

impl RasterState {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            viewport: [0, 0, width as i32, height as i32],
            scissor_enabled: false,
            scissor: [0, 0, width as i32, height as i32],
            depth_test: false,
            depth_mask: true,
            depth_func: gl::LESS,
            cull_face_enabled: false,
            cull_face_mode: gl::BACK,
            front_face: gl::CCW,
            blend_enabled: false,
            blend_src_rgb: gl::ONE,
            blend_dst_rgb: gl::ZERO,
            blend_src_alpha: gl::ONE,
            blend_dst_alpha: gl::ZERO,
            blend_eq_rgb: gl::FUNC_ADD,
            blend_eq_alpha: gl::FUNC_ADD,
            blend_color: [0.0; 4],
            color_mask: [true; 4],
        }
    }
}

/// Target color + depth surface (default canvas framebuffer or FBO attachment).
pub struct RenderTarget<'a> {
    pub width: u32,
    pub height: u32,
    pub color: &'a mut [u8],
    pub depth: Option<&'a mut [f32]>,
}

impl<'a> RenderTarget<'a> {
    fn clip_bounds(&self, st: &RasterState) -> (i32, i32, i32, i32) {
        let mut x0 = 0i32;
        let mut y0 = 0i32;
        let mut x1 = self.width as i32;
        let mut y1 = self.height as i32;
        if st.scissor_enabled {
            x0 = x0.max(st.scissor[0]);
            y0 = y0.max(st.scissor[1]);
            x1 = x1.min(st.scissor[0].saturating_add(st.scissor[2]));
            y1 = y1.min(st.scissor[1].saturating_add(st.scissor[3]));
        }
        (x0, y0, x1, y1)
    }

    fn write_pixel(
        &mut self,
        x: i32,
        y: i32,
        depth_val: f32,
        src: [f32; 4],
        st: &RasterState,
    ) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let idx = y as usize * self.width as usize + x as usize;
        if st.depth_test
            && let Some(ref dbuf) = self.depth
            && !depth_passes(st.depth_func, depth_val, dbuf[idx])
        {
            return;
        }
        if st.depth_test
            && st.depth_mask
            && let Some(ref mut dbuf) = self.depth
        {
            dbuf[idx] = depth_val;
        }

        let p = idx * 4;
        let dst = [
            self.color[p] as f32 / 255.0,
            self.color[p + 1] as f32 / 255.0,
            self.color[p + 2] as f32 / 255.0,
            self.color[p + 3] as f32 / 255.0,
        ];
        let src_c = [
            src[0].clamp(0.0, 1.0),
            src[1].clamp(0.0, 1.0),
            src[2].clamp(0.0, 1.0),
            src[3].clamp(0.0, 1.0),
        ];
        let out = if st.blend_enabled {
            blend_rgba(src_c, dst, st)
        } else {
            src_c
        };
        for (c, &val) in out.iter().enumerate() {
            if st.color_mask[c] {
                self.color[p + c] = (val.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    }
}

fn depth_passes(func: GLenum, incoming: f32, existing: f32) -> bool {
    match func {
        gl::NEVER => false,
        gl::LESS => incoming < existing,
        gl::EQUAL => (incoming - existing).abs() < 1e-6,
        gl::LEQUAL => incoming <= existing,
        gl::GREATER => incoming > existing,
        gl::NOTEQUAL => (incoming - existing).abs() >= 1e-6,
        gl::GEQUAL => incoming >= existing,
        gl::ALWAYS => true,
        _ => incoming < existing,
    }
}

fn blend_factor(factor: GLenum, src: [f32; 4], dst: [f32; 4], cst: [f32; 4]) -> [f32; 4] {
    match factor {
        gl::ZERO => [0.0; 4],
        gl::ONE => [1.0; 4],
        gl::SRC_COLOR => src,
        gl::ONE_MINUS_SRC_COLOR => [1.0 - src[0], 1.0 - src[1], 1.0 - src[2], 1.0 - src[3]],
        gl::DST_COLOR => dst,
        gl::ONE_MINUS_DST_COLOR => [1.0 - dst[0], 1.0 - dst[1], 1.0 - dst[2], 1.0 - dst[3]],
        gl::SRC_ALPHA => [src[3]; 4],
        gl::ONE_MINUS_SRC_ALPHA => [1.0 - src[3]; 4],
        gl::DST_ALPHA => [dst[3]; 4],
        gl::ONE_MINUS_DST_ALPHA => [1.0 - dst[3]; 4],
        gl::CONSTANT_COLOR => cst,
        gl::ONE_MINUS_CONSTANT_COLOR => [1.0 - cst[0], 1.0 - cst[1], 1.0 - cst[2], 1.0 - cst[3]],
        gl::CONSTANT_ALPHA => [cst[3]; 4],
        gl::ONE_MINUS_CONSTANT_ALPHA => [1.0 - cst[3]; 4],
        gl::SRC_ALPHA_SATURATE => {
            let f = src[3].min(1.0 - dst[3]);
            [f, f, f, 1.0]
        }
        _ => [1.0; 4],
    }
}

fn blend_eq(eq: GLenum, s: f32, d: f32) -> f32 {
    match eq {
        gl::FUNC_SUBTRACT => s - d,
        gl::FUNC_REVERSE_SUBTRACT => d - s,
        _ => s + d,
    }
}

fn blend_rgba(src: [f32; 4], dst: [f32; 4], st: &RasterState) -> [f32; 4] {
    let srgb = blend_factor(st.blend_src_rgb, src, dst, st.blend_color);
    let drgb = blend_factor(st.blend_dst_rgb, src, dst, st.blend_color);
    let sa = blend_factor(st.blend_src_alpha, src, dst, st.blend_color)[3];
    let da = blend_factor(st.blend_dst_alpha, src, dst, st.blend_color)[3];
    [
        blend_eq(st.blend_eq_rgb, src[0] * srgb[0], dst[0] * drgb[0]),
        blend_eq(st.blend_eq_rgb, src[1] * srgb[1], dst[1] * drgb[1]),
        blend_eq(st.blend_eq_rgb, src[2] * srgb[2], dst[2] * drgb[2]),
        blend_eq(st.blend_eq_alpha, src[3] * sa, dst[3] * da),
    ]
}

fn clip_to_screen(pos: [f32; 4], vp: [i32; 4]) -> ([f32; 3], f32) {
    let inv_w = if pos[3].abs() > 1e-7 { 1.0 / pos[3] } else { 1.0 };
    let ndc_x = pos[0] * inv_w;
    let ndc_y = pos[1] * inv_w;
    let ndc_z = pos[2] * inv_w;
    let sx = vp[0] as f32 + (ndc_x * 0.5 + 0.5) * vp[2] as f32;
    let sy = vp[1] as f32 + (ndc_y * 0.5 + 0.5) * vp[3] as f32;
    let sz = (ndc_z * 0.5 + 0.5).clamp(0.0, 1.0);
    ([sx, sy, sz], inv_w)
}

fn lerp_vertex(a: &ShadedVertex, b: &ShadedVertex, t: f32) -> ShadedVertex {
    let pos = [
        a.pos[0] + (b.pos[0] - a.pos[0]) * t,
        a.pos[1] + (b.pos[1] - a.pos[1]) * t,
        a.pos[2] + (b.pos[2] - a.pos[2]) * t,
        a.pos[3] + (b.pos[3] - a.pos[3]) * t,
    ];
    let varyings = a
        .varyings
        .iter()
        .zip(b.varyings.iter())
        .map(|((n, va), (_, vb))| (n.clone(), va.lerp(vb, t)))
        .collect();
    ShadedVertex { pos, point_size: a.point_size + (b.point_size - a.point_size) * t, varyings }
}

/// Clips a triangle against the near plane `z + w >= 0` (Sutherland-Hodgman) to avoid `w <= 0` explosions.
fn clip_near_plane(tri: [ShadedVertex; 3]) -> Vec<[ShadedVertex; 3]> {
    let dist = |v: &ShadedVertex| v.pos[2] + v.pos[3];
    let mut poly: Vec<ShadedVertex> = Vec::with_capacity(4);
    for i in 0..3 {
        let a = &tri[i];
        let b = &tri[(i + 1) % 3];
        let da = dist(a);
        let db = dist(b);
        if da >= 0.0 {
            poly.push(a.clone());
        }
        if (da >= 0.0) != (db >= 0.0) {
            let t = da / (da - db);
            poly.push(lerp_vertex(a, b, t));
        }
    }
    if poly.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 1..(poly.len() - 1) {
        out.push([poly[0].clone(), poly[i].clone(), poly[i + 1].clone()]);
    }
    out
}

/// Rasterizes one triangle with perspective-correct varying interpolation and fragment shading.
pub fn rasterize_triangle(
    tri: [ShadedVertex; 3],
    frag_prog: &CompiledGlsl,
    uniforms: &HashMap<String, GlslVal>,
    textures: &[Option<&Texture2D>],
    st: &RasterState,
    target: &mut RenderTarget<'_>,
) {
    let clipped = clip_near_plane(tri);
    let (cx0, cy0, cx1, cy1) = target.clip_bounds(st);

    for t in clipped {
        let (s0, iw0) = clip_to_screen(t[0].pos, st.viewport);
        let (s1, iw1) = clip_to_screen(t[1].pos, st.viewport);
        let (s2, iw2) = clip_to_screen(t[2].pos, st.viewport);

        let area = edge(s0[0], s0[1], s1[0], s1[1], s2[0], s2[1]);
        if area.abs() < 1e-6 {
            continue;
        }
        if st.cull_face_enabled {
            let is_front = if st.front_face == gl::CCW { area > 0.0 } else { area < 0.0 };
            let cull = match st.cull_face_mode {
                gl::FRONT => is_front,
                gl::BACK => !is_front,
                gl::FRONT_AND_BACK => true,
                _ => false,
            };
            if cull {
                continue;
            }
        }

        let min_x = (s0[0].min(s1[0]).min(s2[0]).floor() as i32).max(cx0);
        let max_x = (s0[0].max(s1[0]).max(s2[0]).ceil() as i32).min(cx1 - 1);
        let min_y = (s0[1].min(s1[1]).min(s2[1]).floor() as i32).max(cy0);
        let max_y = (s0[1].max(s1[1]).max(s2[1]).ceil() as i32).min(cy1 - 1);
        if min_x > max_x || min_y > max_y {
            continue;
        }

        let inv_area = 1.0 / area;
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let w0 = edge(s1[0], s1[1], s2[0], s2[1], fx, fy) * inv_area;
                let w1 = edge(s2[0], s2[1], s0[0], s0[1], fx, fy) * inv_area;
                let w2 = edge(s0[0], s0[1], s1[0], s1[1], fx, fy) * inv_area;
                if w0 < -1e-5 || w1 < -1e-5 || w2 < -1e-5 {
                    continue;
                }

                let z = s0[2] * w0 + s1[2] * w1 + s2[2] * w2;
                if !(0.0..=1.0).contains(&z) {
                    continue;
                }

                // Early depth reject if fragment shader cannot discard? Run fragment shader to be exact.
                let pw0 = w0 * iw0;
                let pw1 = w1 * iw1;
                let pw2 = w2 * iw2;
                let pw_sum = pw0 + pw1 + pw2;
                let (bw0, bw1, bw2) = if pw_sum.abs() > 1e-9 {
                    (pw0 / pw_sum, pw1 / pw_sum, pw2 / pw_sum)
                } else {
                    (w0, w1, w2)
                };

                let mut vars = uniforms.clone();
                vars.insert("gl_FragCoord".into(), GlslVal::Vec4([fx, fy, z, pw_sum]));
                vars.insert("gl_FragColor".into(), GlslVal::Vec4([0.0, 0.0, 0.0, 1.0]));
                for idx in 0..t[0].varyings.len() {
                    let (ref name, ref v0) = t[0].varyings[idx];
                    let v1 = &t[1].varyings[idx].1;
                    let v2 = &t[2].varyings[idx].1;
                    vars.insert(name.clone(), GlslVal::barycentric(v0, v1, v2, bw0, bw1, bw2));
                }

                let mut env = ShaderExecEnv::new(frag_prog, vars, textures);
                env.run_main();
                if env.discarded {
                    continue;
                }
                let color = env
                    .vars
                    .get("gl_FragColor")
                    .map(GlslVal::as_vec4)
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]);
                target.write_pixel(px, py, z, color, st);
            }
        }
    }
}

/// Rasterizes a line segment using DDA stepping and fragment shading.
pub fn rasterize_line(
    v0: &ShadedVertex,
    v1: &ShadedVertex,
    frag_prog: &CompiledGlsl,
    uniforms: &HashMap<String, GlslVal>,
    textures: &[Option<&Texture2D>],
    st: &RasterState,
    target: &mut RenderTarget<'_>,
) {
    let (s0, _) = clip_to_screen(v0.pos, st.viewport);
    let (s1, _) = clip_to_screen(v1.pos, st.viewport);
    let (cx0, cy0, cx1, cy1) = target.clip_bounds(st);
    let dx = s1[0] - s0[0];
    let dy = s1[1] - s0[1];
    let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
    for step in 0..=steps {
        let t = step as f32 / steps as f32;
        let fx = s0[0] + dx * t;
        let fy = s0[1] + dy * t;
        let z = s0[2] + (s1[2] - s0[2]) * t;
        let px = fx.floor() as i32;
        let py = fy.floor() as i32;
        if px < cx0 || px >= cx1 || py < cy0 || py >= cy1 {
            continue;
        }
        let mut vars = uniforms.clone();
        vars.insert("gl_FragCoord".into(), GlslVal::Vec4([fx, fy, z, 1.0]));
        vars.insert("gl_FragColor".into(), GlslVal::Vec4([0.0, 0.0, 0.0, 1.0]));
        for i in 0..v0.varyings.len() {
            vars.insert(
                v0.varyings[i].0.clone(),
                v0.varyings[i].1.lerp(&v1.varyings[i].1, t),
            );
        }
        let mut env = ShaderExecEnv::new(frag_prog, vars, textures);
        env.run_main();
        if !env.discarded {
            let color = env.vars.get("gl_FragColor").map(GlslVal::as_vec4).unwrap_or([0.0, 0.0, 0.0, 1.0]);
            target.write_pixel(px, py, z, color, st);
        }
    }
}

/// Rasterizes a point sprite with `gl_PointSize` and `gl_PointCoord`.
pub fn rasterize_point(
    v: &ShadedVertex,
    frag_prog: &CompiledGlsl,
    uniforms: &HashMap<String, GlslVal>,
    textures: &[Option<&Texture2D>],
    st: &RasterState,
    target: &mut RenderTarget<'_>,
) {
    let (s, _) = clip_to_screen(v.pos, st.viewport);
    let (cx0, cy0, cx1, cy1) = target.clip_bounds(st);
    let size = v.point_size.clamp(1.0, 64.0);
    let half = size * 0.5;
    let x0 = ((s[0] - half).floor() as i32).max(cx0);
    let x1 = ((s[0] + half).ceil() as i32).min(cx1 - 1);
    let y0 = ((s[1] - half).floor() as i32).max(cy0);
    let y1 = ((s[1] + half).ceil() as i32).min(cy1 - 1);

    for py in y0..=y1 {
        for px in x0..=x1 {
            let u = ((px as f32 + 0.5 - (s[0] - half)) / size).clamp(0.0, 1.0);
            let vp = ((py as f32 + 0.5 - (s[1] - half)) / size).clamp(0.0, 1.0);
            let mut vars = uniforms.clone();
            vars.insert("gl_FragCoord".into(), GlslVal::Vec4([px as f32 + 0.5, py as f32 + 0.5, s[2], 1.0]));
            vars.insert("gl_PointCoord".into(), GlslVal::Vec2([u, 1.0 - vp]));
            vars.insert("gl_FragColor".into(), GlslVal::Vec4([0.0, 0.0, 0.0, 1.0]));
            for (n, val) in &v.varyings {
                vars.insert(n.clone(), val.clone());
            }
            let mut env = ShaderExecEnv::new(frag_prog, vars, textures);
            env.run_main();
            if !env.discarded {
                let color = env.vars.get("gl_FragColor").map(GlslVal::as_vec4).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                target.write_pixel(px, py, s[2], color, st);
            }
        }
    }
}

#[inline]
fn edge(ax: f32, ay: f32, bx: f32, by: f32, cx: f32, cy: f32) -> f32 {
    (cx - ax) * (by - ay) - (cy - ay) * (bx - ax)
}
